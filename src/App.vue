<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, provide, ref, watch, watchEffect } from 'vue'
import { backupSettingsKey, createBackupSettings } from './state/backupSettings'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import ActionConfirmDialog from './components/ActionConfirmDialog.vue'
import ActionDialog from './components/ActionDialog.vue'
import GameDetail from './components/GameDetail.vue'
import GameEditor from './components/GameEditor.vue'
import GuideHint from './components/GuideHint.vue'
import UiIcon from './components/UiIcon.vue'
import GameList from './components/GameList.vue'
import LocalSaveDialog from './components/LocalSaveDialog.vue'
import DeleteGameDialog from './components/DeleteGameDialog.vue'
import StorageDialog from './components/StorageDialog.vue'
import TaskStrip from './components/TaskStrip.vue'
import BigPicture from './components/BigPicture.vue'
import PlayRecords from './components/PlayRecords.vue'
import UpdateDialog from './components/UpdateDialog.vue'
import UiSoundSettingsDialog from './components/UiSoundSettingsDialog.vue'
import MissingSavePathPrompt from './components/MissingSavePathPrompt.vue'
import * as ipc from './ipc/client'
import { listenTaskChanged } from './ipc/events'
import type {
  GameDetail as GameDetailModel,
  GameSummary,
  JobAction,
  PendingAutoUpload,
  SuggestedRoot,
  SaveGameInput,
  PlanActionInput,
  PlanActionResult,
  TaskView,
} from './ipc/contracts'
import { actionErrorInfo, cancelErrorMessage, canResumeTask, shouldReplanAfterError, taskLabel } from './state/actions'
import { createLibraryStore } from './state/library'
import { createTaskStore } from './state/tasks'
import { setAutoBackupStatus } from './state/autoBackupStatus'
import { checkReceipt, loadReceipts, pendingReceipts, submitPlan } from './state/submission'
import { applyTheme, persistTheme, readTheme, themes, readScreenTheme, readLayout, persistScreenTheme, persistLayout } from './state/theme'
import { checkForUpdates, type UpdateInfo } from './state/updates'
import { persistDismissedTaskIds, readDismissedTaskIds } from './state/dismissedTasks'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { provideArtCache } from './components/useBigPictureArt'

const store = createLibraryStore()
const artCache = provideArtCache()
const backupSettings = createBackupSettings()
provide(backupSettingsKey, backupSettings)
const { state } = store
const theme = ref(readTheme())
const screenTheme = ref(readScreenTheme())
const layout = ref(readLayout())
const dismissedTaskIds = ref<Set<string>>(readDismissedTaskIds())
const bigPictureOpen = ref(false)
const bigPicture = ref<InstanceType<typeof BigPicture> | null>(null)
const settings = ref<HTMLDialogElement | null>(null)
const version = (__APP_RELEASE_TAG__ || __APP_VERSION__).replace(/^v/, '')
const updateOpen = ref(false)
const updateStatus = ref<'checking' | 'ready' | 'error'>('checking')
const updateInfo = ref<UpdateInfo | null>(null)
const updateError = ref<string | null>(null)
let updateBusy = false
let updateTimer: number | null = null
let bigPictureRunningGameId: string | null = null
const autoBackupStarting = ref(new Set<string>())
const launching = ref(new Set<string>())
const terminatingGames = ref(new Set<string>())
const checkingReceipt = ref(false)
const receiptErrors = ref(new Map<string, string>())
const unresolved = computed(() => pendingReceipts().map(({ gameId, requestId }) => ({
  gameId, name: state.gamesById[gameId]?.name ?? '未登记游戏', error: receiptErrors.value.get(requestId),
})))

async function reconcile(gameId: string): Promise<void> {
  if (checkingReceipt.value) return
  const receipt = pendingReceipts().find(item => item.gameId === gameId)
  if (!receipt) return
  checkingReceipt.value = true
  receiptErrors.value.delete(receipt.requestId)
  const name = state.gamesById[gameId]?.name ?? '未登记游戏'
  try {
    taskStore.replaceTask(await checkReceipt(gameId))
    store.setNotice(`${name} · 已找到原任务`)
  } catch (error) {
    const message = ipc.errorText(error)
    if (pendingReceipts().some(item => item.requestId === receipt.requestId)) {
      receiptErrors.value.set(receipt.requestId, message)
    } else {
      store.setNotice(`${name} · ${message}`)
    }
  } finally {
    checkingReceipt.value = false
  }
}
watch(theme, persistTheme)
watch(screenTheme, persistScreenTheme)
watch(layout, persistLayout)
watchEffect(() => applyTheme(bigPictureOpen.value ? screenTheme.value : theme.value))
async function minimizeWindow(): Promise<void> {
  await getCurrentWindow().minimize()
}
async function toggleMaximizeWindow(): Promise<void> {
  await getCurrentWindow().toggleMaximize()
}
const closePrompt = ref(false)
const exitDialog = ref<HTMLDialogElement | null>(null)
let unlistenClose: UnlistenFn | undefined
let disposed = false
function needsExitPrompt(): boolean {
  return Boolean(activeTasks.value.length || busyGames.value.length || unresolved.value.length || pendingExits.value.size ||
    planBusy.value || confirmBusy.value || deletingCloud.value ||
    Object.values(state.gamesById).some(game => game.processState !== 'STOPPED'))
}
function exitInput(action: string): void {
  if (!closePrompt.value) return
  if (action === 'back') closePrompt.value = false
  else if (action === 'activate') exitDialog.value?.querySelector<HTMLButtonElement>('button:focus')?.click()
  else if (['left', 'right', 'up', 'down'].includes(action)) {
    exitDialog.value?.querySelector<HTMLButtonElement>(['left', 'up'].includes(action) ? '.btn-quiet-bordered' : '.btn-primary')?.focus()
  }
}
function exitKey(event: KeyboardEvent): void {
  if (!closePrompt.value) return
  event.stopImmediatePropagation()
  if (event.key === 'Escape' || event.key.startsWith('Arrow')) {
    event.preventDefault()
    exitInput(event.key === 'Escape' ? 'back' : event.key.slice(5).toLowerCase())
  }
}
watch(closePrompt, async open => {
  if (!open) {
    exitDialog.value?.close?.()
    return
  }
  await nextTick()
  if (!closePrompt.value) return
  exitDialog.value?.showModal?.()
  exitDialog.value?.querySelector('button')?.focus()
})
async function closeWindow(confirmed = false): Promise<void> {
  if (!confirmed && needsExitPrompt()) {
    closePrompt.value = true
    return
  }
  closePrompt.value = false
  try {
    if (confirmed) await getCurrentWindow().destroy()
    else await getCurrentWindow().close()
  } catch (error) {
    store.setNotice(`无法关闭窗口：${ipc.errorText(error)}`)
  }
}

async function runUpdateCheck(manual = true): Promise<void> {
  if (updateBusy) {
    if (manual) updateOpen.value = true
    return
  }
  updateBusy = true
  if (manual) {
    updateOpen.value = true
    updateStatus.value = 'checking'
    updateInfo.value = null
    updateError.value = null
  }
  try {
    const info = await checkForUpdates(version)
    updateInfo.value = info
    updateStatus.value = 'ready'
    if (!manual && info.hasUpdate) {
      updateOpen.value = true
      store.setNotice(`发现新版本 v${info.latestVersion}`)
    }
  } catch (error) {
    updateStatus.value = 'error'
    updateError.value = ipc.errorText(error)
    if (manual) updateOpen.value = true
  } finally {
    updateBusy = false
  }
}

async function openUpdateUrl(url: string): Promise<void> {
  try {
    await ipc.openExternalUrl({ url })
  } catch (error) {
    store.setNotice(ipc.errorText(error))
  }
}
const taskStore = createTaskStore({ getTask: (taskId) => ipc.getTask({ taskId }) })

const artRevision = ref<Record<string, number>>({})
const editor = ref<{ key: number; gameId: string | null; game: GameDetailModel | null; artwork?: boolean; dropPath?: string } | null>(null)
const missingSavePrompt = ref<{ detail: GameDetailModel; candidates: SuggestedRoot[] } | null>(null)
const pathPromptDialog = ref<InstanceType<typeof MissingSavePathPrompt> | null>(null)
const missingSaveBusy = ref(false)
const missingSaveError = ref<string | null>(null)
const missingSaveSeenKey = 'gamehub.missingSavePrompted.v1'
function missingSaveSeen(): Set<string> {
  try {
    const parsed = JSON.parse(localStorage.getItem(missingSaveSeenKey) ?? '[]')
    return new Set(Array.isArray(parsed) ? parsed.filter((value): value is string => typeof value === 'string') : [])
  } catch {
    return new Set()
  }
}
function markMissingSaveSeen(gameId: string): void {
  try {
    const seen = missingSaveSeen()
    seen.add(gameId)
    localStorage.setItem(missingSaveSeenKey, JSON.stringify([...seen]))
  } catch {
    // The prompt is not critical data; a storage write failure must not break the app.
  }
}
const unlinkTarget = ref<{ gameId: string; name: string } | null>(null)
const storageOpen = ref(false)
const soundSettingsOpen = ref(false)
const deleteGameId = ref<string | null>(null)
const unlinking = ref(false)

/** 提起预检时冻结的请求参数：计划过期或目标变化后，用同一份参数重新预检。 */
interface PlanRequest {
  gameId: string
  gameName: string
  action: JobAction
  bindingId?: string | null
  snapshotId?: string | null
  options?: Record<string, unknown>
}
interface PendingConfirmation {
  request: PlanRequest
  plan: PlanActionResult
}

