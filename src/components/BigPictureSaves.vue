<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import UiIcon from './UiIcon.vue'
import type { CloudSnapshotInfo, GameSummary, RecoveryItem, SnapshotInfo, TaskView } from '../ipc/contracts'
import { cloudSource, formatBytes, formatDateTime } from '../utils/format'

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
  logo?: string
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

watch(() => props.view.cloudSnapshots, () => { deleteCandidate.value = null })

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
      if (item.status !== 'AVAILABLE') continue
      list.push({
        key: `undo-${item.recoveryId}`,
        title: `撤销清空 ${formatDateTime(item.createdAt)}`,
        detail: `${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件`,
        disabled: localBlocked || !allowedActions.includes('UNDO_CLEAR'),
        run: () => emit('undoClear', item.recoveryId),
      })
    }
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
    return list
  }
  if (!props.cloudConnected) return [{
    key: 'open-local', title: '查看本地存档', detail: '网盘未连接，仍可使用本机快照',
    run: () => switchTab('local'),
  }]
  const list: Action[] = [
    {
      key: 'upload-cloud',
      title: '上传云备份',
      detail: '保留本地进度，上传后校验备份',
      disabled: cloudBlocked || !allowedActions.includes('CLOUD_BACKUP'),
      run: () => emit('uploadCloud'),
    },
    {
      key: 'refresh-cloud',
      title: props.view.cloudLoading ? '正在刷新云端列表…' : '刷新云端列表',
      detail: '检查这款游戏的新备份',
      disabled: cloudBlocked,
      run: () => emit('refreshCloud'),
    },
  ]
  for (const item of props.view.cloudSnapshots) {
    list.push({
      key: `cloud-${item.snapshotId}`,
      title: `恢复 ${formatDateTime(item.createdAt)}`,
      detail: `${cloudSource(item.snapshotId)} · ${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件 · 归档 ${formatBytes(item.archiveSize)}`,
      disabled: cloudBlocked,
      run: () => emit('restoreCloud', item.snapshotId),
      secondary: () => emit('restoreCloudLaunch', item.snapshotId),
      secondaryLabel: '恢复并启动',
    })
  }
  return list
})

const focused = computed(() => actions.value[focus.value] ?? null)
const versionPosition = computed(() => {
  const versions = tab.value === 'cloud' ? props.view.cloudSnapshots : props.view.snapshots
  const index = versions.findIndex(item => `${tab.value}-${item.snapshotId}` === focused.value?.key)
  return index < 0 ? '' : `版本 ${index + 1} / ${versions.length}`
})
const pageError = computed(() => props.actionError || (tab.value === 'local' ? props.view.error : props.view.cloudError))
function actionIcon(key: string) {
  if (key === 'open-local') return 'drive'
  if (key === 'upload-cloud') return 'upload'
  if (key === 'refresh-cloud' || key === 'retry') return 'refresh'
  if (key.startsWith('cloud-')) return 'cloud'
  if (key === 'clear-local') return 'trash'
  if (key === 'backup-local') return 'plus'
  return 'history'
}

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
  if (tab.value === next || deleteCandidate.value) return
  tab.value = next
  focus.value = 0
  nextTick(() => document.querySelector('.bp-save-actions')?.scrollTo?.(0, 0))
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
    document.querySelector(`[data-bp-save-action="${focus.value}"]`)?.scrollIntoView?.({ block: 'nearest' })
  })
}

function run(index = focus.value): void {
  const action = actions.value[index]
  if (!action || action.disabled) return
  emit('feedback', 'confirm')
  action.run()
}

function runSecondary(index = focus.value): void {
  const action = actions.value[index]
  if (!action?.secondary || action.disabled) return
  emit('feedback', 'confirm')
  action.secondary()
}

