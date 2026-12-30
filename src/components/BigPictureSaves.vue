<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import UiIcon from './UiIcon.vue'
import GamepadDirection from './GamepadDirection.vue'
import type { CloudSnapshotInfo, GameSummary, RecoveryItem, SnapshotInfo, SnapshotMark, TaskView } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import { cloudSource, formatBytes, formatDateTime } from '../utils/format'
import { canResumeTask } from '../state/actions'
import { useSelectionMotion } from './useMotion'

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
  game: Pick<GameSummary, 'gameId' | 'name' | 'allowedActions' | 'processState' | 'installState'>
  view: SavesView
  cloudConnected: boolean
  initialTab?: Tab
  logo?: string
  actionError?: string | null
  operation?: string
  locked?: boolean
  cloudWait?: string
  versionKeys: Map<string, string>
  task?: TaskView | null
  glyphs: { a: string; b: string; x: string; y: string; menu: string }
}>()

const emit = defineEmits<{
  tab: [tab: Tab]
  close: []
  feedback: [kind: 'move' | 'page' | 'confirm' | 'back']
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
  snapshotId?: string
  title: string
  detail?: string
  disabled?: boolean
  danger?: boolean
  run: () => void
  secondary?: () => void
  secondaryLabel?: string
}

const phaseLabels: Record<string,string> = {PACKING:'打包中',UPLOADING:'上传中',VERIFYING:'校验中',DOWNLOADING:'下载中',RESTORING:'恢复中'}
const tab = ref<Tab>(props.initialTab ?? (props.cloudConnected ? 'cloud' : 'local'))
const tabs = useSelectionMotion(tab)
const focus = ref(0)
const tools = ref(false)
const cloudRefreshRequested = ref(false)
const modal = computed(() => tools.value || Boolean(deleteCandidate.value))
const operation = computed(() => props.operation || (tab.value === 'cloud' ? props.cloudWait : ''))
const deleteCandidate = ref<CloudSnapshotInfo | null>(null)
let versionIndex = 0
const deleteFocus = ref<'cancel' | 'delete'>('cancel')
const marks = ref<SnapshotMark[]>([])
const marksLoaded = ref(false)
const markSaving = ref(false)
const markError = ref<string | null>(null)
async function loadMarks(): Promise<void> {
  marksLoaded.value = false
  try {
    marks.value = await ipc.listSnapshotMarks({ gameId: props.game.gameId })
    marksLoaded.value = true
  } catch (error) {
    markError.value = ipc.errorText(error)
  }
}

watch(() => props.view.cloudSnapshots, () => { deleteCandidate.value = null })
watch(() => Boolean(props.cloudWait), waiting => {
  if (!waiting && tab.value === 'cloud' && props.cloudConnected && !props.view.cloudError) emit('loadCloud')
})
watch(() => props.view.cloudLoading, loading => {
  if (!loading) cloudRefreshRequested.value = false
})

