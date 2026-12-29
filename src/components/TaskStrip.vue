<script setup lang="ts">
import { computed } from 'vue'
import type { TaskView } from '../ipc/contracts'
import { canAttemptCancelTask, canResumeTask, needsLaunchRetry, taskLabel } from '../state/actions'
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
  refresh: [taskId: string]
  cancel: [taskId: string]
  retryLaunch: [taskId: string, gameId: string]
  dismiss: [taskId: string]
}>()

type TaskOutcome = 'success' | 'partial' | 'failed' | 'cancelled' | 'unknown'

const FAILED_ITEM_TEXT: Record<string, string> = {
  CREATE_SNAPSHOT: '创建快照',
  CLOUD_BACKUP_PACKAGE: '打包',
  CLOUD_BACKUP_UPLOAD: '上传',
  CLOUD_BACKUP_READBACK: '校验备份',
  RESTORE_FILES: '恢复文件',
  RESTORE_VERIFY_FINAL: '校验恢复结果',
  LAUNCH: '启动游戏',
  LAUNCH_OUTCOME_UNKNOWN: '核对启动结果',
  CLEAR_LOCAL: '清空本地存档',
  CLEAN_LOCAL: '清理本地存档',
  UNDO_CLEAR: '撤销清空',
  DELETE_GAME_FINALIZE: '移出游戏库',
  OFFICIAL_UNINSTALLER: '卸载游戏',
  OFFICIAL_SAVE_CLEANUP: '清理存档',
  UNVERIFIED: '核对结果',
  UNEXPECTED_ERROR: '处理任务',
}

const STATE_TEXT: Record<string, string> = {
  ACCEPTED: '等待开始',
  RUNNING: '处理中',
  CHECKING: '待核对',
  WAITING_USER: '待核对',
  ROLLING_BACK: '正在回滚',
  FINISHED: '已结束',
}

const OUTCOME_TEXT: Record<TaskOutcome, string> = {
  success: '成功',
  partial: '部分完成',
  failed: '失败',
  cancelled: '已取消',
  unknown: '结果待核对',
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
  CHECKING: 'Ⅱ',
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
  VERIFY: '校验',
  VERIFYING: '校验',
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

const SPINNING_STATES: ReadonlySet<string> = new Set(['RUNNING', 'ROLLING_BACK'])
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
    const phaseRaw = progress?.phase?.trim() ?? ''
    const phaseKey = phaseRaw.toUpperCase()
    const outcome = resolveOutcome(task)
    const spinning = outcome === null && SPINNING_STATES.has(task.state)
    const tone = outcome ?? (canResumeTask(task) ? 'waiting' : 'active')
    const phaseText = task.state === 'RUNNING' && phaseRaw
      ? (PHASE_TEXT[phaseKey] ? `${PHASE_TEXT[phaseKey]}中` : phaseRaw)
      : ''
    const percent = task.state === 'RUNNING' ? progressPercent(completed, total) : null
    // WebDAV does not report streamed bytes. Avoid inventing an ETA or percentage.
    const awaitingProgress = task.state === 'RUNNING' && task.action === 'CLOUD_BACKUP' && phaseKey === 'UPLOADING' && completed === 0
    const details: string[] = []
    const result = task.result
    const needsRetryLaunch = needsLaunchRetry(task)
    const launchRetryDone = props.launchRetriedIds.includes(task.taskId)
    if (result) {
      const failed = result.failedItems.filter(item => !needsRetryLaunch || item !== 'LAUNCH')
      if (failed.length) details.push(`未完成：${failed.map(item => FAILED_ITEM_TEXT[item] ?? item).join('、')}`)
      if (progress?.phase === 'RETENTION_DEFERRED') details.push('旧版本尚未清理')
      if (result.removedBytes > 0) details.push(`已移除 ${formatBytes(result.removedBytes)}`)
      if (result.restoredFiles > 0) details.push(`已恢复 ${result.restoredFiles} 个文件`)
      if (result.retainedItems.length > 0) details.push(`保留 ${result.retainedItems.length} 项`)
      if (result.launchState === 'LAUNCHED') details.push('游戏已启动')
      if (result.launchState === 'UNKNOWN') details.push('启动结果未知')
    }

    const errorText = outcome === 'cancelled' || launchRetryDone ? '' : humanizeTaskError(task.error?.message?.trim() ?? '')
    const recoverable = typeof task.recoverableErrorCode === 'string' ? task.recoverableErrorCode.trim() : ''

    return {
      task,
      title: taskLabel(task),
      status: outcome ? OUTCOME_TEXT[outcome] : phaseText || STATE_TEXT[task.state] || task.state,
      displayPercent: awaitingProgress ? null : percent,
      byteText: awaitingProgress && total > 0 ? `备份大小 ${formatBytes(total)}` : percent === null ? '' : `${formatBytes(completed)} / ${formatBytes(total)}`,
      icon: spinning ? '' : (outcome ? OUTCOME_ICON[outcome] : (STATE_ICON[task.state] ?? '•')),
      spinning,
      tone,
      outcome,
      details,
      errorText,
      recoverable,
      canResume: canResumeTask(task),
      canAttemptCancel: canAttemptCancelTask(task),
      needsRetryLaunch,
      launchRetryDone,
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
          <span class="task-status" :title="row.recoverable || undefined">{{ row.status }}</span>
          <span v-if="row.displayPercent !== null" class="task-percent" :class="`is-${row.tone}`">{{ row.displayPercent }}%</span>
        </div>
        <div
          v-if="row.byteText || row.errorText"
          class="task-strip-line secondary"
        >
          <span v-if="row.byteText" class="task-bytes">{{ row.byteText }}</span>
          <span v-if="row.errorText" class="task-error">{{ row.errorText }}</span>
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
            :aria-label="`${row.title} ${row.status}`"
            aria-valuemin="0"
            :aria-valuemax="row.displayPercent === null ? undefined : 100"
            :aria-valuenow="row.displayPercent === null ? undefined : row.displayPercent"
          >
            <span
              class="task-progress-fill"
              :style="row.displayPercent === null ? undefined : { transform: `scaleX(${row.displayPercent / 100})` }"
            ></span>
          </div>
        </div>
      </div>
      <div v-if="!row.outcome || row.needsRetryLaunch" class="task-strip-actions">
        <button v-if="!row.outcome && !row.canResume" class="btn btn-quiet-bordered btn-small" type="button"
          @click="emit('refresh', row.task.taskId)">刷新状态</button>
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
            v-if="row.canAttemptCancel"
            class="btn btn-quiet-bordered btn-small"
            type="button"
            :disabled="row.actionBusy"
            title="仅在任务尚未执行时可取消"
            @click="emit('cancel', row.task.taskId)"
          >
            尝试取消
          </button>
        </template>
        <template v-if="row.needsRetryLaunch">
          <span v-if="row.launchRetryDone || !row.errorText" class="task-retry-note" data-testid="launch-retry-note">
            {{ row.launchRetryDone ? '已重新启动游戏' : '存档已恢复，游戏未启动' }}
          </span>
          <button
            v-if="!row.launchRetryDone"
            class="btn btn-secondary btn-small"
            type="button"
            :disabled="row.launchBusy"
            title="不会再次恢复存档"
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
        title="关闭提示，保留任务记录"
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
  transform-origin: left;
  transition: transform 180ms var(--motion-out);
}

.task-progress-track.is-indeterminate .task-progress-fill {
  width: 36%;
  background: linear-gradient(90deg, #3b82f6, #70dbff 50%, #8cf0c7);
  animation: task-progress-slide 1.25s ease-in-out infinite;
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
