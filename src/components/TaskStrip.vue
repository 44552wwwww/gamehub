<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import type { TaskView } from '../ipc/contracts'
import { canAttemptCancelTask, canResumeTask, needsLaunchRetry } from '../state/actions'
import { formatBytes, progressPercent } from '../utils/format'

/** TaskView 不含事件独有字段；这里按可选字段读取，不修改共享契约。 */
interface TaskStripTask extends TaskView {
  recoverableErrorCode?: string | null
}

const props = withDefaults(
  defineProps<{
    tasks: TaskStripTask[]
    actionBusyTaskId?: string | null
    actionErrors?: Record<string, string>
    retryLaunchBusyId?: string | null
    launchRetriedIds?: string[]
  }>(),
  {
    actionBusyTaskId: null,
    actionErrors: () => ({}),
    retryLaunchBusyId: null,
    launchRetriedIds: () => [],
  },
)

const emit = defineEmits<{
  resume: [taskId: string]
  cancel: [taskId: string]
  retryLaunch: [taskId: string, gameId: string]
  dismiss: [taskId: string]
}>()

type TaskOutcome = 'success' | 'partial' | 'failed' | 'cancelled' | 'unknown'

const ACTION_TEXT: Record<string, string> = {
  BACKUP: '备份存档',
  CLOUD_BACKUP: '上传云备份（保留本地）',
  RESTORE: '恢复存档',
  RESTORE_AND_LAUNCH: '恢复并启动',
  CLEAR_LOCAL: '清空本地存档',
  UNDO_CLEAR: '撤销清空',
  DELETE_GAME: '删除游戏',
}

const STATE_TEXT: Record<string, string> = {
  ACCEPTED: '已受理，等待开始',
  RUNNING: '正在执行',
  CHECKING: '正在核对结果',
  WAITING_USER: '等待你确认',
  ROLLING_BACK: '正在回滚',
  FINISHED: '已结束',
}

const OUTCOME_TEXT: Record<TaskOutcome, string> = {
  success: '成功',
  partial: '部分完成',
  failed: '失败',
  cancelled: '已取消',
  unknown: '已结束，结果待核对',
}

const OUTCOME_ICON: Record<TaskOutcome, string> = {
  success: '✓',
  partial: '◐',
  failed: '✕',
  cancelled: '—',
  unknown: '?',
}

const STATE_ICON: Record<string, string> = {
  ACCEPTED: '◷',
  WAITING_USER: 'Ⅱ',
}

const PHASE_TEXT: Record<string, string> = {
  READ: '读取',
  READING: '读取',
  SCAN: '扫描',
  SCANNING: '扫描',
  PREPARE: '准备',
  PREPARING: '准备',
  PLAN: '准备',
  PLANNING: '准备',
  PACK: '打包',
  PACKING: '打包',
  ARCHIVE: '打包',
  ARCHIVING: '打包',
  COMPRESS: '打包',
  COMPRESSING: '打包',
  UPLOAD: '上传',
  UPLOADING: '上传',
  DOWNLOAD: '下载',
  DOWNLOADING: '下载',
  EXTRACT: '解包',
  EXTRACTING: '解包',
  UNPACKING: '解包',
  VERIFY: '核对',
  VERIFYING: '核对',
  CHECK: '核对',
  CHECKING: '核对',
  HASHING: '校验',
  REPLACE: '替换',
  REPLACING: '替换',
  APPLY: '替换',
  APPLYING: '替换',
  RESTORE: '恢复',
  RESTORING: '恢复',
  CLEAN: '清理',
  CLEANING: '清理',
  CLEANUP: '清理',
  REMOVE: '清理',
  REMOVING: '清理',
  UNINSTALL: '卸载',
  UNINSTALLING: '卸载',
  ROLLBACK: '回滚',
  ROLLING_BACK: '回滚',
  LAUNCH: '启动',
  LAUNCHING: '启动',
  FINALIZE: '收尾',
  FINALIZING: '收尾',
  SAVING: '保存',
  WAITING: '等待确认',
  WAITING_USER: '等待确认',
}