const available = computed<Action[]>(() => {
  const { allowedActions, processState, installState } = props.game
  const busy = Boolean(props.task || operation.value) || processState !== 'STOPPED' || installState !== 'INSTALLED'
  const localBlocked = busy || props.view.loading
  const cloudBlocked = busy || props.view.cloudLoading || !props.cloudConnected
  if (tab.value === 'local') {
    const list: Action[] = [
      {
        key: 'backup-local',
        title: '立即备份',
        detail: '仅保存在这台电脑上',
        disabled: localBlocked || !allowedActions.includes('BACKUP'),
        run: () => emit('backupLocal'),
      },
    ]
    if (props.view.error) list.unshift({ key: 'retry', title: '重新读取本地存档', disabled: busy || props.view.loading, run: () => emit('retryLocal') })
    for (const item of props.view.snapshots) {
      list.push({
        key: `local-${item.snapshotId}`,
        snapshotId: item.snapshotId,
        title: formatDateTime(item.createdAt),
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
        detail: '清空前自动保留副本，可撤销',
        danger: true,
        disabled: localBlocked || !allowedActions.includes('CLEAR_LOCAL'),
        run: () => emit('clearLocal'),
      })
    }
    return list
  }
  if (!props.cloudConnected) return [{
    key: 'open-local', title: '查看本地存档',
    run: () => switchTab('local'),
  }]
  const list: Action[] = [
    {
      key: 'upload-cloud',
      title: '上传云备份',
      detail: '保留本地存档',
      disabled: cloudBlocked || !allowedActions.includes('CLOUD_BACKUP'),
      run: () => emit('uploadCloud'),
    },
    {
      key: 'refresh-cloud',
      title: props.view.cloudLoading
        ? (cloudRefreshRequested.value ? '正在强制刷新云端列表…' : '正在读取云端列表…')
        : '刷新云端列表',
      disabled: cloudBlocked,
      run: () => { cloudRefreshRequested.value = true; emit('refreshCloud') },
    },
  ]
  for (const item of props.view.cloudSnapshots) {
    list.push({
      key: `cloud-${item.snapshotId}`,
      snapshotId: item.snapshotId,
      title: formatDateTime(item.createdAt),
      detail: `${cloudSource(item.snapshotId)} · ${formatBytes(item.totalBytes)} · ${item.fileCount} 个文件`,
      disabled: cloudBlocked,
      run: () => emit('restoreCloud', item.snapshotId),
      secondary: () => emit('restoreCloudLaunch', item.snapshotId),
      secondaryLabel: '恢复并启动',
    })
  }
  return list
})

const versions = computed(() => available.value.filter(item => item.secondary))
const scope = computed(() => tab.value === 'cloud'
  ? `cloud:${props.view.cloudSnapshots[0]?.bindingId ?? ''}:${props.game.gameId}`
  : `local:${props.game.gameId}`)
const actions = computed(() => {
  if (!versions.value.length) return available.value
  if (!tools.value) return versions.value
  const options = available.value.filter(item => !item.secondary)
  const target = versions.value.find(item => item.snapshotId === props.versionKeys.get(scope.value))
  if (target && tab.value === 'cloud') {
    options.push({ key: 'delete-version', title: '删除此云端版本', detail: target.title,
      disabled: target.disabled, danger: true, run: () => requestDeleteCloud(target) })
  }
  if (target?.snapshotId) {
    const snapshotId = target.snapshotId
    const bindingId = tab.value === 'cloud'
      ? props.view.cloudSnapshots.find(item => item.snapshotId === snapshotId)?.bindingId ?? null
      : null
    const mark = marks.value.find(item => item.snapshotId === snapshotId && (item.bindingId ?? null) === bindingId)
    options.push({
      key: 'toggle-keep',
      title: mark?.keep ? '取消永久保留' : '永久保留',
      detail: mark?.keep ? '取消后参与自动清理' : '自动清理不会删除这个版本',
      disabled: target.disabled || !marksLoaded.value || markSaving.value,
      run: () => { void toggleKeep(snapshotId) },
    })
  }
  return options
})
const focused = computed(() => actions.value[focus.value] ?? null)
const shownVersion = computed(() => versions.value.find(item => item.snapshotId === props.versionKeys.get(scope.value)) ?? versions.value[0] ?? null)
const shownMark = computed(() => {
  const version = shownVersion.value
  if (!version) return null
  const bindingId = tab.value === 'cloud'
    ? props.view.cloudSnapshots.find(item => item.snapshotId === version.snapshotId)?.bindingId ?? null
    : null
  return marks.value.find(item => item.snapshotId === version.snapshotId && (item.bindingId ?? null) === bindingId) ?? null
})
const versionPosition = computed(() => {
  const versions = tab.value === 'cloud' ? props.view.cloudSnapshots : props.view.snapshots
  const index = versions.findIndex(item => `${tab.value}-${item.snapshotId}` === focused.value?.key)
  return index < 0 ? '' : `版本 ${index + 1} / ${versions.length}`
})
const pageError = computed(() => props.actionError || (tab.value === 'local' ? props.view.error : !props.cloudWait && props.view.cloudError))
const statusText = computed(() => {
  const { task, game, view } = props
  if (task && canResumeTask(task)) return `按 ${props.glyphs.menu} 核对结果`
  if (task?.state === 'ROLLING_BACK') return '正在回滚…'
  if (task?.state === 'ACCEPTED') return '等待开始'
  if (task) return phaseLabels[task.progress?.phase ?? ''] ?? '正在处理…'
  if (operation.value) return operation.value
  if (tab.value === 'cloud' && !props.cloudConnected) return '请在桌面模式连接网盘'
  if (tab.value === 'cloud' && view.cloudLoading) {
    return cloudRefreshRequested.value ? '正在强制刷新云端存档…' : '正在读取云端存档…'
  }
  if (tab.value === 'local' && view.loading) return '正在读取本地存档…'
  if (focused.value?.disabled) {
    if (game.processState === 'RUNNING') return '请先退出游戏'
    if (game.processState === 'UNKNOWN') return '请确认游戏已退出'
    if (game.installState !== 'INSTALLED') return '请在桌面模式重新关联游戏'
    return '请检查存档位置'
  }
  if (tab.value === 'cloud' && !pageError.value && view.cloudLoaded && !view.cloudSnapshots.length) return '还没有云端存档'
  if (tab.value === 'local' && view.loaded && !view.snapshots.length) return '还没有本地快照'
  if (focused.value?.key === 'delete-version') return '不影响本地存档'
  return ''
})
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
  void loadMarks()
  if (tab.value === 'cloud' && props.cloudConnected && !props.cloudWait) {
    emit('loadCloud')
  }
})

