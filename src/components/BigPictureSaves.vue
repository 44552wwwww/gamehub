<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import type { CloudSnapshotInfo, GameSummary, RecoveryItem, SnapshotInfo, TaskView } from '../ipc/contracts'
import { formatBytes, formatDateTime } from '../utils/format'

interface SavesView {
  snapshots: SnapshotInfo[]
  recoveryItems: RecoveryItem[]
  loading: boolean
  loaded: boolean
  error: string | null
  cloudSnapshots: CloudSnapshotInfo[]
  cloudLoading: boolean
  cloudLoaded: boolean
  cloudError: string | null
}

const props = defineProps<{
  game: Pick<GameSummary, 'name' | 'allowedActions' | 'processState' | 'installState'>
  view: SavesView
  cloudConnected: boolean
  initialTab?: Tab
  actionError?: string | null
  operation?: string
  task?: TaskView | null
  glyphs: { a: string; b: string; x: string; y: string }
}>()

const emit = defineEmits<{
  close: []
  feedback: [kind: 'move' | 'confirm' | 'back']
  backupLocal: []
  clearLocal: []
  undoClear: [recoveryId: string]
  restoreLocal: [snapshotId: string]
  restoreLocalLaunch: [snapshotId: string]
  retryLocal: []
  uploadCloud: []
  loadCloud: []
  refreshCloud: []
  restoreCloud: [snapshotId: string]
  restoreCloudLaunch: [snapshotId: string]
  deleteCloud: [snapshotId: string]
}>()

type Tab = 'local' | 'cloud'
interface Action {
  key: string
  title: string
  detail: string
  disabled?: boolean
  danger?: boolean
  run: () => void
  secondary?: () => void
  secondaryLabel?: string
}

const phaseLabels: Record<string,string> = {PACKING:'打包中',UPLOADING:'上传中',VERIFYING:'校验中',DOWNLOADING:'下载中',RESTORING:'恢复中'}
const tab = ref<Tab>(props.initialTab ?? (props.cloudConnected ? 'cloud' : 'local'))
const focus = ref(0)
const deleteCandidate = ref<CloudSnapshotInfo | null>(null)
const deleteFocus = ref<'cancel' | 'delete'>('cancel')

const actions = computed<Action[]>(() => {
  const { allowedActions, processState, installState } = props.game
  const busy = Boolean(props.task || props.operation) || processState !== 'STOPPED' || installState !== 'INSTALLED'
  const localBlocked = busy || props.view.loading
  const cloudBlocked = busy || props.view.cloudLoading || !props.cloudConnected
  if (tab.value === 'local') {
    const list: Action[] = [
      {
        key: 'backup-local',
        title: '立即备份',
        detail: '在本机生成一份新的存档快照',
        disabled: localBlocked || !allowedActions.includes('BACKUP'),
        run: () => emit('backupLocal'),
      },
    ]
    if (allowedActions.includes('CLEAR_LOCAL')) {
      list.push({
        key: 'clear-local',
        title: '清空本地存档',
        detail: '先创建撤销副本，再清空已登记的存档',
        danger: true,
        disabled: localBlocked || !allowedActions.includes('CLEAR_LOCAL'),
        run: () => emit('clearLocal'),
      })
    }
    if (props.view.error) list.unshift({ key:'retry', title:'重新读取本地存档',detail:'重试读取本地快照和恢复项',disabled:busy || props.view.loading,run:()=>emit('retryLocal') })
    for (const item of props.view.snapshots) {
      list.push({
        key: `local-${item.snapshotId}`,
        title: `恢复 ${formatDateTime(item.createdAt)}`,
        detail: `${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件`,
        disabled: localBlocked || !(allowedActions.includes('RESTORE') || allowedActions.includes('RESTORE_AND_LAUNCH')),
        run: () => emit('restoreLocal', item.snapshotId),
        secondary: () => emit('restoreLocalLaunch', item.snapshotId),
        secondaryLabel: '恢复并启动',
      })
    }
    for (const item of props.view.recoveryItems) {
      list.push({
        key: `undo-${item.recoveryId}`,
        title: `撤销清空 ${formatDateTime(item.createdAt)}`,
        detail: `${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件`,
        disabled: localBlocked || !allowedActions.includes('UNDO_CLEAR'),
        run: () => emit('undoClear', item.recoveryId),
      })
    }
    return list
  }
  const list: Action[] = [
    {
      key: 'upload-cloud',
      title: '上传云备份',
      detail: '保留本地存档；上传后完整回读校验',
      disabled: cloudBlocked || !allowedActions.includes('CLOUD_BACKUP'),
      run: () => emit('uploadCloud'),
    },
    {
      key: 'refresh-cloud',
      title: props.view.cloudLoading ? '正在刷新云端列表…' : '刷新云端列表',
      detail: '只查询当前游戏，不读取其他游戏目录',
      disabled: cloudBlocked,
      run: () => emit('refreshCloud'),
    },
  ]
  for (const item of props.view.cloudSnapshots) {
    list.push({
      key: `cloud-${item.snapshotId}`,
      title: `恢复 ${formatDateTime(item.createdAt)}`,
      detail: `${item.snapshotId.startsWith('snap-auto-') ? '自动备份 · ' : item.snapshotId.startsWith('snap-manual-') ? '手动备份 · ' : ''}${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件 · 归档 ${formatBytes(item.archiveSize)}`,
      disabled: cloudBlocked,
      run: () => emit('restoreCloud', item.snapshotId),
      secondary: () => emit('restoreCloudLaunch', item.snapshotId),
      secondaryLabel: '恢复并启动',
    })
  }
  return list
})