const SPINNING_STATES: ReadonlySet<string> = new Set(['RUNNING', 'CHECKING', 'ROLLING_BACK'])
const clock = ref(Date.now())
const phaseStartedAt = new Map<string, { at: number }>()
let clockTimer: ReturnType<typeof setInterval> | null = null
onMounted(() => {
  clockTimer = setInterval(() => {
    clock.value = Date.now()
  }, 500)
})
onBeforeUnmount(() => {
  if (clockTimer) clearInterval(clockTimer)
})
function formatElapsed(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds))
  const minutes = Math.floor(safe / 60)
  return `${String(minutes).padStart(2, '0')}:${String(safe % 60).padStart(2, '0')}`
}
function humanizeTaskError(message: string): string {
  return message
    .replaceAll('resumeTask', '“继续核对”')
    .replaceAll('只读回读/隔离解包校验', '云端完整性校验')
    .replaceAll('只读回读', '云端校验')
}

/**
 * 终态不能只看 FINISHED：先看 error，再看 result 的失败项与已完成步骤。
 * - error 且没有任何完成证据 => 失败；有完成证据（如恢复已成功但启动失败）=> 部分完成；
 * - 无 error 但有 failedItems => 部分完成（即使 completedSteps 为空）；
 * - 无 error、有 failedItems 为空且有完成步骤/文件证据 => 成功；
 * - 没有 result 或结果中没有任何完成证据 => 结果待核对，不冒充成功。
 */
function resolveOutcome(task: TaskStripTask): TaskOutcome | null {
  if (task.state !== 'FINISHED') return null
  // 取消是明确的结果，不冒充失败，也不是可重试的失败。
  if (task.error?.code === 'TASK_CANCELLED') return 'cancelled'
  const result = task.result
  const completed = result?.completedSteps.length ?? 0
  const hasCompletionEvidence = completed > 0 || (result?.removedBytes ?? 0) > 0 || (result?.restoredFiles ?? 0) > 0

  if (task.error != null) {
    return hasCompletionEvidence ? 'partial' : 'failed'
  }
  if (!result) return 'unknown'
  if (result.failedItems.length > 0) return 'partial'
  return hasCompletionEvidence ? 'success' : 'unknown'
}