const initialSnapshotId = ref('')
const versionKeys = new Map<string, string>()
const startLocal = ref(false)
const localSavesGameId = ref<string | null>(null)
const localActionError = ref<string | null>(null)
const pendingConfirm = ref<PendingConfirmation | null>(null)
const confirmBusy = ref(false)
const confirmError = ref<string | null>(null)
const confirmErrorCanReplan = ref(false)
const taskActionBusyId = ref<string | null>(null)
const taskActionErrors = ref<Record<string, string>>({})
const retryLaunchBusyId = ref<string | null>(null)
const retryLaunchDoneIds = ref<string[]>([])
/** 预检请求序号：关闭 / 取消 / 重新预检后，旧 planAction 的迟到响应必须丢弃。 */
let planRequestSeq = 0
const planBusy = ref(false)
const deletingCloud = ref(false)
const cooldownSeconds = ref(0)
const cooldown = computed(() => cooldownSeconds.value > 0)
let cooldownTimer: ReturnType<typeof setTimeout> | undefined
let unlistenCooldown: UnlistenFn | undefined
let unlistenDrop: UnlistenFn | undefined
const cloudWait = computed(() => cooldown.value ? `网盘限流，${cooldownSeconds.value} 秒后重试` : '')
const confirmWait = computed(() => {
  const plan = pendingConfirm.value?.plan
  return plan?.bindingId || plan?.action === 'CLOUD_BACKUP' ? cloudWait.value : ''
})
const saveOperation = computed(() => {
  if (deletingCloud.value) return '正在删除云端版本…'
  if (planBusy.value) return planningCloud.value ? '正在下载并校验云存档…' : '正在检查存档…'
  return ''
})
const planningCloud = ref(false)

const selectedGame = computed<GameSummary | null>(() =>
  state.selectedGameId ? (state.gamesById[state.selectedGameId] ?? null) : null,
)
const selectedDetail = computed<GameDetailModel | null>(() =>
  state.selectedGameId ? (state.detailsById[state.selectedGameId] ?? null) : null,
)
const displayedGame = computed(() => selectedDetail.value ??
  (state.detailLoadingId === state.selectedGameId ? selectedGame.value : null))
const guideKey = 'gamehub.guideSeen.v1'
const guide = ref<{ gameId: string | null; localOnly: boolean } | null>(null)
let guideInitialized = false

function startGuide(gameId: string | null): void {
  guide.value = { gameId, localOnly: false }
}

function initGuide(): void {
  if (guideInitialized) return
  guideInitialized = true
  try {
    if (localStorage.getItem(guideKey)) return
    if (!state.gameOrder.length) startGuide(null)
    else localStorage.setItem(guideKey, '1')
  } catch {
    if (!state.gameOrder.length) startGuide(null)
  }
}

function finishGuide(): void {
  guide.value = null
  try {
    localStorage.setItem(guideKey, '1')
  } catch {
    return
  }
}

const guideStep = computed(() => {
  const game = selectedDetail.value
  if (!guide.value || !game || game.gameId !== guide.value.gameId || game.processState !== 'STOPPED') return null
  const launchable = ['LAUNCH', 'LAUNCH_ONLY', 'START_NEW'].includes(game.primaryAction)
  if (!game.roots.length) return launchable ? 'path' : 'configure'
  const setting = backupSettings(game.gameId).state
  if (!setting.loaded) return setting.error ? 'retry' : null
  if (!setting.enabled) return 'backup'
  if (state.storage.state !== 'CONNECTED' && !guide.value.localOnly) return 'cloud'
  return launchable ? 'launch' : null
})
const backupTarget = ref<string | null>(null)
const guidedBackup = computed(() => {
  const game = selectedDetail.value
  return game && game.gameId === backupTarget.value && game.gameId === guide.value?.gameId &&
    game.roots.length && backupSettings(game.gameId).state.enabled ? game : null
})

function openStorageForGame(): void {
  backupTarget.value = state.selectedGameId
  storageOpen.value = true
}

function startFirstBackup(): void {
  const game = guidedBackup.value
  if (!game || state.storage.state !== 'CONNECTED' || !game.allowedActions.includes('CLOUD_BACKUP')) return
  storageOpen.value = false
  beginCloudBackup(game.gameId)
}

watch(storageOpen, open => { if (!open) backupTarget.value = null })
watch(() => state.selectedGameId, id => {
  if (guide.value?.gameId && guide.value.gameId !== id) finishGuide()
})
const detailPane = ref<HTMLElement | null>(null)
watch(() => state.selectedGameId, () => {
  if (detailPane.value) detailPane.value.scrollTop = 0
})
const allTasks = computed<TaskView[]>(() =>
  Object.values(taskStore.state.tasksById).filter(
    (task) => task.state !== 'FINISHED' || !dismissedTaskIds.value.has(task.taskId),
  ),
)
const selectedGameTasks = computed<TaskView[]>(() =>
  state.selectedGameId
    ? allTasks.value.filter((task) => task.gameId === state.selectedGameId)
    : [],
)
const selectedActiveTask = computed<TaskView | null>(
  () => selectedGameTasks.value.find((task) => task.state !== 'FINISHED') ?? null,
)
const bigPictureGames = computed(() =>
  state.gameOrder
    .map((gameId) => {
      const summary = state.gamesById[gameId]
      if (!summary) return null
      const detail = state.detailsById[gameId]
      return {
        gameId,
        revision: summary.revision,
        name: summary.name,
        iconUrl: summary.iconUrl,
        posterUrl: detail?.posterUrl ?? null,
        posterFocus: detail?.posterFocus,
        programPath: detail?.programPath ?? '',
        installState: summary.installState,
        processState: summary.processState,
        saveState: summary.saveState,
        cloudState: summary.cloudState,
        cloudLatestBackupAt: summary.cloudLatestBackupAt,
        primaryAction: summary.primaryAction,
        allowedActions: summary.allowedActions,
        playtimeSeconds: summary.playtimeSeconds,
        lastPlayedAt: summary.lastPlayedAt,
      }
    })
    .filter((game): game is NonNullable<typeof game> => game !== null),
)
const bigPictureBlocked = computed(() =>
  Boolean(
    closePrompt.value || editor.value ||
      unlinkTarget.value ||
      storageOpen.value ||
      deleteGameId.value,
  ),
)
const activeTasks = computed<TaskView[]>(() =>
  allTasks.value.filter((task) => task.state !== 'FINISHED'),
)
function conflict(gameId: string): string {
  if (launching.value.has(gameId)) return '正在启动游戏…'
  if (autoBackupStarting.value.has(gameId)) return '正在检查退出备份…'
  if (unresolved.value.some(item => item.gameId === gameId)) return '提交结果待核对'
  const active = activeTasks.value.find(task => task.gameId === gameId)
  if (active && canResumeTask(active)) return '任务待核对'
  return active ? '任务进行中' : ''
}
const dialogOperation = computed(() => saveOperation.value || conflict(localSavesGameId.value ?? ''))
const busyGames = computed(() => state.gameOrder.filter(id => conflict(id)).map(id => ({ gameId: id, label: conflict(id) })))

function loadCloud(gameId: string, force = false): void {
  if (!cooldown.value) void store.loadCloudSnapshots(gameId, force)
}

function cloudVisible(gameId: string): boolean {
  return localSavesGameId.value === gameId || (!bigPictureOpen.value && state.selectedGameId === gameId)
}
const deferredCloud = new Set<string>()
function refreshVisibleCloud(gameId: string): void {
  const visible = cloudVisible(gameId) && (state.cloudSnapshotsLoadedByGame[gameId] || state.cloudSnapshotsLoadingByGame[gameId])
  store.invalidateCloudSnapshots(gameId)
  if (!visible) return
  if (cooldown.value) deferredCloud.add(gameId)
  else loadCloud(gameId)
}
watch(cooldown, waiting => {
  if (waiting) return
  for (const gameId of deferredCloud) if (cloudVisible(gameId)) loadCloud(gameId)
  deferredCloud.clear()
})

const selectedLocalSaves = computed(() => {
  const gameId = state.selectedGameId
  return {
    snapshots: gameId ? (state.snapshotsByGame[gameId] ?? []) : [],
    recoveryItems: gameId ? (state.recoveryByGame[gameId] ?? []) : [],
    localSavesLoading: gameId ? Boolean(state.localSavesLoadingByGame[gameId]) : false,
    localSavesLoaded: gameId ? Boolean(state.localSavesLoadedByGame[gameId]) : false,
    localSavesError: gameId ? (state.localSavesErrorByGame[gameId] ?? null) : null,
    cloudSnapshots: gameId ? (state.cloudSnapshotsByGame[gameId] ?? []) : [],
    cloudLoading: gameId ? Boolean(state.cloudSnapshotsLoadingByGame[gameId]) : false,
    cloudLoaded: gameId ? Boolean(state.cloudSnapshotsLoadedByGame[gameId]) : false,
    cloudError: gameId ? (state.cloudSnapshotsErrorByGame[gameId] ?? null) : null,
  }
})

const localSavesGame = computed<GameDetailModel | null>(() =>
  localSavesGameId.value ? (state.detailsById[localSavesGameId.value] ?? null) : null,
)
const deleteGame = computed<GameDetailModel | null>(() =>
  deleteGameId.value ? (state.detailsById[deleteGameId.value] ?? null) : null,
)
const localSavesView = computed(() => {
  const gameId = localSavesGameId.value
  return {
    snapshots: gameId ? (state.snapshotsByGame[gameId] ?? []) : [],
    recoveryItems: gameId ? (state.recoveryByGame[gameId] ?? []) : [],
    loading: gameId ? Boolean(state.localSavesLoadingByGame[gameId]) : false,
    loaded: gameId ? Boolean(state.localSavesLoadedByGame[gameId]) : false,
    error: gameId ? (state.localSavesErrorByGame[gameId] ?? null) : null,
    cloudSnapshots: gameId ? (state.cloudSnapshotsByGame[gameId] ?? []) : [],
    cloudLoading: gameId ? Boolean(state.cloudSnapshotsLoadingByGame[gameId]) : false,
    cloudLoaded: gameId ? Boolean(state.cloudSnapshotsLoadedByGame[gameId]) : false,
    cloudError: gameId ? (state.cloudSnapshotsErrorByGame[gameId] ?? null) : null,
  }
})