const focused = computed(() => actions.value[focus.value] ?? null)

onMounted(() => {
  if (tab.value === 'cloud' && props.cloudConnected) {
    emit('loadCloud')
  }
})

watch(
  () => actions.value.length,
  (length) => {
    if (focus.value >= length) focus.value = Math.max(0, length - 1)
  },
)

function switchTab(next: Tab): void {
  if (tab.value === next) return
  tab.value = next
  focus.value = 0
  emit('feedback', 'move')
  if (next === 'cloud' && props.cloudConnected) {
    emit('loadCloud')
  }
}

function focusAction(index: number): void {
  if (!actions.value.length) return
  focus.value = (index + actions.value.length) % actions.value.length
  emit('feedback', 'move')
  nextTick(() => {
    document.querySelector(`[data-bp-save-action="${focus.value}"]`)?.scrollIntoView({ block: 'nearest' })
  })
}

function run(index = focus.value): void {
  const action = actions.value[index]
  if (!action || action.disabled) return
  emit('feedback', 'confirm')
  action.run()
}

function runSecondary(): void {
  const action = focused.value
  if (!action?.secondary || action.disabled) return
  emit('feedback', 'confirm')
  action.secondary()
}

function requestDeleteCloud(): void {
  const action = focused.value
  if (tab.value !== 'cloud' || !action?.key.startsWith('cloud-') || action.disabled) return
  const snapshot = props.view.cloudSnapshots.find((item) => `cloud-${item.snapshotId}` === action.key)
  if (!snapshot) return
  deleteCandidate.value = snapshot
  deleteFocus.value = 'cancel'
  emit('feedback', 'confirm')
}

function finishDelete(confirmed: boolean): void {
  const snapshot = deleteCandidate.value
  deleteCandidate.value = null
  if (!confirmed || !snapshot) {
    emit('feedback', 'back')
    return
  }
  emit('feedback', 'confirm')
  emit('deleteCloud', snapshot.snapshotId)
}

function handleAction(action: string): void {
  if (deleteCandidate.value) {
    if (action === 'left' || action === 'right' || action === 'up' || action === 'down') {
      deleteFocus.value = deleteFocus.value === 'cancel' ? 'delete' : 'cancel'
      emit('feedback', 'move')
    } else if (action === 'activate') {
      finishDelete(deleteFocus.value === 'delete')
    } else if (action === 'back') {
      finishDelete(false)
    }
    return
  }
  if (action === 'left' || action === 'tab-prev') switchTab('local')
  else if (action === 'right' || action === 'tab-next') switchTab('cloud')
  else if (action === 'up') focusAction(focus.value - 1)
  else if (action === 'down') focusAction(focus.value + 1)
  else if (action === 'activate') run()
  else if (action === 'backup') runSecondary()
  else if (action === 'edit') requestDeleteCloud()
  else if (action === 'back') {
    if (tab.value === 'cloud' && !props.cloudConnected) switchTab('local')
    else emit('close')
  }
}