const rows = computed(() =>
  props.tasks.map((task) => {
    const progress = task.progress
    const total = progress?.totalBytes ?? 0
    const completed = progress?.completedBytes ?? 0
    const percent = progressPercent(completed, total)
    const phaseRaw = progress?.phase?.trim() ?? ''
    const phaseKey = phaseRaw.toUpperCase()
    const outcome = resolveOutcome(task)
    const spinning = outcome === null && SPINNING_STATES.has(task.state)
    const tone = outcome ?? (spinning ? 'active' : task.state === 'WAITING_USER' ? 'waiting' : 'active')
    const phaseText = outcome
      ? ''
      : phaseRaw
        ? (PHASE_TEXT[phaseKey] ?? phaseRaw)
        : spinning && task.action === 'CLOUD_BACKUP'
          ? '准备上传'
          : ''
    let activityHint = !spinning
      ? ''
      : task.action === 'CLOUD_BACKUP'
        ? phaseKey === 'VERIFYING'
          ? '正在回读并校验云端快照，请稍候…'
          : phaseKey === 'PACKING'
            ? '正在打包本地存档，请稍候…'
            : '正在上传存档到云端，请稍候…'
        : '正在处理，请稍候…'
    // OpenList/WebDAV 不暴露夸克真实上传字节。大文件上传用「已知目标大小 + 已用时间」
    // 给一个明确的估算（最多到 95%，等独立验证完成后才显示 100%），并在文案标注“约”。
    let estimatedPercent: number | null = null
    let estimatedElapsedText = ''
    let estimatedEtaText = ''
    if (
      spinning &&
      task.action === 'CLOUD_BACKUP' &&
      phaseKey === 'UPLOADING' &&
      total > 0 &&
      completed === 0
    ) {
      const phaseKeyForClock = `${task.taskId}:${phaseKey}`
      let tracked = phaseStartedAt.get(phaseKeyForClock)
      if (!tracked) {
        tracked = { at: clock.value }
        phaseStartedAt.set(phaseKeyForClock, tracked)
      }
      const elapsedSeconds = Math.max(0, Math.floor((clock.value - tracked.at) / 1000))
      const assumedSeconds = Math.max(10, Math.ceil(total / (3.5 * 1024 * 1024)))
      estimatedPercent = Math.min(95, Math.floor((elapsedSeconds / assumedSeconds) * 100))
      estimatedElapsedText = formatElapsed(elapsedSeconds)
      estimatedEtaText = formatElapsed(Math.max(0, assumedSeconds - elapsedSeconds))
    }

    const details: string[] = []
    const result = task.result
    if (result) {
      const humanSteps = result.completedSteps.filter((step) => !step.startsWith('cloud-backup-'))
      if (humanSteps.length > 0) details.push(`已完成步骤：${humanSteps.join('、')}`)
      else if (task.action === 'CLOUD_BACKUP' && result.completedSteps.length > 0) {
        details.push('已备份到云端并完成完整性校验')
      }
      if (result.failedItems.length > 0) details.push(`未完成项：${result.failedItems.join('、')}`)
      if (result.removedBytes > 0) details.push(`已移除 ${formatBytes(result.removedBytes)}`)
      if (result.restoredFiles > 0) details.push(`已恢复 ${result.restoredFiles} 个文件`)
      if (result.retainedItems.length > 0) details.push(`保留 ${result.retainedItems.length} 项`)
      const launchState = result.launchState.trim()
      if (launchState) details.push(`启动状态：${launchState}`)
    }

    const errorText = humanizeTaskError(task.error?.message?.trim() ?? '')
    const recoverable = typeof task.recoverableErrorCode === 'string' ? task.recoverableErrorCode.trim() : ''
    const needsRetryLaunch = needsLaunchRetry(task)

    return {
      task,
    title: task.action === 'OFFLOAD' ? '旧版上传任务（已停用）' : (ACTION_TEXT[task.action] ?? task.action),
      status: outcome ? OUTCOME_TEXT[outcome] : (STATE_TEXT[task.state] ?? task.state),
      phaseText,
      percent,
      displayPercent: estimatedPercent ?? percent,
      isEstimated: estimatedPercent !== null,
      estimatedPercent,
      estimatedElapsedText,
      estimatedEtaText,
      // 只有已知总量才展示字节与百分比；未知总量不猜测、不显示 0/0。
      byteText: estimatedPercent !== null ? `目标 ${formatBytes(total)}` : percent === null ? '' : `${formatBytes(completed)} / ${formatBytes(total)}`,
      icon: spinning ? '' : (outcome ? OUTCOME_ICON[outcome] : (STATE_ICON[task.state] ?? '•')),
      spinning,
      tone,
      outcome,
      activityHint,
      details,
      errorText,
      recoverableText: recoverable ? `可恢复错误码：${recoverable}` : '',
      canResume: canResumeTask(task),
      canAttemptCancel: canAttemptCancelTask(task),
      needsRetryLaunch,
      launchRetryDone: props.launchRetriedIds.includes(task.taskId),
      actionBusy: props.actionBusyTaskId === task.taskId,
      launchBusy: props.retryLaunchBusyId === task.taskId,
      actionError: props.actionErrors[task.taskId] ?? '',
    }
  }),
)
</script>