function requestDeleteCloud(index = focus.value): void {
  const action = actions.value[index]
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
  if (!confirmed || !snapshot || props.operation || props.task || props.view.cloudLoading || props.game.processState !== 'STOPPED') {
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
  else if (action === 'back') emit('close')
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
    <header class="bp-page-head" :inert="Boolean(deleteCandidate)">
      <button class="bp-close-page" type="button" @click="emit('close')"><i class="bp-mini-key">{{ glyphs.b }}</i>返回</button>
      <nav class="bp-page-tabs" aria-label="存档类型">
        <button type="button" :aria-pressed="tab === 'local'" @click="switchTab('local')"><UiIcon name="drive" />本地存档 <span v-if="view.loaded">{{ view.snapshots.length }}</span></button>
        <button type="button" :aria-pressed="tab === 'cloud'" @click="switchTab('cloud')"><UiIcon name="cloud" />云端存档 <span v-if="cloudConnected && view.cloudLoaded">{{ view.cloudSnapshots.length }}</span></button>
      </nav>
    </header>
    <div class="bp-save-layout" :inert="Boolean(deleteCandidate)">
      <aside class="bp-save-info">
        <img v-if="logo" :src="logo" alt="" draggable="false" />
        <h2 :class="{ 'with-logo': logo }">{{ game.name }}</h2>
        <h3>{{ tab === 'cloud' ? '云端存档' : '本地存档' }}</h3>
        <p v-if="tab === 'cloud' && !cloudConnected">请在桌面模式连接网盘。</p>
        <p v-else-if="focused?.disabled && !operation && !task && !view.loading && !view.cloudLoading">当前游戏状态不支持这项操作。</p>
        <p v-else-if="focused?.secondary">先预览文件变化，确认后再恢复到本机。</p>
        <p v-else-if="focused?.danger">清空前会先创建可撤销的本地副本。</p>
        <p v-else-if="tab === 'cloud'">备份上传后会进行完整性校验，本地进度保留。</p>
        <p v-else>快照保存在这台电脑上，离线也能恢复。</p>
        <p v-if="pageError" class="bp-save-error" role="alert">{{ pageError }}</p>
        <p v-if="operation" class="bp-save-status" role="status">{{ operation }}</p>
        <p v-else-if="task" class="bp-save-status" role="status">{{ task.state === 'WAITING_USER' ? '请返回更多选项继续核对' : phaseLabels[task.progress?.phase ?? ''] ?? '正在处理' }}</p>
        <p v-else-if="tab === 'cloud' ? view.cloudLoading : view.loading" class="bp-save-status" role="status">正在读取存档…</p>
        <p v-else-if="!pageError && tab === 'cloud' && cloudConnected && view.cloudLoaded && !view.cloudSnapshots.length">还没有云端存档</p>
        <p v-else-if="!pageError && tab === 'local' && view.loaded && !view.snapshots.length">还没有本地快照</p>
      </aside>
      <div class="bp-save-actions" role="list">
        <div v-for="(action,index) in actions" :key="action.key" :data-bp-save-action="index"
          class="bp-save-row" role="listitem"
          :class="{ 'is-focused': index === focus, 'is-danger': action.danger, 'is-disabled': action.disabled }"
          @pointermove="($event.movementX || $event.movementY) && (focus = index)">
          <button type="button" class="bp-save-main" :disabled="action.disabled" @click="focus = index; run(index)">
            <i v-if="index === focus && !action.disabled" class="bp-mini-key bp-save-key">{{ glyphs.a }}</i>
            <UiIcon v-else :name="actionIcon(action.key)" />
            <span><strong>{{ action.title }}</strong><small>{{ action.detail }}</small></span>
          </button>
          <template v-if="!action.disabled && action.secondaryLabel && index === focus">
            <button type="button" class="bp-save-secondary" @click="runSecondary(index)"><i class="bp-mini-key">{{ glyphs.x }}</i>{{ action.secondaryLabel }}</button>
            <button v-if="action.key.startsWith('cloud-')" type="button" class="bp-save-secondary danger" @click="requestDeleteCloud(index)"><i class="bp-mini-key">{{ glyphs.y }}</i>删除</button>
          </template>
        </div>
      </div>
    </div>
    <footer class="bp-page-hints" :inert="Boolean(deleteCandidate)">
      <span>← →　切换存档类型</span>
      <span>↑ ↓　选择</span>
      <span v-if="versionPosition">{{ versionPosition }}</span>
    </footer>

    <div v-if="deleteCandidate" class="bp-delete-backdrop" role="alertdialog" aria-modal="true" aria-label="删除云端版本确认">
      <section class="bp-delete-confirm">
        <span class="bp-delete-mark" aria-hidden="true">!</span>
        <p>仅删除选中的云端版本，本地存档不受影响</p>
        <h3>{{ formatDateTime(deleteCandidate.createdAt) }}</h3>
        <small>{{ formatBytes(deleteCandidate.totalBytes) }} · {{ deleteCandidate.fileCount }} 个文件 · 归档 {{ formatBytes(deleteCandidate.archiveSize) }}</small>
        <div class="bp-delete-actions">
          <button type="button" :class="{ 'is-focused': deleteFocus === 'cancel' }" @pointermove="($event.movementX || $event.movementY) && (deleteFocus = 'cancel')" @click="finishDelete(false)">取消</button>
          <button type="button" class="is-danger" :class="{ 'is-focused': deleteFocus === 'delete' }" @pointermove="($event.movementX || $event.movementY) && (deleteFocus = 'delete')" @click="finishDelete(true)">删除云端版本</button>
        </div>
      </section>
    </div>
  </section>
</template>

<style scoped>
.bp-saves {
  position: absolute;
  z-index: 5;
  inset: 0;
  display: flex;
  flex-direction: column;
  padding: 5vh var(--edge) 4.5vh;
  color: #f1f8ff;
  font-size: calc(16 * var(--tv));
  text-shadow: 0 2px 9px #0008;
}
.bp-saves button { cursor: pointer; border: 0; background: transparent; padding: 0; color: inherit; text-shadow: inherit; }
/* Arrow, Tab and controller navigation share a single visible focus. */
.bp-saves button:focus { outline: none; }
.bp-saves .bp-save-key { flex-shrink: 0; background: var(--mint); }
.bp-saves button:disabled { cursor: default; }
.bp-page-head, .bp-page-tabs, .bp-page-head button, .bp-page-hints, .bp-page-hints span, .bp-save-row, .bp-save-main, .bp-save-secondary { display: flex; align-items: center; }
.bp-page-head { gap: 2em; font-size: 1.16em; }
.bp-page-head button { gap: .55em; color: #d8e5e7; }
.bp-page-head button:hover { color: var(--mint); }
.bp-page-tabs { gap: 2em; border-left: 1px solid #ffffff47; padding-left: 2em; }
.bp-page-tabs button { position: relative; }
.bp-page-tabs button[aria-pressed=true] { color: white; font-weight: 650; }
.bp-page-tabs button[aria-pressed=true]::after { content: ''; position: absolute; bottom: -.6em; left: 15%; width: 70%; height: .15em; border-radius: 1em; background: var(--mint); box-shadow: 0 0 .55em #98ffdd69; }
.bp-page-tabs span { color: var(--mint); font-size: .85em; }
.bp-save-layout { display: grid; flex: 1; min-height: 0; grid-template-columns: minmax(0, 32fr) minmax(0, 64fr); gap: 4%; padding: 6vh 0 4vh; }
.bp-save-info { align-self: center; max-height: 100%; overflow: auto; scrollbar-width: thin; padding-right: 1em; overflow-wrap: anywhere; }
.bp-save-info img { width: 100%; height: 19vh; object-fit: contain; object-position: left bottom; filter: drop-shadow(0 3px 12px #0007); }
.bp-save-info h2 { font-size: 2.4em; line-height: 1.23; text-wrap: balance; }
.bp-save-info h2.with-logo { font-size: 1.25em; margin-top: .6em; font-weight: 550; letter-spacing: .11em; }
.bp-save-info h3 { font-size: 1.06em; color: var(--mint); margin-top: 2.1em; }
.bp-save-info p { margin-top: .65em; color: #d7e4ed; line-height: 1.65; font-size: .96em; }
.bp-save-info .bp-save-error { color: #ffb8bb; }
.bp-save-info .bp-save-status { color: var(--mint); }
.bp-save-actions { min-height: 0; overflow-y: auto; overscroll-behavior: contain; padding: 2px .5em 2px 2px; scrollbar-width: thin; scrollbar-color: #ffffff52 transparent; }
.bp-save-row { min-height: 4.85em; border-radius: .85em; background: #0e1a25cf; border: 1px solid #eaffff1a; backdrop-filter: blur(16px); padding-right: .65em; transition: background-color .15s, border-color .15s; }
.bp-save-row + .bp-save-row { margin-top: .65em; }
.bp-save-row.is-focused { background: #183733e8; border-color: var(--mint); box-shadow: inset 0 0 0 1px #92fad754; }
.bp-saves .bp-save-main { text-align: left; gap: 1em; flex: 1; align-self: stretch; padding: .8em 1.1em; }
.bp-save-main svg { font-size: 1.22em; color: #d3e2ed; }
.is-focused .bp-save-main svg { color: var(--mint); }
.bp-save-main strong { font-size: 1.09em; font-weight: 620; }
.bp-save-main small { display: block; font-size: .84em; line-height: 1.5; color: #b4c7d5; margin-top: .25em; }
.bp-saves .bp-save-secondary { gap: .55em; padding: .75em; border-radius: .65em; font-size: .9em; white-space: nowrap; }
.bp-save-secondary:hover { background: #ffffff1c; }
.bp-save-row.is-danger .bp-save-main strong, .bp-saves .danger { color: #ffb4ba; }
.bp-save-row.is-danger.is-focused { border-color: #ffafb4; background: #562932de; }
.bp-save-row.is-disabled .bp-save-main { opacity: .58; }
.bp-page-hints { gap: 2em; color: #dbe4ed; font-size: .96em; }
.bp-page-hints span { gap: .7em; }
.bp-page-hints span:nth-child(2) { margin-right: auto; }
.bp-mini-key { display: inline-grid; width: 1.85em; height: 1.85em; place-items: center; border-radius: 50%; color: #10151a; background: #f3f7fa; font-size: .8em; font-style: normal; font-weight: 700; text-shadow: none; }
.bp-delete-backdrop { position: absolute; z-index: 4; inset: 0; display: grid; place-items: center; padding: calc(24 * var(--tv)); background: rgba(2, 8, 17, 0.78); backdrop-filter: blur(calc(10 * var(--tv))); }
.bp-delete-confirm { width: min(calc(570 * var(--tv)), 100%); padding: calc(28 * var(--tv)); border: 1px solid rgba(255, 148, 154, 0.33); border-radius: calc(22 * var(--tv)); background: #101a28; box-shadow: 0 calc(26 * var(--tv)) calc(70 * var(--tv)) rgba(0, 0, 0, 0.4); text-align: center; }
.bp-delete-mark { display: inline-grid; width: calc(42 * var(--tv)); height: calc(42 * var(--tv)); place-items: center; border: 1px solid rgba(255, 157, 162, 0.38); border-radius: 50%; background: rgba(173, 63, 76, 0.16); color: #ffb5b9; font-size: calc(21 * var(--tv)); font-weight: 700; }
.bp-delete-confirm p { margin: calc(17 * var(--tv)) 0 calc(8 * var(--tv)); color: #f0b7bb; font-size: calc(14 * var(--tv)); }
.bp-delete-confirm h3 { margin: 0 0 calc(7 * var(--tv)); color: #f6fbff; font-size: calc(23 * var(--tv)); }
.bp-delete-confirm small { color: #829fbe; font-size: calc(13 * var(--tv)); }
.bp-delete-actions { display: flex; justify-content: center; gap: calc(10 * var(--tv)); margin-top: calc(23 * var(--tv)); }
.bp-delete-actions button { padding: calc(10 * var(--tv)) calc(20 * var(--tv)); border: 1px solid rgba(168, 203, 241, 0.18); border-radius: calc(10 * var(--tv)); background: rgba(8, 24, 42, 0.45); color: #d1e4fb; font-size: calc(14 * var(--tv)); cursor: pointer; }
.bp-delete-actions button.is-focused { border-color: rgba(129, 208, 255, 0.7); background: rgba(28, 71, 108, 0.7); }
.bp-delete-actions button.is-danger { border-color: rgba(255, 151, 158, 0.33); color: #ffbdc1; }
.bp-delete-actions button.is-danger.is-focused { border-color: rgba(255, 153, 160, 0.75); background: rgba(122, 41, 56, 0.52); }
.bp-delete-actions button.is-focused:not(.is-danger) { background: var(--mint); border-color: var(--mint); color: #081816; text-shadow: none; }
</style>