let unlistenTasks: UnlistenFn | null = null
let processPollTimer: ReturnType<typeof setInterval> | null = null
let taskPollTimer: ReturnType<typeof setInterval> | null = null
let processPollBusy = false
const storageLabel = computed(() => {
  switch (state.storage.state) {
    case 'CONNECTED':
      return '网盘：已连接'
    case 'NEEDS_AUTH':
      return '网盘：需重新授权'
    case 'ERROR':
      return '网盘：连接异常'
    default:
      return '网盘：未连接'
  }
})

// 选中游戏变化时按 gameId 读取本地快照与恢复项；迟到响应只会回到原 gameId 的缓存。
watch(
  () => state.selectedGameId,
  (gameId) => {
    if (planBusy.value && !localSavesGameId.value) closeLocalSaves()
    if (gameId) {
      void store.loadLocalSaves(gameId)
    }
  },
)

// 任务第一次变为终态（按 taskId 记录上一次状态）后，刷新该任务所属游戏的事实。
// 切换当前选中游戏不会改变这里的 gameId；迟到事件只更新原任务，不触碰当前详情。
const lastTaskStates = new Map<string, TaskView['state']>()
const refreshQueue = new Map<string, Promise<void>>()
const refreshAgain = new Map<string, TaskView>()

watch(
  () => Object.values(taskStore.state.tasksById).map((task) => `${task.taskId}:${task.state}`).join('|'),
  () => {
    for (const task of Object.values(taskStore.state.tasksById)) {
      const previous = lastTaskStates.get(task.taskId)
      lastTaskStates.set(task.taskId, task.state)
      if (task.state === 'FINISHED' && previous !== 'FINISHED') {
        const backupDone = (task.action === 'BACKUP' || task.action === 'CLOUD_BACKUP') && !task.error &&
          task.result && task.result.failedItems.length === 0 && task.result.completedSteps.length > 0
        if (backupDone) bigPicture.value?.playResult('success')
        else if ((task.error || task.result?.failedItems.length) && task.error?.code !== 'TASK_CANCELLED' &&
          !task.error?.code.endsWith('OUTCOME_UNKNOWN') && task.result?.launchState !== 'UNKNOWN') {
          bigPicture.value?.playResult('failure')
        }
        if (task.action === 'CLOUD_BACKUP' && !task.error) refreshVisibleCloud(task.gameId)
        if (task.action === 'RESTORE_AND_LAUNCH' && task.result?.launchState === 'LAUNCHED') {
          const game = state.gamesById[task.gameId]
          if (game && game.processState === 'STOPPED') game.processState = 'UNKNOWN'
          if (game) sessions.add(task.gameId)
        }
        void refreshAfterTask(task)
        if (task.action === 'CLOUD_BACKUP') {
          if (!task.error && task.result && task.result.failedItems.length === 0) {
            setAutoBackupStatus(task.gameId, '云端已备份')
          } else {
            setAutoBackupStatus(task.gameId, '待核对')
          }
          void drainAutoBackupQueue()
        }
        if (task.action === 'CLOUD_BACKUP' && backupDone) {
          // Successful uploads are already visible in the detail status; don't leave the
          // technical task strip pinned on screen. Failures/WAITING_USER stay until handled.
          window.setTimeout(() => dismissTask(task.taskId), 6000)
        }
        const label = `${state.gamesById[task.gameId]?.name ?? '已移出的游戏'} · ${taskLabel(task)}`
        if (task.error) store.setNotice(`${label}：${task.error.message}`)
        else if (task.result?.failedItems.length) store.setNotice(`${label}未全部完成，请查看任务详情`)
        else if (task.progress?.phase === 'RETENTION_DEFERRED') store.setNotice(`${label}已校验，清理旧版本未完成`)
        else if (task.result?.completedSteps.length) store.setNotice(`${label}已完成`)
      }
    }
  },
)

// 轮询、详情刷新和恢复并启动共用同一局记录，短暂的 UNKNOWN 不算退出。
const sessions = new Set<string>()
const pendingExits = ref(new Map<string, symbol>())
watch(() => new Map(Object.values(state.gamesById).map(game => [game.gameId, game.processState])), (states, previous) => {
  for (const id of sessions) if (!states.has(id)) sessions.delete(id)
  for (const id of pendingExits.value.keys()) {
    if (!states.has(id) || states.get(id) === 'RUNNING') pendingExits.value.delete(id)
  }
  for (const [id, status] of states) {
    if (status === 'RUNNING' && previous.get(id) !== 'RUNNING') {
      if (guide.value?.gameId === id) finishGuide()
      sessions.add(id)
      if (bigPictureOpen.value && previous.has(id) && !bigPictureRunningGameId) {
        bigPictureRunningGameId = id
        void minimizeWindow().catch(() => store.setNotice('无法最小化窗口'))
      }
    }
    if (status !== 'STOPPED' || !sessions.delete(id)) continue
    if (bigPictureRunningGameId === id) {
      bigPictureRunningGameId = null
      void restoreWindow()
    }
    pendingExits.value.set(id, Symbol(id))
  }
})

const exitBackupBlocked = computed(() => Boolean(cooldown.value || taskActionBusyId.value ||
  activeTasks.value.some(task => task.action !== 'CLOUD_BACKUP' || !canResumeTask(task)) ||
  planBusy.value || pendingConfirm.value || deletingCloud.value || deleteGameId.value || storageOpen.value))

watchEffect(() => {
  if (autoBackupStarting.value.size || exitBackupBlocked.value) return
  for (const [gameId, session] of pendingExits.value) {
    if (state.gamesById[gameId]?.processState !== 'STOPPED' || conflict(gameId)) continue
    void maybeAutoBackupAfterExit(gameId, session)
    break
  }
}, { flush: 'post' })

async function restoreWindow(): Promise<void> {
  try {
    const win = getCurrentWindow()
    await win.unminimize()
    await win.setFocus()
  } catch {
    store.setNotice('请手动切回 GameHub')
  }
}

onMounted(async () => {
  window.addEventListener('keydown', exitKey, true)
  try {
    const dropWindow = getCurrentWindow()
    if (typeof dropWindow.onDragDropEvent === 'function') {
      void dropWindow.onDragDropEvent(event => {
        if (event.payload.type === 'drop') void openDropped(event.payload.paths)
      }).then(stop => {
        if (disposed) stop()
        else unlistenDrop = stop
      }).catch(() => {})
    }
  } catch {
    // Dropping is optional; manual add still works.
  }
  try {
    void getCurrentWindow().onCloseRequested(event => {
      if (!needsExitPrompt() && !closePrompt.value) return
      event.preventDefault()
      closePrompt.value = true
    }).then(stop => {
      if (disposed) stop()
      else unlistenClose = stop
    }).catch(() => store.setNotice('系统关闭确认不可用，请使用窗口关闭按钮'))
  } catch {
    store.setNotice('当前环境不支持系统窗口事件')
  }
  // 先发起事件订阅，再拉取快照；taskStore 按 taskId + seq 合并，缺失序号会重新核对。
  const subscription = listenTaskChanged((event) => {
    void taskStore.applyEvent(event)
  }).catch(() => {
    store.setNotice('任务通知不可用，已改为定时核对')
    return null
  })
  if (import.meta.env.MODE !== 'test') {
    void listen<number>('cloudCooldown', ({payload}) => {
      clearTimeout(cooldownTimer)
      const deadline = Date.now() + payload
      function tick() {
        cooldownSeconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
        if (cooldownSeconds.value) cooldownTimer = setTimeout(tick, 1000)
      }
      tick()
    }).then(stop => { unlistenCooldown = stop }).catch(() => {})
  }
  await reloadLibrary()
  try {
    loadReceipts()
    for (const receipt of pendingReceipts()) await reconcile(receipt.gameId)
  } catch (error) {
    store.setNotice(`无法读取待核对任务：${ipc.errorText(error)}`)
  }
  void drainAutoBackupQueue()
  unlistenTasks = await subscription
  taskPollTimer = setInterval(() => void taskStore.refreshActive(), 5000)
  // The backend reaps tracked processes when getBootstrap/getGame is called. Without a
  // poll, a game that exited while its detail stayed open remained RUNNING forever and
  // its playtime session was never closed. Poll only while some game is RUNNING/UNKNOWN.
  processPollTimer = setInterval(() => {
    if (processPollBusy) return
    const running = Object.values(state.gamesById).filter(
      (game) => game.processState === 'RUNNING' || game.processState === 'UNKNOWN',
    )
    if (!running.length) return
    processPollBusy = true
    void (async () => {
      try {
        const before = new Map(running.map((game) => [game.gameId, game.processState]))
        const statuses = await ipc.getProcessStatuses()
        store.applyProcessStatuses(statuses.games)
        // Full detail is only re-read when the state actually changed; steady 2-second
        // polling now exposes ids/status/playtime without re-sending posters/icons.
        for (const gameId of before.keys()) {
          if (state.gamesById[gameId]?.processState !== before.get(gameId)) {
            await store.refreshGame(gameId)
          }
        }
      } catch (error) {
        store.setNotice(`进程状态读取失败，将自动重试：${ipc.errorText(error)}`)
      } finally {
        processPollBusy = false
      }
    })()
  }, 2000)
  if (import.meta.env.MODE !== 'test') {
    updateTimer = window.setTimeout(() => {
      updateTimer = null
      void runUpdateCheck(false)
    }, 1800)
  }
})