<template>
  <div class="task-strip" aria-label="任务状态">
    <div
      v-for="row in rows"
      :key="row.task.taskId"
      class="task-strip-row"
      :class="`is-${row.tone}`"
      :data-state="row.task.state"
      :data-outcome="row.outcome ?? undefined"
    >
      <span
        class="task-icon"
        :class="[row.spinning ? 'task-spinner' : `task-icon-${row.tone}`]"
        aria-hidden="true"
      >{{ row.icon }}</span>
      <div class="task-strip-main">
        <div class="task-strip-line">
          <strong class="task-title">{{ row.title }}</strong>
          <span v-if="row.phaseText" class="task-phase">{{ row.phaseText }}</span>
          <span class="task-status">{{ row.status }}</span>
          <span v-if="row.displayPercent !== null" class="task-percent" :class="`is-${row.tone}`">{{ row.isEstimated ? '≈' : '' }}{{ row.displayPercent }}%</span>
        </div>
        <div
          v-if="row.displayPercent !== null || row.errorText || row.recoverableText"
          class="task-strip-line secondary"
        >
          <span v-if="row.displayPercent !== null" class="task-bytes">{{ row.byteText }}</span>
          <span v-if="row.estimatedPercent !== null" class="task-bytes">≈ 已用 {{ row.estimatedElapsedText }} · 预计还需 {{ row.estimatedEtaText }}</span>
          <span v-if="row.errorText" class="task-error">{{ row.errorText }}</span>
          <span v-if="row.recoverableText" class="task-recoverable">{{ row.recoverableText }}</span>
        </div>
        <div v-if="row.details.length" class="task-strip-line secondary task-result-details">
          <span v-for="(detail, index) in row.details" :key="index" class="task-detail">{{ detail }}</span>
        </div>
        <div v-if="row.actionError" class="task-action-error" role="alert">{{ row.actionError }}</div>
        <div v-if="row.spinning" class="task-activity">
          <div
            class="task-progress-track"
            :class="{ 'is-indeterminate': row.displayPercent === null }"
            role="progressbar"
            :aria-label="`${row.title} ${row.activityHint}`"
            aria-valuemin="0"
            :aria-valuemax="row.displayPercent === null ? undefined : 100"
            :aria-valuenow="row.displayPercent === null ? undefined : row.displayPercent"
          >
            <span
              class="task-progress-fill"
              :style="row.displayPercent === null ? undefined : { width: `${row.displayPercent}%` }"
            ></span>
          </div>
          <span v-if="row.activityHint" class="task-activity-hint">{{ row.activityHint }}</span>
        </div>
      </div>
      <div v-if="row.canResume || row.needsRetryLaunch" class="task-strip-actions">
        <template v-if="row.canResume">
          <button
            class="btn btn-quiet-bordered btn-small"
            type="button"
            :disabled="row.actionBusy"
            @click="emit('resume', row.task.taskId)"
          >
            {{ row.actionBusy ? '正在处理…' : '继续核对' }}
          </button>
          <button
            class="btn btn-quiet-bordered btn-small"
            type="button"
            :disabled="row.actionBusy"
            :title="'只有没有在途副作用的保守任务才会被取消；否则后端返回 TASK_CANNOT_CANCEL'"
            @click="emit('cancel', row.task.taskId)"
          >
            取消（若允许）
          </button>
        </template>
        <template v-if="row.needsRetryLaunch">
          <span class="task-retry-note" data-testid="launch-retry-note">
            {{ row.launchRetryDone ? '已仅重试启动' : '存档已恢复、游戏未启动' }}
          </span>
          <button
            v-if="!row.launchRetryDone"
            class="btn btn-secondary btn-small"
            type="button"
            :disabled="row.launchBusy"
            :title="'只调用 launchGame 重试启动，不会再次恢复存档'"
            @click="emit('retryLaunch', row.task.taskId, row.task.gameId)"
          >
            {{ row.launchBusy ? '正在重试启动…' : '仅重试启动' }}
          </button>
        </template>
      </div>
      <button
        v-if="row.task.state === 'FINISHED'"
        class="task-dismiss"
        type="button"
        :aria-label="`关闭任务提示：${row.title}`"
        title="关闭这条已结束任务提示（任务记录仍保留，不会改动任何文件）"
        data-testid="task-dismiss"
        @click="emit('dismiss', row.task.taskId)"
      >
        ×
      </button>
    </div>
  </div>