async function toggleKeep(snapshotId: string): Promise<void> {
  if (markSaving.value) return
  const bindingId = tab.value === 'cloud'
    ? props.view.cloudSnapshots.find(item => item.snapshotId === snapshotId)?.bindingId ?? null
    : null
  const existing = marks.value.find(item => item.snapshotId === snapshotId && (item.bindingId ?? null) === bindingId)
  markSaving.value = true
  markError.value = null
  try {
    const saved = await ipc.setSnapshotMark({
      gameId: props.game.gameId,
      snapshotId,
      bindingId,
      note: existing?.note ?? '',
      keep: !existing?.keep,
    })
    marks.value = marks.value.filter(item =>
      item.snapshotId !== saved.snapshotId || (item.bindingId ?? null) !== (saved.bindingId ?? null))
    if (saved.note || saved.keep) marks.value.push(saved)
  } catch (error) {
    markError.value = ipc.errorText(error)
  } finally {
    markSaving.value = false
  }
}

watch(() => props.game.gameId, () => { marks.value = []; markError.value = null; void loadMarks() })

function remember(index: number): void {
  focus.value = index
  const item = actions.value[index]
  if (item?.snapshotId) {
    versionIndex = index
    props.versionKeys.set(scope.value, item.snapshotId)
  }
}

function scrollFocused(): void {
  nextTick(() => document.querySelector(`[data-bp-save-action="${focus.value}"]`)?.scrollIntoView?.({ block: 'nearest' }))
}

watch(() => [scope.value, tools.value, ...actions.value.map(item => item.key)].join('|'), () => {
  if (!versions.value.length) tools.value = false
  const saved = props.versionKeys.get(scope.value)
  const index = actions.value.findIndex(item => item.snapshotId === saved)
  remember(index >= 0 ? index : tools.value || !saved ? 0 : Math.min(versionIndex, actions.value.length - 1))
  scrollFocused()
}, { immediate: true })

function toggleTools(): void {
  if (!versions.value.length || props.locked) return
  tools.value = !tools.value
  emit('feedback', tools.value ? 'confirm' : 'back')
}