onBeforeUnmount(() => {
  disposed = true
  unlistenClose?.()
  window.removeEventListener('keydown', exitKey, true)
  unlistenTasks?.()
  unlistenCooldown?.()
  unlistenDrop?.()
  clearTimeout(cooldownTimer)
  pendingExits.value.clear()
  if (taskPollTimer) clearInterval(taskPollTimer)
  if (processPollTimer) clearInterval(processPollTimer)
  processPollTimer = null
  if (updateTimer) clearTimeout(updateTimer)
  updateTimer = null
})

async function reloadLibrary() {
  const boot = await store.load()
  if (boot) {
    initGuide()
    // Historical finished tasks must not replay completion notices or network requests.
    for (const task of boot.tasks) {
      if (task.state === 'FINISHED' && !taskStore.getTask(task.taskId)) lastTaskStates.set(task.taskId, task.state)
    }
    taskStore.applyBootstrap(boot.tasks)
  }
  return boot
}

async function promptMissingSavePath(gameId: string): Promise<void> {
  const detail = state.detailsById[gameId] ?? await store.refreshGame(gameId)
  if (!detail || detail.saveState !== 'NOT_CONFIGURED') return
  let candidates: SuggestedRoot[] = []
  try {
    const lookup = await ipc.lookupGameRule({ programPath: detail.programPath })
    candidates = lookup.selected?.saveRoots.slice(0, 3) ?? []
    if (!candidates.length) {
      candidates = (await ipc.discoverSaveCandidates({
        programPath: detail.programPath,
        gameName: detail.name,
      })).slice(0, 3)
    }
  } catch {
    candidates = []
  }
  markMissingSaveSeen(gameId)
  missingSaveError.value = null
  missingSavePrompt.value = { detail, candidates }
}

function closeMissingSavePrompt(): void {
  if (missingSaveBusy.value) return
  missingSaveError.value = null
  missingSavePrompt.value = null
}

async function confirmMissingSavePath(roots: SuggestedRoot[]): Promise<void> {
  const prompt = missingSavePrompt.value
  if (!prompt || missingSaveBusy.value) return
  missingSaveBusy.value = true
  missingSaveError.value = null
  let editId: string | null = null
  try {
    const draft = await ipc.beginEdit({ gameId: prompt.detail.gameId })
    editId = draft.editId
    const inputs: SaveGameInput['roots'] = []
    for (const root of roots) {
      const selection = await ipc.registerSuggestedRoot({
        editId: draft.editId,
        path: root.path,
        kind: root.kind,
      })
      inputs.push({ rootId: null, kind: root.kind, selectionId: selection.selectionId })
    }
    const keep = { mode: 'KEEP' as const, previewId: null }
    await ipc.saveGame({
      editId: draft.editId,
      gameId: prompt.detail.gameId,
      expectedRevision: prompt.detail.revision,
      name: prompt.detail.name,
      programSelectionId: null,
      roots: inputs,
      appearance: {
        expectedRevision: prompt.detail.revision,
        poster: keep,
        icon: keep,
        posterFocus: prompt.detail.posterFocus,
      },
    })
    editId = null
    missingSavePrompt.value = null
    await store.refreshGame(prompt.detail.gameId)
    const plan = await ipc.planAction({ gameId: prompt.detail.gameId, action: 'BACKUP' })
    if (plan.requiredConfirmations.length) {
      store.setNotice('已保存存档位置，请确认本次备份')
      return
    }
    taskStore.replaceTask(await submitPlan(prompt.detail.gameId, plan.planId, []))
    store.setNotice(`${prompt.detail.name} · 已确认存档位置，正在备份本次进度`)
  } catch (error) {
    missingSaveError.value = ipc.errorText(error)
    if (editId) await ipc.cancelEdit({ editId }).catch(() => undefined)
  } finally {
    missingSaveBusy.value = false
  }
}

const autoUploadBusy = new Set<string>()
let autoQueueDraining = false
let autoQueueDrainAgain = false

function matchesAutoUpload(pending: PendingAutoUpload, target: Pick<TaskView, 'gameId' | 'action' | 'bindingId' | 'snapshotId'>): boolean {
  return target.gameId === pending.gameId && target.action === 'CLOUD_BACKUP' &&
    target.bindingId === pending.bindingId && target.snapshotId === pending.snapshotId
}

async function findAutoUploadTask(pending: PendingAutoUpload): Promise<TaskView | null> {
  let taskId = pending.taskId
  if (!taskId) {
    const request = await ipc.getRequest({ requestId: pending.requestId }).catch(error => {
      if (error instanceof ipc.IpcBusinessError && error.code === 'REQUEST_NOT_FOUND') return null
      throw error
    })
    if (!request) return null
    if (request.requestId !== pending.requestId || !matchesAutoUpload(pending, request)) {
      throw new Error('自动备份受理记录与待传快照不一致')
    }
    taskId = request.taskId
  }
  const task = taskStore.getTask(taskId) ?? await ipc.getTask({ taskId })
  if (task.taskId !== taskId || task.requestId !== pending.requestId || !matchesAutoUpload(pending, task)) {
    throw new Error('自动备份任务与待传快照不一致')
  }
  return task
}

async function continuePendingAutoUpload(pending: PendingAutoUpload): Promise<void> {
  if (autoUploadBusy.has(pending.requestId)) return
  autoUploadBusy.add(pending.requestId)
  try {
    const existing = await findAutoUploadTask(pending)
    if (existing) {
      taskStore.replaceTask(existing)
      if (canResumeTask(existing)) {
        setAutoBackupStatus(pending.gameId, '待核对')
        store.setNotice(`${state.gamesById[pending.gameId]?.name ?? '游戏'} · 正在核对原上传结果`)
        taskStore.replaceTask(await ipc.resumeTask({ taskId: existing.taskId }))
      }
      return
    }
    const plan = await ipc.planAction({
      gameId: pending.gameId,
      action: 'CLOUD_BACKUP',
      bindingId: pending.bindingId,
      options: { automatic: true, localSnapshotId: pending.snapshotId },
    })
    if (!matchesAutoUpload(pending, plan) || plan.requiredConfirmations.length) return
    const task = await submitPlan(pending.gameId, plan.planId, [], pending.requestId)
    if (!matchesAutoUpload(pending, task) || task.requestId !== pending.requestId) {
      throw new Error('受理的任务与待传快照不一致')
    }
    taskStore.replaceTask(task)
    setAutoBackupStatus(pending.gameId, '待上传')
    try {
      await ipc.attachAutoBackupTask({
        gameId: pending.gameId,
        snapshotId: pending.snapshotId,
        requestId: pending.requestId,
        taskId: task.taskId,
      })
    } catch {
      // 任务号未写回时，下一次按已持久化的请求号查询原任务。
    }
    store.setNotice(`${state.gamesById[pending.gameId]?.name ?? '游戏'} · 正在上传自动快照`)
  } catch (error) {
    setAutoBackupStatus(pending.gameId, '待核对')
    store.setNotice(`自动云备份待传未完成：${ipc.errorText(error)}`)
  } finally {
    autoUploadBusy.delete(pending.requestId)
  }
}

async function drainAutoBackupQueue(): Promise<void> {
  if (autoQueueDraining) {
    autoQueueDrainAgain = true
    return
  }
  autoQueueDraining = true
  try {
    do {
      autoQueueDrainAgain = false
      if (state.storage.state !== 'CONNECTED') return
      const queue = await ipc.listAutoBackupQueue()
      if (!queue.currentBindingId) return
      for (const pending of queue.pending) {
        // Pending uploads are pinned to the account that queued them. Never send an
        // old account's snapshot after switching to a different binding.
        if (pending.bindingId !== queue.currentBindingId) continue
        await continuePendingAutoUpload(pending)
      }
    } while (autoQueueDrainAgain)
  } catch (error) {
    store.setNotice(`自动备份待传队列读取失败：${ipc.errorText(error)}`)
  } finally {
    autoQueueDraining = false
  }
}

async function maybeAutoBackupAfterExit(gameId: string, session: symbol): Promise<void> {
  const current = () => pendingExits.value.get(gameId) === session
  const blocked = () => exitBackupBlocked.value || state.gamesById[gameId]?.processState !== 'STOPPED' ||
    activeTasks.value.some(task => task.gameId === gameId) || unresolved.value.some(receipt => receipt.gameId === gameId)
  autoBackupStarting.value.add(gameId)
  try {
    // Give the game's last save writes time to settle before creating the frozen local snapshot.
    await new Promise<void>(resolve => window.setTimeout(resolve, 3000))
    if (!current() || blocked()) return
    if (state.gamesById[gameId]?.saveState === 'NOT_CONFIGURED' && !missingSaveSeen().has(gameId)) {
      pendingExits.value.delete(gameId)
      await promptMissingSavePath(gameId)
      return
    }
    const auto = await ipc.createAutoBackupAfterExit({ gameId })
    if (!current() || blocked()) return
    pendingExits.value.delete(gameId)
    if (!auto.enabled) return
    const name = state.gamesById[gameId]?.name ?? '游戏'
    if (!auto.changed) {
      void drainAutoBackupQueue()
      return
    }
    void store.loadLocalSaves(gameId, true)
    if (auto.pending) {
      setAutoBackupStatus(gameId, '待上传')
      store.setNotice(`${name} · 本地已备份，待上传`)
      await continuePendingAutoUpload(auto.pending)
    } else {
      setAutoBackupStatus(gameId, '本地已备份')
      store.setNotice(`${name} · 本地已备份`)
      bigPicture.value?.playResult('success')
    }
    void drainAutoBackupQueue()
  } catch (error) {
    if (current()) {
      if (blocked()) return
      pendingExits.value.delete(gameId)
      if (!(error instanceof ipc.IpcTransportError)) bigPicture.value?.playResult('failure')
    }
    store.setNotice(`自动备份检查失败：${ipc.errorText(error)}`)
  } finally {
    autoBackupStarting.value.delete(gameId)
  }
}