</template>

<style scoped>
.task-icon {
  display: inline-flex;
  flex: 0 0 18px;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  color: var(--blue);
  font-size: 13px;
  font-weight: 700;
  line-height: 1;
}

.task-icon-success {
  color: var(--green);
}

.task-icon-partial,
.task-icon-waiting {
  color: var(--amber);
}

.task-icon-failed {
  color: var(--red);
}

.task-icon-cancelled {
  color: var(--muted);
}

.task-icon-unknown {
  color: var(--muted);
}

.task-dismiss {
  display: grid;
  flex: 0 0 28px;
  width: 28px;
  height: 28px;
  place-items: center;
  margin-left: 2px;
  padding: 0;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--muted);
  font-size: 19px;
  line-height: 1;
  cursor: pointer;
  transition: background 120ms ease, color 120ms ease;
}

.task-dismiss:hover {
  background: rgba(128, 155, 197, 0.14);
  color: var(--text);
}

.task-strip-row.is-success .task-status {
  color: var(--green);
}

.task-strip-row.is-partial .task-status,
.task-strip-row.is-waiting .task-status {
  color: var(--amber);
}

.task-strip-row.is-failed .task-status {
  color: #ff9aa6;
}

.task-strip-row.is-cancelled .task-status {
  color: var(--muted);
}

.task-strip-row.is-unknown .task-status {
  color: var(--muted);
}

.task-title {
  color: var(--text);
  font-weight: 650;
}

.task-phase {
  padding: 1px 7px;
  border: 1px solid rgba(102, 168, 255, 0.3);
  border-radius: 999px;
  color: #a9ceff;
  font-size: 11px;
  white-space: nowrap;
}

.task-status {
  color: #c6daf5;
  font-weight: 600;
}

.task-percent.is-partial,
.task-percent.is-waiting {
  color: var(--amber);
}

.task-percent.is-failed {
  color: #ff9aa6;
}

.task-percent.is-unknown {
  color: var(--muted);
}

.task-bytes {
  color: #a9c5e8;
  font-variant-numeric: tabular-nums;
}

.task-recoverable {
  color: var(--amber);
}

.task-result-details {
  flex-wrap: wrap;
  gap: 4px 10px;
}

.task-detail {
  max-width: 100%;
  overflow-wrap: anywhere;
}

.task-strip-actions {
  display: flex;
  flex: 0 0 auto;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  max-width: 100%;
}

.task-strip-actions .btn-small {
  min-height: 26px;
  padding: 0 9px;
  font-size: 11px;
}

.task-retry-note {
  color: var(--amber);
  font-size: 11px;
  line-height: 1.5;
}

.task-action-error {
  margin-top: 3px;
  color: #ff9aa6;
  font-size: 11px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.task-activity {
  display: flex;
  flex-direction: column;
  gap: 4px;
  margin-top: 6px;
}

.task-progress-track {
  position: relative;
  width: 100%;
  height: 5px;
  overflow: hidden;
  border-radius: 999px;
  background: rgba(102, 168, 255, 0.16);
}

.task-progress-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, #3b82f6, #67d7ff 55%, #8cf0c7);
  transition: width 240ms ease;
}

.task-progress-track.is-indeterminate .task-progress-fill {
  width: 36%;
  background: linear-gradient(90deg, #3b82f6, #70dbff 50%, #8cf0c7);
  animation: task-progress-slide 1.25s ease-in-out infinite;
}

.task-activity-hint {
  color: var(--muted);
  font-size: 11px;
  line-height: 1.35;
}

@keyframes task-progress-slide {
  0% {
    transform: translateX(-120%);
  }
  100% {
    transform: translateX(320%);
  }
}

@media (prefers-reduced-motion: reduce) {
  .task-spinner {
    animation: none;
  }
  .task-progress-track.is-indeterminate .task-progress-fill {
    width: 100%;
    opacity: 0.55;
    animation: none;
    transform: none;
  }
}
</style>