function back(): void {
  if (tools.value && !props.locked) toggleTools()
  else emit('close')
}

function switchTab(next: Tab): void {
  if (tab.value === next || modal.value || props.locked) return
  tab.value = next
  emit('tab', next)
  focus.value = 0
  emit('feedback', 'page')
  if (next === 'cloud' && props.cloudConnected && !props.cloudWait) {
    emit('loadCloud')
  }
}

function focusAction(index: number): void {
  if (!actions.value.length) return
  remember((index + actions.value.length) % actions.value.length)
  emit('feedback', 'move')
  scrollFocused()
}

function run(index = focus.value): void {
  const action = actions.value[index]
  if (!action || action.disabled) return
  if (action.key !== 'open-local') emit('feedback', 'confirm')
  action.run()
}

function runSecondary(index = focus.value): void {
  const action = actions.value[index]
  if (!action?.secondary || action.disabled) return
  emit('feedback', 'confirm')
  action.secondary()
}

function requestDeleteCloud(action: Action): void {
  if (tab.value !== 'cloud' || !action?.key.startsWith('cloud-') || action.disabled) return
  const snapshot = props.view.cloudSnapshots.find((item) => `cloud-${item.snapshotId}` === action.key)
  if (!snapshot) return
  deleteCandidate.value = snapshot
  deleteFocus.value = 'cancel'
}