async function refreshAfterTask(task: TaskView): Promise<void> {
  const gameId = task.gameId
  const running = refreshQueue.get(gameId)
  if (running) {
    refreshAgain.set(gameId, task)
    return running
  }
  const run = (async () => {
    try {
      // refreshGame 同时更新 gamesById（左栏摘要）与 detailsById；快照/恢复项按同一 gameId 强制重读。
      if (task.action === 'DELETE_GAME') {
        await reloadLibrary()
        if (!state.gamesById[gameId]) {
          store.forgetGame(gameId)
          return
        }
      }
      await store.refreshGame(gameId)
      await store.loadLocalSaves(gameId, true)
    } finally {
      refreshQueue.delete(gameId)
      const latest = refreshAgain.get(gameId)
      refreshAgain.delete(gameId)
      if (latest) void refreshAfterTask(latest)
    }
  })()
  refreshQueue.set(gameId, run)
  return run
}

async function openAdd(): Promise<void> {
  store.setNotice(null)
  editor.value = { key: Date.now(), gameId: null, game: null }
}

async function openDropped(paths: string[]): Promise<void> {
  if (paths.length !== 1) {
    store.setNotice('一次只能拖入一个游戏 .exe 或 .lnk 文件')
    return
  }
  const path = paths[0] ?? ''
  if (!/\.(exe|lnk)$/i.test(path)) {
    store.setNotice('只支持拖入单个游戏 .exe 或 .lnk 文件')
    return
  }
  if (editor.value) {
    store.setNotice('请先关闭当前编辑窗口，再拖入游戏')
    return
  }
  if (bigPictureOpen.value) {
    store.setNotice('请退出大屏模式后再拖入游戏')
    return
  }
  store.setNotice(null)
  editor.value = { key: Date.now(), gameId: null, game: null, dropPath: path }
}

function canManage(gameId: string): boolean {
  const reason = conflict(gameId) || saveOperation.value
  if (reason) store.setNotice(reason)
  return !reason && !pendingConfirm.value
}

async function openEdit(gameId: string, artwork = false): Promise<void> {
  if (!canManage(gameId)) return
  store.setNotice(null)
  let game = state.detailsById[gameId]
  if (!game) {
    game = (await store.refreshGame(gameId)) ?? undefined
  }
  if (game && canManage(gameId)) editor.value = { key: Date.now(), gameId, game, artwork }
}

async function refreshArtwork(gameId: string, downloaded: Promise<unknown>): Promise<void> {
  if (await downloaded) {
    artCache.invalidate(gameId)
    artRevision.value[gameId] = (artRevision.value[gameId] ?? 0) + 1
  }
}

async function onSaved(gameId: string): Promise<void> {
  const adding = editor.value?.gameId === null && guide.value?.gameId === null
  artCache.invalidate(gameId)
  editor.value = null
  await reloadLibrary()
  await store.selectGame(gameId)
  if (adding && guide.value?.gameId === null && state.selectedGameId === gameId) startGuide(gameId)
  void store.loadLocalSaves(gameId, true)
  store.setNotice('游戏已保存到本地库')
}

async function onLaunch(gameId: string): Promise<boolean> {
  const game = state.gamesById[gameId]
  if (!game || game.processState !== 'STOPPED' || conflict(gameId) || planBusy.value || pendingConfirm.value) return false
  launching.value.add(gameId)
  try {
    const result = await ipc.launchGame({ gameId, requestId: ipc.createRequestId() })
    if (result.launched && state.gamesById[gameId]) state.gamesById[gameId].processState = result.processState
    await store.refreshGame(gameId)
    const stopped = state.gamesById[gameId]?.processState === 'STOPPED'
    if (!result.launched && stopped) bigPicture.value?.playResult('failure')
    store.setNotice(result.launched ? (stopped ? '游戏已退出' : '游戏已启动') : '游戏未启动，请检查运行状态')
    return result.launched
  } catch (error) {
    if (error instanceof ipc.IpcTransportError) {
      game.processState = 'UNKNOWN'
      const refreshed = await store.refreshGame(gameId)
      if (refreshed?.processState === 'RUNNING') return true
    } else bigPicture.value?.playResult('failure')
    store.setNotice(ipc.errorText(error))
    return false
  } finally {
    launching.value.delete(gameId)
  }
}

async function terminateGame(gameId: string): Promise<void> {
  const game = state.gamesById[gameId]
  if (!game || game.processState !== 'RUNNING' || terminatingGames.value.has(gameId)) return
  terminatingGames.value.add(gameId)
  try {
    const result = await ipc.terminateGame({ gameId, requestId: ipc.createRequestId() })
    await store.refreshGame(gameId)
    store.setNotice(result.stopped ? `${game.name} · 游戏已结束` : `${game.name} · 已请求结束游戏`)
  } catch (error) {
    store.setNotice(`结束游戏失败：${ipc.errorText(error)}`)
    await store.refreshGame(gameId).catch(() => null)
  } finally {
    terminatingGames.value.delete(gameId)
  }
}

const recordsOpen = ref(false)
function openLibraryGame(gameId: string | null) {
  recordsOpen.value = false
  void store.selectGame(gameId)
}

async function openBigPicture(): Promise<void> {
  if (planBusy.value || pendingConfirm.value || localSavesGameId.value) return
  recordsOpen.value = false
  bigPictureOpen.value = true
  try {
    await getCurrentWindow().setFullscreen(true)
  } catch {
    // CSS fullscreen overlay still works if the host denies native fullscreen.
  }
}

async function closeBigPicture(gameId?: string, target?: 'edit' | 'storage'): Promise<void> {
  if (gameId && state.selectedGameId !== gameId) void store.selectGame(gameId)
  bigPictureOpen.value = false
  bigPictureRunningGameId = null
  try {
    await getCurrentWindow().setFullscreen(false)
  } catch {
    store.setNotice('已退出大屏，窗口大小请手动调整')
  }
  if (target === 'edit' && gameId) void openEdit(gameId)
  if (target === 'storage') storageOpen.value = true
}

async function onOpenLocation(gameId: string): Promise<void> {
  try {
    await ipc.openLocation({ gameId })
  } catch (error) {
    store.setNotice(ipc.errorText(error))
  }
}

function askUnlink(gameId: string): void {
  const game = state.gamesById[gameId]
  if (game && canManage(gameId)) unlinkTarget.value = { gameId, name: game.name }
}

async function confirmUnlink(): Promise<void> {
  const target = unlinkTarget.value
  if (!target || unlinking.value || !canManage(target.gameId)) return
  unlinking.value = true
  try {
    await ipc.unlinkGame({ gameId: target.gameId, requestId: ipc.createRequestId() })
    store.forgetGame(target.gameId)
    unlinkTarget.value = null
    await reloadLibrary()
    store.setNotice(`已将“${target.name}”移出列表，文件已保留`)
  } catch (error) {
    store.setNotice(ipc.errorText(error))
    unlinkTarget.value = null
  } finally {
    unlinking.value = false
  }
}

// ---------------------------------------------------------------------------
// 本地存档：列表、预检与确认
// ---------------------------------------------------------------------------

function previewCloud(gameId: string, snapshotId: string): void {
  openLocalSaves(gameId)
  initialSnapshotId.value = snapshotId
  beginCloudSnapshotAction('RESTORE', snapshotId)
}

function openLocalSaves(gameId: string, local = false): void {
  if (planBusy.value || pendingConfirm.value) return
  initialSnapshotId.value = ''
  startLocal.value = local
  localActionError.value = null
  localSavesGameId.value = gameId
  void store.ensureDetail(gameId)
  // Show the dialog from cached state immediately. Local saves only change through
  // GameHub and are refreshed on task completion; remote cloud discovery can take
  // seconds on Quark/OpenList and must never hold up opening the dialog.
  void store.loadLocalSaves(gameId)
  if (!bigPictureOpen.value && !local) loadCloud(gameId)
}

async function openDeleteGame(gameId: string): Promise<void> {
  if (localSavesGameId.value || !canManage(gameId)) return
  let game = state.detailsById[gameId]
  if (!game) game = (await store.refreshGame(gameId)) ?? undefined
  if (game && canManage(gameId)) deleteGameId.value = gameId
}

function closeDeleteGame(): void {
  deleteGameId.value = null
}

function onDeleteTaskStarted(task: TaskView): void {
  taskStore.replaceTask(task)
  deleteGameId.value = null
}

function dismissTask(taskId: string): void {
  const task = taskStore.getTask(taskId)
  if (!task || task.state !== 'FINISHED') return
  const next = new Set(dismissedTaskIds.value)
  next.add(taskId)
  while (next.size > 200) {
    const oldest = next.values().next().value
    if (typeof oldest !== 'string') break
    next.delete(oldest)
  }
  dismissedTaskIds.value = next
  persistDismissedTaskIds(next)
}

function closeLocalSaves(): void {
  if (pendingConfirm.value || confirmBusy.value || deletingCloud.value) return
  planBusy.value = false
  planRequestSeq += 1
  localSavesGameId.value = null
  localActionError.value = null
}

function retryLocalSaves(): void {
  if (localSavesGameId.value) void store.loadLocalSaves(localSavesGameId.value, true)
}