function handleKey(key: string): void {
  const lower = key.toLowerCase()
  if (deleteCandidate.value) {
    if (lower === 'arrowleft' || lower === 'arrowright' || lower === 'a' || lower === 'd') handleAction('right')
    else if (lower === 'enter' || lower === ' ') handleAction('activate')
    else if (lower === 'escape' || lower === 'backspace') handleAction('back')
    return
  }
  if (lower === 'arrowleft' || lower === 'a') handleAction('left')
  else if (lower === 'arrowright' || lower === 'd') handleAction('right')
  else if (lower === 'arrowup' || lower === 'w') handleAction('up')
  else if (lower === 'arrowdown' || lower === 's') handleAction('down')
  else if (lower === 'enter' || lower === ' ') handleAction('activate')
  else if (lower === 'x') handleAction('backup')
  else if (lower === 'y') handleAction('edit')
  else if (lower === 'escape' || lower === 'backspace') handleAction('back')
}

defineExpose({ handleAction, handleKey })
</script>

<template>
  <section class="bp-saves" aria-label="存档管理">
    <header class="bp-page-head">
      <div>
        <p class="bp-page-eyebrow">SAVE ARCHIVE</p>
        <h2>{{ game.name }}</h2>
      </div>
      <div class="bp-page-tabs">
        <button type="button" :class="{ 'is-active': tab === 'local' }" @click="switchTab('local')">本地存档 <span>{{ view.snapshots.length }}</span></button>
        <button type="button" :class="{ 'is-active': tab === 'cloud' }" @click="switchTab('cloud')">云端存档 <span>{{ view.cloudSnapshots.length }}</span></button>
        <button class="bp-close-page" type="button" @click="emit('close')">返回</button>
      </div>
    </header>

    <div v-if="view.error || view.cloudError || actionError" class="bp-save-error" role="alert">
      {{ actionError || view.error || view.cloudError }}
    </div>

    <div class="bp-save-layout">
      <aside class="bp-save-info">
        <span class="bp-save-icon" aria-hidden="true">{{ tab === 'cloud' ? '☁' : '◈' }}</span>
        <h3>{{ tab === 'cloud' ? '云端存档' : '本地快照' }}</h3>
        <p v-if="tab === 'cloud'">{{ cloudConnected ? '选择云备份后可查看恢复预览。' : '还没有连接网盘。先到桌面模式连接云盘。' }}</p>
        <p v-else>本地快照只保存在这台电脑，不需要网络。</p>
        <div v-if="tab === 'cloud' && view.cloudLoading" class="bp-save-loading"><i></i> 正在读取当前游戏…</div>
        <div v-if="tab === 'local' && view.loading" class="bp-save-loading"><i></i> 正在读取本地快照…</div>
        <p v-if="tab === 'cloud' && view.cloudLoaded && !view.cloudLoading && !view.cloudSnapshots.length && !view.cloudError" class="bp-save-empty">还没有云端存档。</p>
        <p v-if="tab === 'local' && view.loaded && !view.loading && !view.snapshots.length && !view.error" class="bp-save-empty">还没有本地快照。</p>
        <div v-if="operation" class="bp-save-loading" role="status">{{ operation }}</div>
        <div v-else-if="task" class="bp-save-task">
          <span>后台任务</span><strong>{{ task.state === 'WAITING_USER' ? '请返回更多选项继续核对' : phaseLabels[task.progress?.phase ?? ''] ?? '正在处理' }}</strong>
        </div>
      </aside>

      <div class="bp-save-actions" role="list">
        <button
          v-for="(action, index) in actions"
          :key="action.key"
          :data-bp-save-action="index"
          class="bp-save-row"
          :class="{ 'is-focused': index === focus, 'is-danger': action.danger, 'is-disabled': action.disabled }"
          type="button"
          :disabled="action.disabled"
          role="listitem"
          @mouseenter="focus = index"
          @click="run(index)"
        >
          <span class="bp-save-arrow" aria-hidden="true">›</span>
          <span class="bp-save-row-copy"><strong>{{ action.title }}</strong><small>{{ action.detail }}</small></span>
          <span v-if="!action.disabled && action.secondaryLabel && index === focus" class="bp-save-secondary"><i class="bp-mini-key">{{ glyphs.x }}</i>{{ action.secondaryLabel }}</span>
          <span v-if="!action.disabled && tab === 'cloud' && action.key.startsWith('cloud-') && index === focus" class="bp-save-secondary"><i class="bp-mini-key bp-mini-b">{{ glyphs.y }}</i> 删除</span>
        </button>
      </div>
    </div>

    <footer class="bp-page-hints">
      <span><i class="bp-mini-key">↔</i> 本地 / 云端</span>
      <span><i class="bp-mini-key">↑↓</i> 选择</span>
      <span><i class="bp-mini-key bp-mini-a">{{ glyphs.a }}</i> 确认</span>
      <span v-if="focused?.secondary && !focused.disabled"><i class="bp-mini-key bp-mini-x">{{ glyphs.x }}</i> 恢复并启动</span>
      <span v-if="focused?.key.startsWith('cloud-') && !focused.disabled"><i class="bp-mini-key bp-mini-b">{{ glyphs.y }}</i> 删除云端版本</span>
      <span><i class="bp-mini-key bp-mini-b">{{ glyphs.b }}</i> 返回</span>
    </footer>

    <div v-if="deleteCandidate" class="bp-delete-backdrop" role="alertdialog" aria-modal="true" aria-label="删除云端版本确认">
      <section class="bp-delete-confirm">
        <span class="bp-delete-mark" aria-hidden="true">!</span>
        <p>仅删除选中的云端版本，本地存档不受影响</p>
        <h3>{{ formatDateTime(deleteCandidate.createdAt) }}</h3>
        <small>{{ formatBytes(deleteCandidate.totalBytes) }} · {{ deleteCandidate.fileCount }} 个文件 · 归档 {{ formatBytes(deleteCandidate.archiveSize) }}</small>
        <div class="bp-delete-actions">
          <button type="button" :class="{ 'is-focused': deleteFocus === 'cancel' }" @mouseenter="deleteFocus = 'cancel'" @click="finishDelete(false)">取消</button>
          <button type="button" class="is-danger" :class="{ 'is-focused': deleteFocus === 'delete' }" @mouseenter="deleteFocus = 'delete'" @click="finishDelete(true)">删除云端版本</button>
        </div>
      </section>
    </div>
  </section>