function finishDelete(confirmed: boolean): void {
  const snapshot = deleteCandidate.value
  deleteCandidate.value = null
  if (!confirmed || !snapshot || operation.value || props.task || props.view.cloudLoading || props.game.processState !== 'STOPPED') {
    emit('feedback', 'back')
    return
  }
  emit('feedback', 'confirm')
  tools.value = false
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
  if (action === 'back') return back()
  if (props.locked) return
  if (action === 'left') switchTab('local')
  else if (action === 'right') switchTab('cloud')
  else if (action === 'up') focusAction(focus.value - 1)
  else if (action === 'down') focusAction(focus.value + 1)
  else if (action === 'activate') run()
  else if (action === 'backup') runSecondary()
  else if (action === 'edit') toggleTools()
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

defineExpose({ handleAction, handleKey, modal })
</script>

<template>
  <section class="bp-saves" aria-label="存档管理">
    <header class="bp-page-head" :inert="Boolean(deleteCandidate)">
      <button class="bp-close-page" type="button" @click="back"><i class="bp-mini-key">{{ glyphs.b }}</i>返回</button>
      <nav ref="tabs" class="bp-page-tabs" aria-label="存档类型" :inert="tools || locked">
        <button type="button" :aria-pressed="tab === 'local'" @click="switchTab('local')">
          <span v-if="tab === 'local'" class="selection-indicator" aria-hidden="true"></span>
          <UiIcon name="drive" />本地存档 <span v-if="view.loaded">{{ view.snapshots.length }}</span>
        </button>
        <button type="button" :aria-pressed="tab === 'cloud'" @click="switchTab('cloud')">
          <span v-if="tab === 'cloud'" class="selection-indicator" aria-hidden="true"></span>
          <UiIcon name="cloud" />云端存档 <span v-if="cloudConnected && view.cloudLoaded">{{ view.cloudSnapshots.length }}</span>
        </button>
      </nav>
      <button v-if="versions.length" class="bp-tools-toggle" type="button" :disabled="locked" @click="toggleTools">
        <i class="bp-mini-key">{{ glyphs.y }}</i>{{ tools ? '返回版本' : '更多操作' }}
      </button>
    </header>
    <div class="bp-save-layout" :inert="Boolean(deleteCandidate)">
      <aside class="bp-save-info">
        <img v-if="logo" :src="logo" alt="" draggable="false" />
        <h2 :class="{ 'with-logo': logo }">{{ game.name }}</h2>
        <h3 v-if="tools">更多操作</h3>
        <p v-if="pageError" class="bp-save-error" role="alert">{{ pageError }}</p>
        <p v-else-if="statusText" class="bp-save-status" role="status">{{ statusText }}</p>
        <div v-if="shownVersion && marksLoaded" class="bp-save-mark">
          <p class="bp-save-note"><span>备注</span>{{ shownMark?.note || '暂无备注（在桌面模式编辑）' }}</p>
          <p class="bp-save-keep" :class="{ 'is-kept': shownMark?.keep }">
            {{ shownMark?.keep ? '已永久保留 · 自动清理不会删除' : '未永久保留' }}
          </p>
          <p v-if="markError" class="bp-save-error" role="alert">{{ markError }}</p>
        </div>
      </aside>
      <div class="bp-save-actions" role="list">
        <div v-for="(action,index) in actions" :key="action.key" :data-bp-save-action="index"
          class="bp-save-row" role="listitem"
          :class="{ 'is-focused': index === focus, 'is-danger': action.danger, 'is-disabled': action.disabled }"
          @pointermove="!locked && ($event.movementX || $event.movementY) && remember(index)">
          <button type="button" class="bp-save-main" :disabled="action.disabled" @click="remember(index); run(index)">
            <i v-if="index === focus && !action.disabled" class="bp-mini-key bp-save-key">{{ glyphs.a }}</i>
            <UiIcon v-else :name="actionIcon(action.key)" />
            <span><strong>{{ action.title }}</strong><small v-if="action.detail">{{ action.detail }}</small></span>
          </button>
          <template v-if="!action.disabled && action.secondaryLabel && index === focus">
            <button type="button" class="bp-save-secondary" @click="runSecondary(index)"><i class="bp-mini-key">{{ glyphs.x }}</i>{{ action.secondaryLabel }}</button>
          </template>
        </div>
      </div>
    </div>
    <footer class="bp-page-hints" :inert="Boolean(deleteCandidate)">
      <span v-if="!tools"><GamepadDirection direction="horizontal" />切换来源</span>
      <span><GamepadDirection direction="vertical" />选择</span>
      <span v-if="versionPosition && !focused?.disabled"><i class="bp-mini-key">{{ glyphs.a }}</i>恢复预览</span>
      <span v-if="versionPosition">{{ versionPosition }}</span>
    </footer>

    <div v-if="deleteCandidate" class="bp-delete-backdrop" role="alertdialog" aria-modal="true" aria-label="删除云端版本确认">
      <section class="bp-delete-confirm">
        <span class="bp-delete-mark" aria-hidden="true">!</span>
        <p>{{ game.name }} · 永久删除此云端版本？本地存档不受影响。</p>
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
.bp-saves:has(.bp-delete-backdrop) { z-index: 7; }
.bp-saves {
  position: absolute;
  z-index: 5;
  inset: 0;
  display: flex;
  flex-direction: column;
  padding: 16vh var(--edge) 4.5vh;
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
.bp-tools-toggle { margin-left: auto; }
.bp-page-tabs { gap: 2em; border-left: 1px solid #ffffff47; padding-left: 2em; }
.bp-page-tabs button { position: relative; }
.bp-page-tabs button[aria-pressed=true] { color: var(--mint); font-weight: 650; }
.bp-page-tabs .selection-indicator { inset: -.45em -.75em; background: #9bf6dd16; border: 1px solid #9bf6dd45; border-radius: .6em; font-size: inherit; }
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
.bp-page-hints > span { gap: .55em; }
.bp-page-hints > span:nth-child(2) { margin-right: auto; }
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

.bp-save-mark { margin-top: .9em; padding-top: .8em; border-top: 1px solid #ffffff1a; }
.bp-save-note { margin-top: 0 !important; color: #d7e4ed; }
.bp-save-note span { margin-right: .55em; color: var(--mint); font-size: .82em; letter-spacing: .04em; }
.bp-save-keep { margin-top: .45em !important; color: #8fa9bf; font-size: .86em; }
.bp-save-keep.is-kept { color: var(--mint); }

</style>