async function deleteCloudVersion(snapshotId: string): Promise<void> {
  const gameId = localSavesGameId.value
  if (!gameId || cooldown.value || deletingCloud.value || planBusy.value || pendingConfirm.value || state.gamesById[gameId]?.processState !== 'STOPPED') return
  const snapshot = state.cloudSnapshotsByGame[gameId]?.find(item => item.snapshotId === snapshotId && item.gameId === gameId)
  if (!snapshot || state.cloudSnapshotsLoadingByGame[gameId] || conflict(gameId)) return
  deletingCloud.value = true
  localActionError.value = null
  try {
    await ipc.deleteCloudSnapshot({ gameId, bindingId: snapshot.bindingId, snapshotId })
    store.invalidateCloudSnapshots(gameId)
    void store.refreshGame(gameId)
    if (localSavesGameId.value === gameId) loadCloud(gameId)
  } catch (error) {
    if (error instanceof ipc.IpcTransportError || (error instanceof ipc.IpcBusinessError &&
      (error.next === 'RECHECK_ORIGINAL_PATH' || ['CLOUD_OUTCOME_UNKNOWN', 'CLOUD_DELETE_FAILED'].includes(error.code)))) {
      store.markDeleteUnknown(snapshot)
      loadCloud(gameId)
      void store.refreshGame(gameId)
    } else localActionError.value = ipc.errorText(error)
  } finally {
    deletingCloud.value = false
  }
}

function retryCloudSnapshots(): void {
  if (localSavesGameId.value) loadCloud(localSavesGameId.value, true)
}

function planInputFor(request: PlanRequest): PlanActionInput {
  const input: PlanActionInput = { gameId: request.gameId, action: request.action }
  if (typeof request.bindingId === 'string' && request.bindingId) input.bindingId = request.bindingId
  if (typeof request.snapshotId === 'string' && request.snapshotId) input.snapshotId = request.snapshotId
  if (request.options) input.options = request.options
  return input
}

async function checkedPlan(request: PlanRequest): Promise<PlanActionResult> {
  const plan = await ipc.planAction(planInputFor(request))
  if (plan.gameId !== request.gameId || plan.action !== request.action ||
    (request.snapshotId && (plan.snapshotId !== request.snapshotId ||
      (plan.bindingId ?? null) !== (request.bindingId ?? null) ||
      (plan.snapshot && (plan.snapshot.snapshotId !== request.snapshotId || plan.snapshot.gameId !== request.gameId)))) ||
    (request.action === 'UNDO_CLEAR' && plan.options.recoveryId !== request.options?.recoveryId)) {
    throw new Error('预检目标发生变化，请重新选择存档')
  }
  return plan
}

async function requestPlan(request: PlanRequest): Promise<void> {
  if (planBusy.value || deletingCloud.value || pendingConfirm.value || conflict(request.gameId)) return
  if (cooldown.value && (request.bindingId || request.action === 'CLOUD_BACKUP')) return
  planBusy.value = true
  planningCloud.value = Boolean(request.bindingId)
  localActionError.value = null
  const seq = ++planRequestSeq
  try {
    const plan = await checkedPlan(request)
    const dialogRequest = localSavesGameId.value === request.gameId
    const quickCloudRequest = localSavesGameId.value === null && request.action === 'CLOUD_BACKUP'
    // 弹窗已关闭、取消了确认，或这份响应不属于当前打开的本地存档弹窗。
    if (seq !== planRequestSeq || !(dialogRequest || quickCloudRequest)) return
    confirmError.value = null
    confirmErrorCanReplan.value = false
    pendingConfirm.value = { request, plan }
  } catch (error) {
    if (seq !== planRequestSeq) return
    const dialogRequest = localSavesGameId.value === request.gameId
    const quickCloudRequest = localSavesGameId.value === null && request.action === 'CLOUD_BACKUP'
    if (!(dialogRequest || quickCloudRequest)) return
    const info = actionErrorInfo(error)
    bigPicture.value?.playResult('failure')
    if (quickCloudRequest && !dialogRequest) {
      store.setNotice(info.message)
      return
    }
    // 预检失败不弹确认框、不调用 startAction；错误以纯文本留在本地存档弹窗内。
    localActionError.value = info.message
  } finally {
    if (seq === planRequestSeq) planBusy.value = false
  }
}

function beginLocalAction(action: 'BACKUP' | 'CLEAR_LOCAL'): void {
  const game = localSavesGame.value
  if (!game) return
  void requestPlan({ gameId: game.gameId, gameName: game.name, action })
}

function beginSnapshotAction(action: 'RESTORE' | 'RESTORE_AND_LAUNCH', snapshotId: string): void {
  const game = localSavesGame.value
  if (!game) return
  void requestPlan({ gameId: game.gameId, gameName: game.name, action, snapshotId })
}

function beginUndoClear(recoveryId: string): void {
  const game = localSavesGame.value
  if (!game) return
  void requestPlan({
    gameId: game.gameId,
    gameName: game.name,
    action: 'UNDO_CLEAR',
    options: { recoveryId },
  })
}

function beginCloudBackup(gameId?: string): void {
  const game = gameId
    ? (state.detailsById[gameId] ?? state.gamesById[gameId] ?? null)
    : localSavesGame.value
  if (!game) return
  void requestPlan({ gameId: game.gameId, gameName: game.name, action: 'CLOUD_BACKUP' })
}

function beginCloudSnapshotAction(
  action: 'RESTORE' | 'RESTORE_AND_LAUNCH',
  snapshotId: string,
): void {
  const game = localSavesGame.value
  if (!game) return
  const snapshot = (state.cloudSnapshotsByGame[game.gameId] ?? []).find(
    (item) => item.snapshotId === snapshotId,
  )
  if (!snapshot) return
  void requestPlan({
    gameId: game.gameId,
    gameName: game.name,
    action,
    bindingId: snapshot.bindingId,
    snapshotId: snapshot.snapshotId,
  })
}

async function onStorageChanged(): Promise<void> {
  pendingExits.value.clear()
  if (planBusy.value) closeLocalSaves()
  store.clearCloudSnapshots()
  await reloadLibrary()
  void drainAutoBackupQueue()
  const gameId = localSavesGameId.value ?? state.selectedGameId
  if (gameId) {
    await store.refreshGame(gameId)
    if (localSavesGameId.value) loadCloud(gameId)
  }
}

async function onCloudAdopted(gameId: string): Promise<void> {
  if (guide.value) finishGuide()
  storageOpen.value = false
  await reloadLibrary()
  await store.selectGame(gameId)
  store.setNotice('已关联游戏，请选择要恢复的云端版本')
  await openLocalSaves(gameId)
}

function cancelPlan(): void {
  if (confirmBusy.value) return
  planRequestSeq += 1
  pendingConfirm.value = null
  confirmError.value = null
  confirmErrorCanReplan.value = false
}

async function confirmPlan(confirmations: string[]): Promise<void> {
  const pending = pendingConfirm.value
  if (!pending || confirmBusy.value || confirmErrorCanReplan.value || conflict(pending.request.gameId)) return
  if (confirmWait.value) return
  confirmBusy.value = true
  confirmError.value = null
  confirmErrorCanReplan.value = false
  try {
    taskStore.replaceTask(await submitPlan(pending.request.gameId, pending.plan.planId, confirmations))
    planRequestSeq += 1
    pendingConfirm.value = null
    localSavesGameId.value = null
    localActionError.value = null
  } catch (error) {
    if (unresolved.value.some(item => item.gameId === pending.request.gameId)) {
      pendingConfirm.value = null
      localSavesGameId.value = null
      store.setNotice('提交结果待核对')
      return
    }
    const info = actionErrorInfo(error)
    bigPicture.value?.playResult('failure')
    confirmError.value = info.message
    // 过期 / 目标变化 / 预览过期 / 确认项不符：显示“重新预检”，用同一份参数重新取计划。
    confirmErrorCanReplan.value = shouldReplanAfterError(info)
  } finally {
    confirmBusy.value = false
  }
}

async function replanPending(): Promise<void> {
  const pending = pendingConfirm.value
  if (!pending || confirmBusy.value || confirmWait.value) return
  const seq = ++planRequestSeq
  confirmBusy.value = true
  confirmError.value = null
  try {
    const plan = await checkedPlan(pending.request)
    if (seq === planRequestSeq && pendingConfirm.value?.plan.planId === pending.plan.planId) {
      pendingConfirm.value = { request: pending.request, plan }
      confirmErrorCanReplan.value = false
    }
  } catch (error) {
    if (seq !== planRequestSeq) return
    const info = actionErrorInfo(error)
    confirmError.value = info.message
    confirmErrorCanReplan.value = true
  } finally {
    confirmBusy.value = false
  }
}

// ---------------------------------------------------------------------------
// 任务：显式继续核对 / 取消，以及恢复成功但启动失败时的仅重试启动
// ---------------------------------------------------------------------------

function setTaskActionError(taskId: string, message: string | null): void {
  const next = { ...taskActionErrors.value }
  if (message === null) delete next[taskId]
  else next[taskId] = message
  taskActionErrors.value = next
}

async function onResumeTask(taskId: string): Promise<void> {
  if (taskActionBusyId.value) return
  taskActionBusyId.value = taskId
  setTaskActionError(taskId, null)
  try {
    const task = await ipc.resumeTask({ taskId })
    taskStore.replaceTask(task)
  } catch (error) {
    setTaskActionError(taskId, actionErrorInfo(error).message)
  } finally {
    taskActionBusyId.value = null
  }
}

async function onCancelTask(taskId: string): Promise<void> {
  if (taskActionBusyId.value) return
  taskActionBusyId.value = taskId
  setTaskActionError(taskId, null)
  try {
    const task = await ipc.cancelTask({ taskId })
    taskStore.replaceTask(task)
  } catch (error) {
    // TASK_CANNOT_CANCEL 不是意外：任务仍有在途意图，保留任务并引导先“继续核对”。
    setTaskActionError(taskId, cancelErrorMessage(error))
  } finally {
    taskActionBusyId.value = null
  }
}