</template>

<style scoped>
.bp-saves { position: absolute; z-index: 5; inset: 0; display: flex; flex-direction: column; padding: 34px 62px 26px; background: linear-gradient(180deg, rgba(2, 9, 19, 0.86), rgba(2, 10, 20, 0.95)); backdrop-filter: blur(18px); color: #f1f8ff; }
.bp-page-head { display: flex; align-items: flex-end; justify-content: space-between; gap: 20px; }
.bp-page-eyebrow { margin: 0 0 7px; color: #77dfbe; font-size: 10px; font-weight: 700; letter-spacing: 0.25em; }
.bp-page-head h2 { margin: 0; font-size: clamp(28px, 3.2vw, 48px); letter-spacing: -0.04em; }
.bp-page-tabs { display: flex; align-items: center; gap: 8px; }
.bp-page-tabs button { padding: 9px 15px; border: 1px solid rgba(188, 220, 255, 0.15); border-radius: 999px; background: rgba(10, 26, 45, 0.42); color: #98b2d1; font-size: 12px; cursor: pointer; }
.bp-page-tabs button.is-active { border-color: rgba(107, 237, 188, 0.55); background: rgba(59, 178, 146, 0.16); color: #aef3d7; }
.bp-page-tabs span { margin-left: 4px; color: #6edfb6; font-variant-numeric: tabular-nums; }
.bp-page-tabs .bp-close-page { margin-left: 10px; color: #d2e5fb; }
.bp-save-error { margin-top: 16px; padding: 11px 14px; border: 1px solid rgba(255, 132, 140, 0.3); border-radius: 10px; background: rgba(89, 28, 38, 0.32); color: #ffc1c6; font-size: 12px; line-height: 1.6; }
.bp-save-layout { display: grid; flex: 1; min-height: 0; grid-template-columns: minmax(220px, 0.34fr) minmax(0, 1fr); gap: 34px; margin-top: 28px; }
.bp-save-info { display: flex; flex-direction: column; align-items: flex-start; padding: 26px; border: 1px solid rgba(164, 204, 244, 0.12); border-radius: 22px; background: linear-gradient(160deg, rgba(19, 46, 76, 0.48), rgba(6, 20, 37, 0.35)); align-self: start; }
.bp-save-icon { display: grid; width: 46px; height: 46px; place-items: center; border: 1px solid rgba(116, 232, 187, 0.32); border-radius: 14px; background: rgba(72, 200, 160, 0.12); color: #8cf0ca; font-size: 24px; }
.bp-save-info h3 { margin: 18px 0 7px; font-size: 23px; letter-spacing: -0.03em; }
.bp-save-info p { margin: 0; color: #91aac8; font-size: 13px; line-height: 1.7; }
.bp-save-loading { display: flex; align-items: center; gap: 8px; margin-top: 18px; color: #9bdfc9; font-size: 12px; }
.bp-save-loading i { width: 7px; height: 7px; border-radius: 50%; background: #6deec1; box-shadow: 0 0 12px #6deec1; animation: bp-pulse 1s ease infinite alternate; }
@keyframes bp-pulse { to { opacity: 0.25; } }
.bp-save-empty { margin-top: 18px !important; padding-top: 16px; border-top: 1px solid rgba(150, 188, 230, 0.1); }
.bp-save-task { display: flex; width: 100%; flex-direction: column; gap: 3px; margin-top: 22px; padding: 12px; border: 1px solid rgba(118, 224, 189, 0.2); border-radius: 12px; background: rgba(54, 130, 113, 0.09); }
.bp-save-task span { color: #7c99b7; font-size: 9px; letter-spacing: 0.16em; }
.bp-save-task strong { color: #d1f0e4; font-size: 11px; }
.bp-save-task small { color: #87a8c8; font-size: 10px; }
.bp-save-actions { display: flex; min-height: 0; flex-direction: column; gap: 8px; overflow-y: auto; padding: 2px 6px 12px 2px; scrollbar-width: thin; }
.bp-save-row { display: flex; flex: 0 0 auto; align-items: center; gap: 15px; width: 100%; padding: 16px 20px; border: 1px solid rgba(175, 209, 243, 0.12); border-radius: 16px; background: rgba(8, 24, 42, 0.42); color: #d8e9fc; text-align: left; cursor: pointer; transition: transform 160ms ease, border-color 160ms ease, background 160ms ease; }
.bp-save-row:hover { border-color: rgba(141, 203, 255, 0.32); background: rgba(18, 43, 69, 0.55); }
.bp-save-row.is-focused { border-color: rgba(110, 237, 190, 0.62); background: linear-gradient(100deg, rgba(35, 88, 91, 0.6), rgba(16, 37, 57, 0.5)); box-shadow: 0 0 0 1px rgba(110, 237, 190, 0.15), 0 14px 32px rgba(0, 0, 0, 0.22); transform: translateX(4px); }
.bp-save-row.is-danger.is-focused { border-color: rgba(255, 148, 154, 0.58); background: linear-gradient(100deg, rgba(92, 37, 52, 0.55), rgba(24, 32, 51, 0.5)); }
.bp-save-row.is-disabled { cursor: default; opacity: 0.46; }
.bp-save-row.is-disabled.is-focused { transform: none; }
.bp-save-arrow { color: #69e9bd; font-size: 24px; line-height: 1; opacity: 0.35; }
.bp-save-row.is-focused .bp-save-arrow { opacity: 1; }
.bp-save-row-copy { display: flex; min-width: 0; flex: 1; flex-direction: column; gap: 4px; }
.bp-save-row-copy strong { font-size: 15px; font-weight: 650; }
.bp-save-row.is-danger .bp-save-row-copy strong { color: #ffc1c5; }
.bp-save-row-copy small { color: #87a1bf; font-size: 11px; line-height: 1.5; }
.bp-save-secondary { display: inline-flex; flex: 0 0 auto; align-items: center; gap: 6px; color: #b8d8f5; font-size: 11px; white-space: nowrap; }
.bp-delete-backdrop { position: absolute; z-index: 4; inset: 0; display: grid; place-items: center; padding: 24px; background: rgba(2, 8, 17, 0.78); backdrop-filter: blur(10px); }
.bp-delete-confirm { width: min(570px, 100%); padding: 28px; border: 1px solid rgba(255, 148, 154, 0.33); border-radius: 22px; background: linear-gradient(155deg, #182b41, #0a182b 72%); box-shadow: 0 26px 70px rgba(0, 0, 0, 0.4); text-align: center; }
.bp-delete-mark { display: inline-grid; width: 42px; height: 42px; place-items: center; border: 1px solid rgba(255, 157, 162, 0.38); border-radius: 50%; background: rgba(173, 63, 76, 0.16); color: #ffb5b9; font-size: 21px; font-weight: 700; }
.bp-delete-confirm p { margin: 17px 0 8px; color: #f0b7bb; font-size: 12px; }
.bp-delete-confirm h3 { margin: 0 0 7px; color: #f6fbff; font-size: 23px; }
.bp-delete-confirm small { color: #829fbe; font-size: 11px; }
.bp-delete-actions { display: flex; justify-content: center; gap: 10px; margin-top: 23px; }
.bp-delete-actions button { padding: 10px 20px; border: 1px solid rgba(168, 203, 241, 0.18); border-radius: 10px; background: rgba(8, 24, 42, 0.45); color: #d1e4fb; font-size: 12px; cursor: pointer; }
.bp-delete-actions button.is-focused { border-color: rgba(129, 208, 255, 0.7); background: rgba(28, 71, 108, 0.7); }
.bp-delete-actions button.is-danger { border-color: rgba(255, 151, 158, 0.33); color: #ffbdc1; }
.bp-delete-actions button.is-danger.is-focused { border-color: rgba(255, 153, 160, 0.75); background: rgba(122, 41, 56, 0.52); }
.bp-save-retry { align-self: flex-start; margin-top: 4px; padding: 9px 14px; border: 1px solid rgba(162, 207, 255, 0.24); border-radius: 10px; background: rgba(22, 47, 75, 0.55); color: #cbe3ff; font-size: 12px; cursor: pointer; }
.bp-page-hints { display: flex; flex-wrap: wrap; gap: 10px 24px; padding-top: 16px; border-top: 1px solid rgba(192, 224, 255, 0.11); color: #91abc9; font-size: 11px; }
.bp-page-hints span { display: inline-flex; align-items: center; gap: 6px; }
.bp-mini-key { display: inline-grid; min-width: 22px; height: 22px; padding: 0 5px; place-items: center; border: 1px solid rgba(197, 226, 255, 0.22); border-radius: 6px; background: rgba(8, 24, 42, 0.65); color: #d4e9ff; font-size: 9px; font-style: normal; font-weight: 700; line-height: 1; }
.bp-mini-a { border-color: rgba(155, 247, 192, 0.5); background: rgba(61, 171, 116, 0.28); color: #ccffe0; }
.bp-mini-x { border-color: rgba(157, 211, 255, 0.48); background: rgba(57, 123, 189, 0.25); color: #d7edff; }
.bp-mini-b { border-color: rgba(255, 172, 172, 0.42); background: rgba(177, 79, 91, 0.23); color: #ffd7d7; }
@media (max-height: 720px) {
  .bp-saves { padding: 22px 36px 18px; }
  .bp-save-layout { margin-top: 18px; }
  .bp-save-info { padding: 18px; }
  .bp-save-row { padding: 11px 16px; }
}
</style>