async function onRetryLaunch(taskId: string, gameId: string): Promise<void> {
  if (retryLaunchBusyId.value) return
  retryLaunchBusyId.value = taskId
  try {
    if (await onLaunch(gameId) && !retryLaunchDoneIds.value.includes(taskId)) {
      retryLaunchDoneIds.value = [...retryLaunchDoneIds.value, taskId]
    }
  } finally {
    retryLaunchBusyId.value = null
  }
}
</script>

<template>
<div class="app-shell" :class="{ 'is-big-picture': bigPictureOpen }">
    <header class="topbar" data-tauri-drag-region>
      <button class="brand" type="button" aria-label="GameHub 首页" @click="openLibraryGame(state.selectedGameId ?? state.gameOrder[0] ?? null)">
        <span class="brand-mark" aria-hidden="true">
          <svg viewBox="0 0 24 24" width="19" height="19" fill="none">
            <path d="M7.5 8.2h9a3.5 3.5 0 0 1 3.4 2.7l1 4.3a2.3 2.3 0 0 1-4 2l-2-1.7h-5.8l-2 1.7a2.3 2.3 0 0 1-4-2l1-4.3a3.5 3.5 0 0 1 3.4-2.7Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" />
            <path d="M8 11.5v3M6.5 13h3M15.5 12h.01M17.5 14h.01" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
          </svg>
        </span>
        <span>Game<span class="brand-accent">Hub</span></span>
      </button>

      <nav v-if="state.gameOrder.length" class="records-nav" aria-label="桌面模式">
        <button :aria-current="!recordsOpen ? 'page' : undefined" @click="recordsOpen = false">游戏库</button>
        <button :aria-current="recordsOpen ? 'page' : undefined" @click="recordsOpen = true">游戏记录</button>
      </nav>
      <div class="top-actions" data-tauri-drag-region>
        <button
          class="storage-chip"
          :class="`is-${state.storage.state.toLowerCase()}`"
          type="button"
          :title="state.storage.message"
          @click="openStorageForGame"
        >
          <UiIcon :name="state.storage.state === 'CONNECTED' ? 'saved' : 'cloud'" />{{ storageLabel }}
        </button>
        <button
          class="btn btn-quiet"
          type="button"
          data-testid="open-big-picture"
          title="全屏手柄/大屏模式"
          @click="openBigPicture"
        >
          <UiIcon name="screen" />大屏模式
        </button>
        <button type="button" class="btn btn-quiet settings-button" title="设置" aria-label="设置" @click="settings?.showModal()"><UiIcon name="settings" /></button>
      </div>
      <div class="window-controls" role="group" aria-label="窗口控制">
        <button class="window-control" type="button" aria-label="最小化窗口" title="最小化" @click="minimizeWindow">
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M3 8.5h10" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" /></svg>
        </button>
        <button class="window-control" type="button" aria-label="最大化或还原窗口" title="最大化 / 还原" @click="toggleMaximizeWindow">
          <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><rect x="3.2" y="3.2" width="9.6" height="9.6" rx="0.8" fill="none" stroke="currentColor" stroke-width="1.2" /></svg>
        </button>
        <button class="window-control window-control-close" type="button" aria-label="关闭 GameHub" title="关闭" @click="closeWindow()">
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M3.5 3.5l9 9M12.5 3.5l-9 9" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" /></svg>
        </button>
      </div>
    </header>

    <div v-if="state.loading && !state.gameOrder.length" class="center-state" role="status">
      <div class="loader" aria-hidden="true"></div>
      <p>正在读取本地游戏库…</p>
    </div>

    <main v-else-if="state.fatalError" class="center-state center-state-error" role="alert">
      <div class="error-badge" aria-hidden="true">!</div>
      <h1>无法读取本地游戏库</h1>
      <p>{{ state.fatalError }}</p>
      <p class="muted">为避免覆盖已有数据，GameHub 没有创建空库。请修复或恢复数据文件后重试。</p>
      <button class="btn btn-primary" type="button" @click="reloadLibrary()">重试读取</button>
    </main>

    <main v-else-if="!state.gameOrder.length" class="empty-library">
      <div class="empty-orbit orbit-one" aria-hidden="true"></div>
      <div class="empty-orbit orbit-two" aria-hidden="true"></div>
      <div class="empty-card">
        <div class="empty-art" aria-hidden="true">
          <svg viewBox="0 0 160 112" width="160" height="112" fill="none">
            <rect x="18" y="17" width="124" height="78" rx="18" fill="url(#gh-empty-fill)" stroke="#5B86C8" stroke-opacity=".42" />
            <path d="M54 56h20M64 46v20" stroke="#86F5B5" stroke-width="5" stroke-linecap="round" />
            <circle cx="103" cy="48" r="3.5" fill="#7BC0FF" />
            <circle cx="112" cy="62" r="3.5" fill="#F7C96A" />
            <circle cx="98" cy="67" r="3.5" fill="#B197FF" />
            <defs>
              <linearGradient id="gh-empty-fill" x1="20" y1="20" x2="140" y2="96" gradientUnits="userSpaceOnUse">
                <stop stop-color="#183665" /><stop offset="1" stop-color="#101F3A" />
              </linearGradient>
            </defs>
          </svg>
        </div>
        <h1>添加第一款游戏</h1>
        <p class="empty-copy">把游戏程序（.exe）或快捷方式（.lnk）拖到这里，每次一个。</p>
        <div class="empty-actions">
          <button class="btn btn-primary btn-large" data-testid="add-game" type="button" @click="openAdd">
            <UiIcon name="plus" />添加游戏
          </button>
          <button class="btn btn-secondary btn-large" type="button" @click="storageOpen = true"><UiIcon name="cloud" />从网盘找回</button>
        </div>
        <ul v-if="guide" class="onboarding-steps">
          <li><UiIcon name="grid" /><strong>统一启动</strong><small>集中管理不同硬盘上的游戏</small></li>
          <li><UiIcon name="history" /><strong>自动备份</strong><small>开启后，退出游戏时备份进度</small></li>
          <li><UiIcon name="cloud" /><strong>跨设备恢复</strong><small>连接网盘，在新电脑上接着玩</small></li>
        </ul>
        <button v-if="guide" type="button" class="btn btn-quiet btn-small" @click="finishGuide">跳过引导</button>
      </div>
    </main>

    <PlayRecords v-else-if="recordsOpen" :games="bigPictureGames" @back="recordsOpen = false" @game="openLibraryGame" />
    <main v-else class="workspace">
      <GameList
        :games="state.gameOrder.map((id) => state.gamesById[id]).filter((game): game is GameSummary => Boolean(game))"
        :selected-id="state.selectedGameId"
        :tasks="activeTasks"
        @add="openAdd"
        @recover="storageOpen = true"
        @select="store.selectGame"
        @edit="openEdit"
        @change-icon="(id) => openEdit(id, true)"
      />
      <section ref="detailPane" class="detail-pane" :data-guide="guideStep" aria-live="polite" :aria-busy="!!displayedGame && !selectedDetail">
        <GameDetail
          v-if="displayedGame"
          :art-revision="artRevision[displayedGame.gameId] ?? 0"
          :game="displayedGame"
          :storage="state.storage"
          v-bind="selectedLocalSaves"
          :active-task="selectedActiveTask"
          @launch="onLaunch"
          @terminate="terminateGame"
          @edit="openEdit"
          :operation="saveOperation || cloudWait || conflict(displayedGame.gameId)"
          :busy-label="conflict(displayedGame.gameId)"
          :terminating="terminatingGames.has(displayedGame.gameId)"
          @refresh-cloud="(id) => loadCloud(id, true)"
          @preview-cloud="previewCloud"
          @open-location="onOpenLocation"
          @unlink="askUnlink"
          @open-local-saves="openLocalSaves"
          @open-storage="openStorageForGame"
          @delete-game="openDeleteGame"
          @cloud-backup="beginCloudBackup"
        >
          <template #beforeSaves>
            <GuideHint v-if="guideStep === 'launch' || guideStep === 'path'" :step="guideStep" @skip="finishGuide" />
          </template>
          <GuideHint v-if="guide && (guideStep === 'backup' || guideStep === 'cloud' || guideStep === 'configure' || guideStep === 'retry')"
            :step="guideStep" @skip="finishGuide" @connect="openStorageForGame" @local="guide.localOnly = true" />
          <TaskStrip
            v-if="selectedGameTasks.length"
            :tasks="selectedGameTasks"
            :action-busy-task-id="taskActionBusyId"
            :action-errors="taskActionErrors"
            :retry-launch-busy-id="retryLaunchBusyId"
            :launch-retried-ids="retryLaunchDoneIds"
            @resume="onResumeTask"
            @refresh="taskStore.refreshTask"
            @cancel="onCancelTask"
            @retry-launch="onRetryLaunch"
            @dismiss="dismissTask"
          />
        </GameDetail>
        <div v-else-if="selectedGame" class="detail-loading" role="status">
          <p class="muted">{{ state.detailErrorByGame[selectedGame.gameId] || `无法读取“${selectedGame.name}”的详情` }}</p>
          <button class="btn btn-secondary" @click="store.ensureDetail(selectedGame.gameId)">重新读取</button>
        </div>
      </section>
    </main>

    <dialog v-if="closePrompt" ref="exitDialog" class="exit-prompt action-dialog" aria-labelledby="exit-title" @cancel.prevent="closePrompt = false">
      <h2 id="exit-title">仍有游戏或任务在运行</h2>
      <p>退出可能中断任务、计时和自动备份。建议最小化窗口。</p>
      <div class="action-dialog-actions">
        <button class="btn btn-quiet-bordered" type="button" @click="closePrompt = false">取消</button>
        <button class="btn btn-primary" type="button" @click="closeWindow(true)">仍然退出</button>
      </div>
    </dialog>
    <Transition name="toast">
      <div v-if="unresolved[0]" class="toast" role="alert">
        <span>{{ unresolved[0].name }} · {{ unresolved[0].error || '提交结果待核对' }}</span>
        <button :disabled="checkingReceipt" @click="reconcile(unresolved[0].gameId)">核对结果</button>
      </div>
      <div v-else-if="state.notice" class="toast" role="status">
        <span>{{ state.notice }}</span>
        <button type="button" aria-label="关闭提示" @click="store.setNotice(null)">×</button>
      </div>
    </Transition>

    <dialog ref="settings" class="desktop-settings" aria-labelledby="settings-title" @click.self="settings?.close()">
      <div>
        <header class="editor-head"><h2 id="settings-title">设置</h2><button type="button" class="icon-button" aria-label="关闭设置" @click="settings?.close()">×</button></header>
        <div class="settings-row"><UiIcon name="moon" />桌面配色
          <select v-model="theme" class="btn btn-secondary" aria-label="桌面配色" data-testid="theme-toggle">
            <option v-for="choice in themes" :key="choice.id" :value="choice.id">{{ choice.label }}</option>
          </select>
        </div>
        <div class="settings-row"><UiIcon name="sound" />大屏 UI 音效
          <button type="button" class="btn btn-secondary" data-testid="ui-sound-settings" @click="settings?.close(); soundSettingsOpen = true">音效设置</button>
        </div>
        <div class="settings-row"><UiIcon name="info" />新手引导
          <button type="button" class="btn btn-secondary" data-testid="replay-guide" @click="settings?.close(); startGuide(state.selectedGameId)">重新查看</button>
        </div>
        <div class="settings-row"><UiIcon name="cloud" />{{ storageLabel }}
          <button type="button" class="btn btn-secondary" @click="settings?.close(); storageOpen = true">管理连接</button>
        </div>
        <div class="settings-row"><UiIcon name="screen" />GameHub v{{ version }}
          <button type="button" class="btn btn-secondary" data-testid="check-updates" @click="settings?.close(); runUpdateCheck(true)">检查更新</button>
        </div>
      </div>
    </dialog>
    <MissingSavePathPrompt
      v-if="missingSavePrompt"
      ref="pathPromptDialog"
      :key="missingSavePrompt.detail.gameId"
      :controller="bigPictureOpen"
      :game-name="missingSavePrompt.detail.name"
      :program-path="missingSavePrompt.detail.programPath"
      :candidates="missingSavePrompt.candidates"
      :busy="missingSaveBusy"
      :error="missingSaveError"
      @confirm="confirmMissingSavePath"
      @skip="closeMissingSavePrompt"
    />
    <GameEditor
      v-if="editor"
      :key="editor.key"
      :game="editor.game"
      :drop-path="editor.dropPath"
      :start-artwork="editor.artwork"
      :guided="guide?.gameId === null && editor.gameId === null"
      @skip="finishGuide"
      @media-pending="refreshArtwork"
      @saved="onSaved"
      @cancel="editor = null"
    />

    <ActionDialog
      v-if="unlinkTarget"
      :open="true"
      title="移出游戏列表？"
      :description="`仅移出“${unlinkTarget.name}”，保留游戏文件、配图和所有存档。`"
      confirm-label="移出列表"
      :danger="true"
      :busy="unlinking"
      @confirm="confirmUnlink"
      @cancel="unlinkTarget = null"
    />
    <StorageDialog
      :open="storageOpen"
      :storage="state.storage"
      :backup-game="guidedBackup?.name"
      :can-backup="Boolean(guidedBackup?.allowedActions.includes('CLOUD_BACKUP') && !selectedActiveTask && !saveOperation && !cloudWait && !conflict(guidedBackup.gameId))"
      @backup="startFirstBackup"
      @close="storageOpen = false"
      @changed="onStorageChanged"
      @adopted="onCloudAdopted"
    />
    <UiSoundSettingsDialog v-if="soundSettingsOpen" @close="soundSettingsOpen = false" />

    <LocalSaveDialog
      v-if="localSavesGame && !bigPictureOpen"
      v-bind="localSavesView"
      :start-local="startLocal"
      :initial-snapshot-id="initialSnapshotId"
      :version-keys="versionKeys"
      @load-cloud="localSavesGameId && loadCloud(localSavesGameId)"
      :game="localSavesGame"
      :storage="state.storage"
      :action-error="localActionError"
      :blocked="Boolean(pendingConfirm)"
      @close="closeLocalSaves"
      @retry="retryLocalSaves"
      @backup="beginLocalAction('BACKUP')"
      @restore="(snapshotId) => beginSnapshotAction('RESTORE', snapshotId)"
      @restore-launch="(snapshotId) => beginSnapshotAction('RESTORE_AND_LAUNCH', snapshotId)"
      @clear-local="beginLocalAction('CLEAR_LOCAL')"
      @undo-clear="beginUndoClear"
      @retry-cloud="retryCloudSnapshots"
      @delete-cloud="deleteCloudVersion"
      :operation="dialogOperation"
      :cloud-wait="cloudWait"
      :locked="planBusy || deletingCloud"
      @cloud-backup="beginCloudBackup"
      @restore-cloud="(snapshotId) => beginCloudSnapshotAction('RESTORE', snapshotId)"
      @restore-cloud-launch="(snapshotId) => beginCloudSnapshotAction('RESTORE_AND_LAUNCH', snapshotId)"
    />

    <BigPicture
      v-if="bigPictureOpen"
      ref="bigPicture"
      v-model:theme="screenTheme"
      v-model:layout="layout"
      :exit-prompt="closePrompt"
      @exit-input="exitInput"
      :path-prompt="Boolean(missingSavePrompt)"
      @path-input="pathPromptDialog?.handleAction($event)"
      :games="bigPictureGames"
      :initial-game-id="state.selectedGameId"
      :version-keys="versionKeys"
      :blocked="bigPictureBlocked"
      :tasks="allTasks"
      :busy-games="busyGames"
      :terminating-games="terminatingGames"
      :unresolved="unresolved"
      :checking-receipt="checkingReceipt"
      :action-busy-task-id="taskActionBusyId"
      :action-errors="taskActionErrors"
      :retry-launch-busy-id="retryLaunchBusyId"
      :launch-retried-ids="retryLaunchDoneIds"
      @reconcile="reconcile"
      @retry-launch="onRetryLaunch"
      @dismiss="dismissTask"
      :local-saves-game="localSavesGame"
      :detail-error="localSavesGameId ? state.detailErrorByGame[localSavesGameId] : undefined"
      :local-saves-view="localSavesGame ? localSavesView : null"
      :local-action-error="localActionError"
      :pending-confirm="pendingConfirm"
      :confirm-busy="confirmBusy"
      :confirm-waiting="Boolean(confirmWait)"
      :confirm-error="confirmWait || confirmError"
      :confirm-can-replan="confirmErrorCanReplan"
      :cloud-connected="state.storage.state === 'CONNECTED'"
      @close="closeBigPicture"
      @launch="onLaunch"
      @terminate="terminateGame"
      @request-detail="store.ensureDetail"
      @open-local-saves="openLocalSaves"
      @close-saves="closeLocalSaves"
      @backup-local="beginLocalAction('BACKUP')"
      @clear-local="beginLocalAction('CLEAR_LOCAL')"
      @undo-clear="beginUndoClear"
      @restore-local="(snapshotId) => beginSnapshotAction('RESTORE', snapshotId)"
      @restore-local-launch="(snapshotId) => beginSnapshotAction('RESTORE_AND_LAUNCH', snapshotId)"
      @retry-local="retryLocalSaves"
      @upload-cloud="beginCloudBackup()"
      @load-cloud="localSavesGameId && loadCloud(localSavesGameId)"
      @refresh-cloud="retryCloudSnapshots"
      @delete-cloud="deleteCloudVersion"
      :operation="saveOperation || (!activeTasks.some(task => task.gameId === localSavesGameId) ? dialogOperation : '')"
      :deleting="deletingCloud"
      :locked="planBusy || deletingCloud"
      :cloud-wait="cloudWait"
      @resume="onResumeTask"
      @refresh-task="taskStore.refreshTask"
      @cancel-task="onCancelTask"
      :notice="state.notice"
      @restore-cloud="(snapshotId) => beginCloudSnapshotAction('RESTORE', snapshotId)"
      @restore-cloud-launch="(snapshotId) => beginCloudSnapshotAction('RESTORE_AND_LAUNCH', snapshotId)"
      @confirm="confirmPlan"
      @cancel-confirm="cancelPlan"
      @replan="replanPending"
    />

    <UpdateDialog
      :open="updateOpen && !bigPictureOpen"
      :status="updateStatus"
      :info="updateInfo"
      :error="updateError"
      @close="updateOpen = false"
      @retry="runUpdateCheck(true)"
      @open="openUpdateUrl"
    />

    <DeleteGameDialog
      v-if="deleteGame"
      :key="deleteGame.gameId"
      :game="deleteGame"
      @close="closeDeleteGame"
      @started="onDeleteTaskStarted"
    />

    <ActionConfirmDialog
      v-if="pendingConfirm && !bigPictureOpen"
      :plan="pendingConfirm.plan"
      :game-name="pendingConfirm.request.gameName"
      :busy="confirmBusy"
      :error="confirmWait || confirmError"
      :waiting="Boolean(confirmWait)"
      :can-replan="confirmErrorCanReplan"
      @confirm="confirmPlan"
      @cancel="cancelPlan"
      @replan="replanPending"
    />
  </div>
</template>
