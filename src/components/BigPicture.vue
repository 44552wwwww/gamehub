<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import * as ipc from '../ipc/client'
import { formatDateTime, progressPercent } from '../utils/format'
import { canResumeTask, taskLabel } from '../state/actions'
import type {
  CloudSnapshotInfo,
  PlanActionResult,
  RecoveryItem,
  SnapshotInfo,
  TaskView,
} from '../ipc/contracts'
import { UI_SOUND_ACTIONS, loadUiSoundSelection, uiSoundUrlForAction, type UiSoundKind } from '../state/uiSounds'
import UiIcon from './UiIcon.vue'
import { edgeFeedback } from './useMotion'
import BigPictureSaves from './BigPictureSaves.vue'
import PlayRecords from './PlayRecords.vue'
import BigPictureConfirm from './BigPictureConfirm.vue'
import AutoBackupToggle from './AutoBackupToggle.vue'
import TaskStrip from './TaskStrip.vue'
import { useBigPictureArt, type BigPictureGame } from './useBigPictureArt'
import { layouts, themes, type ScreenLayout, type AppTheme } from '../state/theme'
import PaperDoodles from './PaperDoodles.vue'
import UiSoundSettingsDialog from './UiSoundSettingsDialog.vue'

const theme = defineModel<AppTheme>('theme', { default: 'dark' })
const layout = defineModel<ScreenLayout>('layout', { default: 'cinema' })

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
  games: BigPictureGame[]
  initialGameId?: string | null
  versionKeys?: Map<string, string>
  blocked?: boolean
  exitPrompt?: boolean
  pathPrompt?: boolean
  tasks?: TaskView[]
  localSavesGame?: BigPictureGame | null
  detailError?: string
  localSavesView?: SavesView | null
  localActionError?: string | null
  pendingConfirm?: { plan: PlanActionResult; request: { gameName: string; gameId: string; action: string } } | null
  confirmBusy?: boolean
  confirmWaiting?: boolean
  confirmError?: string | null
  confirmCanReplan?: boolean
  operation?: string
  deleting?: boolean
  locked?: boolean
  cloudWait?: string
  busyGames?: { gameId: string; label: string }[]
  terminatingGames?: ReadonlySet<string>
  unresolved?: { gameId: string; name: string; error?: string }[]
  checkingReceipt?: boolean
  actionBusyTaskId?: string | null
  actionErrors?: Record<string, string>
  retryLaunchBusyId?: string | null
  launchRetriedIds?: string[]
  notice?: string | null
  cloudConnected?: boolean
}>()

const emit = defineEmits<{
  exitInput: [action: string]
  pathInput: [action: string]
  close: [gameId?: string, target?: 'edit' | 'storage']
  reconcile: [gameId: string]
  retryLaunch: [taskId: string, gameId: string]
  dismiss: [taskId: string]
  requestDetail: [gameId: string]
  launch: [gameId: string]
  terminate: [gameId: string]
  openLocalSaves: [gameId: string]
  closeSaves: []
  backupLocal: []
  clearLocal: []
  undoClear: [recoveryId: string]
  restoreLocal: [snapshotId: string]
  restoreLocalLaunch: [snapshotId: string]
  retryLocal: []
  uploadCloud: []
  loadCloud: []
  deleteCloud: [snapshotId: string]
  resume: [taskId: string]
  refreshTask: [taskId: string]
  cancelTask: [taskId: string]
  refreshCloud: []
  restoreCloud: [snapshotId: string]
  restoreCloudLaunch: [snapshotId: string]
  confirm: [confirmations: string[]]
  cancelConfirm: []
  replan: []
}>()

const games = computed(() => {
  const timestamp = (game: BigPictureGame) => Date.parse(game.lastPlayedAt ?? '') || 0
  return [...props.games].sort((a, b) => timestamp(b) - timestamp(a))
})
const selectedId = ref(props.initialGameId)
const selectedIndex = computed(() => Math.max(0, games.value.findIndex(game => game.gameId === selectedId.value)))
const selected = computed(() => games.value[selectedIndex.value] ?? null)
const terminating = computed(() => Boolean(selected.value && props.terminatingGames?.has(selected.value.gameId)))
const stopAction = computed(() => terminating.value || selected.value?.processState === 'RUNNING')
const stopIcon = computed(() => terminating.value ? 'refresh' : 'stop')
const stopAttrs = computed(() => ({ class: { 'is-stop': stopAction.value }, 'aria-busy': terminating.value || undefined }))
const railStart = computed(() => Math.max(0, Math.min(selectedIndex.value - 2, games.value.length - 5)))
const rail = computed(() => games.value.slice(railStart.value, railStart.value + 5))
const nearby = computed(() => {
  const list = games.value
  if (!list.length) return []
  const index = selectedIndex.value
  const next = list[(index + 1) % list.length]!
  const previous = list[(index + list.length - 1) % list.length]!
  return [...new Set([list[index]!, next, previous, ...rail.value])]
})
const requested = new Map<string, number | undefined>()
watch(nearby, list => {
  for (const game of list) {
    if (requested.get(game.gameId) === game.revision) continue
    requested.set(game.gameId, game.revision)
    emit('requestDetail', game.gameId)
  }
}, { immediate: true })
const railTitle = computed(() => rail.value.every(game => game.lastPlayedAt) ? '最近游玩' : '游戏库')
const gameRunning = computed(() => props.games.some((game) => game.processState === 'RUNNING'))
const controllerClaimed = ref(false)
const controllerLocked = computed(() => gameRunning.value && !controllerClaimed.value)
function releaseController(): void {
  controllerClaimed.value = false
}
watch(() => props.games.filter(game => game.processState === 'RUNNING').map(game => game.gameId).sort().join('|'), releaseController)
const now = ref(new Date())
const gamepadName = ref('')
const muted = ref(false)
const soundSettingsOpen = ref(false)
const soundSettingsRef = ref<InstanceType<typeof UiSoundSettingsDialog> | null>(null)
const pages = ['游戏', '游戏记录', '存档管理'] as const
const page = ref<'home' | 'records' | 'saves'>('home')
const recordsRef = ref<InstanceType<typeof PlayRecords>>()
const rememberedTabs = new Map<string, 'local' | 'cloud'>()
const versionKeys = props.versionKeys ?? new Map<string, string>()
let fromDetail = false
const initialTab = ref<'local' | 'cloud'>('local')
const home = ref<HTMLElement | null>(null)
const header = ref<HTMLElement | null>(null)
const quickActions = ['全部游戏', '游戏详情', '存档管理', '外观与音效'] as const
const quickIcons = ['grid', 'info', 'cloud', 'palette'] as const
const panel = ref<Exclude<typeof quickActions[number], '存档管理'> | '更多选项' | '后台任务' | '返回桌面模式？' | null>(null)
const actionIndex = ref(-1)
const cards = computed(() => layout.value === 'cards')
const scene = computed(() => page.value === 'saves' ? 'saves' : cards.value ? 'hidden' : 'home')
const { layers, cover, logo } = useBigPictureArt(nearby, selected, scene)
let appearanceFromMore = false
watch(layout, () => { actionIndex.value = -1 })
const currentPage = computed(() => page.value === 'saves' ? 2 : page.value === 'records' ? 1 : 0)
const modalOpen = computed(() => Boolean(soundSettingsOpen.value || panel.value || props.pendingConfirm || savesRef.value?.modal))
const panelBody = ref<HTMLElement | null>(null)
function focusPanelButton(button?: HTMLElement | null): void {
  if (!button) return
  button.focus({ preventScroll: true })
  button.scrollIntoView?.({ block: 'nearest' })
}
function pointPanel(event: PointerEvent): void {
  if (!event.movementX && !event.movementY) return
  const button = (event.target as Element).closest('button:not(:disabled)')
  if (button instanceof HTMLButtonElement && document.activeElement !== button) button.focus({ preventScroll: true })
}
const savesRef = ref<InstanceType<typeof BigPictureSaves> | null>(null)
const confirmRef = ref<InstanceType<typeof BigPictureConfirm> | null>(null)
const activeTasks = computed(() => (props.tasks ?? []).filter((task) => task.state !== 'FINISHED'))
const taskCount = computed(() => activeTasks.value.length + (props.unresolved?.length ?? 0))
const focusedTask = computed(
  () => activeTasks.value.find(canResumeTask) ??
    activeTasks.value.find((task) => task.gameId === selected.value?.gameId) ?? activeTasks.value[0] ?? null,
)
const orderedTasks = computed(() => [...(props.tasks ?? [])].sort((first, second) =>
  Number(second.taskId === focusedTask.value?.taskId) - Number(first.taskId === focusedTask.value?.taskId) ||
  Number(first.state === 'FINISHED') - Number(second.state === 'FINISHED')))
// Only direct-launch actions go to launch_game. Recovery still goes through the
// existing snapshot picker and confirmation flow.
const primary = computed(() => {
  const game = selected.value
  if (!game) return { label: '', enabled: false }
  if (terminating.value) return { label: '正在结束…', enabled: false }
  if (game.processState === 'UNKNOWN') return { label: '运行状态待确认', enabled: false }
  if (game.processState === 'RUNNING') return { label: '结束游戏', enabled: true }
  const busy = props.busyGames?.find(item => item.gameId === game.gameId)
  if (busy) return { label: busy.label, enabled: false }
  if (activeTasks.value.some(task => task.gameId === game.gameId)) return { label: '任务处理中', enabled: false }
  if (game.installState === 'MISSING') return { label: '返回桌面重新关联', enabled: true }
  const enabled = game.allowedActions.includes(game.primaryAction)
  switch (game.primaryAction) {
    case 'LAUNCH':
    case 'LAUNCH_ONLY': return { label: '开始游戏', enabled }
    case 'START_NEW': return { label: '开始新游戏', enabled }
    case 'RESTORE_AND_LAUNCH': return { label: '选择存档', enabled }
    case 'CHOOSE_PROGRESS': return { label: '选择进度', enabled }
    case 'CONNECT_STORAGE': return { label: props.cloudConnected ? '查看备份' : '返回桌面连接网盘', enabled }
    case 'CHECK_PATH': return { label: '返回桌面检查路径', enabled }
    case 'RELINK': return { label: '返回桌面重新关联', enabled }
    default: return { label: '暂不可启动', enabled: false }
  }
})
const glyphs = computed(() =>
  /playstation|dualshock|dualsense|ps4|ps5/i.test(gamepadName.value)
    ? { a: '✕', b: '○', x: '□', y: '△', menu: 'Options', prev: 'L1', next: 'R1' }
    : { a: 'A', b: 'B', x: 'X', y: 'Y', menu: '☰', prev: 'LB', next: 'RB' },
)

let clockTimer: ReturnType<typeof setInterval> | null = null
let audioContext: AudioContext | null = null
let masterGain: GainNode | null = null
let unlistenGamepad: UnlistenFn | null = null
let gamepadUnmounted = false
type SoundKind = UiSoundKind
const uiSoundSelection = loadUiSoundSelection()
const sampleUrls: Record<SoundKind, string> = Object.fromEntries(
  UI_SOUND_ACTIONS.map(action => [action.kind, uiSoundUrlForAction(action.kind, uiSoundSelection)]),
) as Record<SoundKind, string>
const sampleBuffers = new Map<string, AudioBuffer>()
let samplesRequested = false

function ensureAudio(): AudioContext | null {
  try {
    if (!audioContext) {
      const AudioCtor = window.AudioContext
      if (!AudioCtor) return null
      audioContext = new AudioCtor()
      masterGain = audioContext.createGain()
      masterGain.gain.value = 0.82
      masterGain.connect(audioContext.destination)
    }
    return audioContext
  } catch {
    return null
  }
}

function unlockAudio(): void {
  const context = ensureAudio()
  if (context && context.state === 'suspended') void context.resume().catch(() => {})
}

async function preloadSamples(): Promise<void> {
  if (samplesRequested) return
  samplesRequested = true
  const context = ensureAudio()
  if (!context) return
  await Promise.all(
    [...new Set(Object.values(sampleUrls))].map(async url => {
      if (!url || sampleBuffers.has(url)) return
      try {
        const response = await fetch(url)
        const bytes = await response.arrayBuffer()
        const buffer = await context.decodeAudioData(bytes)
        if (Object.values(sampleUrls).includes(url)) sampleBuffers.set(url, buffer)
      } catch {
        // Synthesized fallback remains available.
      }
    }),
  )
}

function refreshUiSoundSelection(): void {
  const selection = loadUiSoundSelection()
  for (const action of UI_SOUND_ACTIONS) {
    sampleUrls[action.kind] = uiSoundUrlForAction(action.kind, selection)
  }
  for (const url of sampleBuffers.keys()) {
    if (!Object.values(sampleUrls).includes(url)) sampleBuffers.delete(url)
  }
  samplesRequested = false
  void preloadSamples()
}

function closeSoundSettings(): void {
  soundSettingsOpen.value = false
  refreshUiSoundSelection()
  nextTick(() => focusPanelButton(panelBody.value?.querySelector('[data-sound-settings]')))
}

function playSample(kind: SoundKind, volume: number): boolean {
  if (muted.value) return false
  try {
    const context = ensureAudio()
    const buffer = sampleBuffers.get(sampleUrls[kind] ?? '')
    if (!context || !buffer) return false
    if (context.state === 'suspended') void context.resume().catch(() => {})
    const source = context.createBufferSource()
    const gain = context.createGain()
    source.buffer = buffer
    gain.gain.value = volume
    source.connect(gain)
    gain.connect(masterGain ?? context.destination)
    source.start()
    return true
  } catch {
    return false
  }
}

function tone(
  frequency: number,
  duration = 0.06,
  offset = 0,
  options: { type?: OscillatorType; volume?: number; to?: number } = {},
): void {
  if (muted.value) return
  try {
    const context = ensureAudio()
    if (!context) return
    const start = context.currentTime + offset
    const oscillator = context.createOscillator()
    const gain = context.createGain()
    oscillator.type = options.type ?? 'sine'
    oscillator.frequency.setValueAtTime(frequency, start)
    if (options.to) oscillator.frequency.exponentialRampToValueAtTime(options.to, start + duration)
    gain.gain.setValueAtTime(0.0001, start)
    gain.gain.exponentialRampToValueAtTime(options.volume ?? 0.036, start + 0.008)
    gain.gain.exponentialRampToValueAtTime(0.0001, start + duration)
    oscillator.connect(gain)
    gain.connect(masterGain ?? context.destination)
    oscillator.start(start)
    oscillator.stop(start + duration + 0.02)
  } catch {
    // Audio is optional.
  }
}

function sound(kind: SoundKind): void {
  if (muted.value || !sampleUrls[kind]) return
  const moving = kind === 'move' || kind === 'game' || kind === 'page'
  const sampleVolume = moving ? 0.38 : kind === 'launch' ? 0.62 : 0.5
  if (playSample(kind, sampleVolume)) return
  if (kind === 'move') tone(620, 0.05, 0, { type: 'triangle', volume: 0.05, to: 560 })
  if (kind === 'game') tone(330, 0.085, 0, { volume: 0.055, to: 494 })
  if (kind === 'page') {
    tone(262, 0.12, 0, { to: 392 })
    tone(523, 0.15, 0.04, { to: 659 })
  }
  if (kind === 'confirm') {
    tone(610, 0.075, 0, { type: 'sine', volume: 0.065, to: 660 })
    tone(920, 0.12, 0.055, { type: 'sine', volume: 0.052 })
  }
  if (kind === 'back') {
    tone(560, 0.075, 0, { type: 'sine', volume: 0.06, to: 500 })
    tone(370, 0.12, 0.055, { type: 'sine', volume: 0.047 })
  }
  if (kind === 'success') {
    tone(494, 0.13)
    tone(622, 0.17, 0.075)
    tone(740, 0.28, 0.15)
  }
  if (kind === 'failure') {
    tone(247, 0.11, 0, { type: 'triangle', volume: 0.06 })
    tone(185, 0.19, 0.115, { type: 'triangle', volume: 0.055 })
  }
  if (kind === 'launch') {
    tone(523.25, 0.12, 0, { type: 'sine', volume: 0.06, to: 545 })
    tone(659.25, 0.16, 0.08, { type: 'triangle', volume: 0.055 })
    tone(783.99, 0.24, 0.17, { type: 'sine', volume: 0.055 })
    tone(1046.5, 0.22, 0.2, { type: 'sine', volume: 0.03 })
  }
}

function playResult(kind: 'success' | 'failure'): void {
  if (!gameRunning.value && !soundSettingsOpen.value) sound(kind)
}

defineExpose({ playResult })

function toggleMuted(): void {
  if (muted.value) {
    muted.value = false
    unlockAudio()
    sound('confirm')
  } else {
    sound('move')
    muted.value = true
  }
}

function choose(game: BigPictureGame): void {
  const changed = selected.value?.gameId !== game.gameId
  actionIndex.value = -1
  selectedId.value = game.gameId
  panel.value = null
  nextTick(() => home.value?.focus({ preventScroll: true }))
  if (changed) sound('game')
}

function move(delta: number): void {
  const list = games.value
  const next = list[(selectedIndex.value + delta + list.length) % list.length]
  if (next) choose(next)
}

let lastWheel = -Infinity
function onWheel(event: WheelEvent): void {
  const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY
  if (!delta || event.timeStamp - lastWheel < 140) return
  lastWheel = event.timeStamp
  move(Math.sign(delta))
}

function runPrimary(): void {
  if (!selected.value || !primary.value.enabled) return
  if (selected.value.processState === 'RUNNING') return emit('terminate', selected.value.gameId)
  if (selected.value.installState === 'MISSING' || ['RELINK', 'CHECK_PATH'].includes(selected.value.primaryAction)) return close('edit')
  if (selected.value.primaryAction === 'CONNECT_STORAGE') return props.cloudConnected ? openSaves('cloud') : close('storage')
  if (selected.value.primaryAction === 'RESTORE_AND_LAUNCH') return openSaves('cloud')
  if (selected.value.primaryAction === 'CHOOSE_PROGRESS') return openSaves()
  panel.value = null
  sound('launch')
  emit('launch', selected.value.gameId)
}

function openSaves(tab?: 'local' | 'cloud', feedback: SoundKind = 'confirm'): void {
  if (!selected.value) return
  fromDetail = panel.value === '游戏详情'
  panel.value = null
  initialTab.value = props.cloudConnected ? tab ?? rememberedTabs.get(selected.value.gameId) ?? 'cloud' : 'local'
  sound(feedback)
  page.value = 'saves'
  emit('openLocalSaves', selected.value.gameId)
}

function returnFromRecords(gameId?: string): void {
  page.value = 'home'
  const game = games.value.find(item => item.gameId === gameId)
  if (!game || game.gameId === selected.value?.gameId) sound(game ? 'confirm' : 'back')
  if (game) choose(game)
  else nextTick(() => focusHome(-1))
}

function navigate(index: number): void {
  if (!selected.value || index === currentPage.value || modalOpen.value || props.locked || props.deleting) return
  if (page.value === 'saves') leaveSaves()
  header.value?.querySelector<HTMLElement>(':focus')?.blur()
  if (index === 2) return openSaves(undefined, 'page')
  page.value = index === 1 ? 'records' : 'home'
  sound('page')
  if (page.value === 'home') nextTick(() => focusHome())
}

function shortcut(action: string): boolean {
  if (modalOpen.value) return false
  if (action === 'tab-prev' || action === 'tab-next') {
    const index = currentPage.value + (action === 'tab-prev' ? -1 : 1)
    if (index >= 0 && index < pages.length) navigate(index)
    return true
  }
  if (action === 'start' && !props.locked) {
    showPanel('后台任务')
    return true
  }
  return false
}

function handleLibraryClick(event: MouseEvent, game?: BigPictureGame): void {
  if (panel.value === '全部游戏' && event.detail > 1) return
  if (game) choose(game)
  else showPanel(null)
}

function showPanel(title: typeof panel.value, feedback: SoundKind = title ? 'confirm' : 'back'): void {
  const backToMore = !title && panel.value === '外观与音效' && appearanceFromMore
  if (title === '外观与音效') appearanceFromMore = panel.value === '更多选项'
  if (backToMore) title = '更多选项'
  panel.value = title
  sound(feedback)
  nextTick(() => {
    if (!title && page.value === 'records') recordsRef.value?.focus()
    else if (!title) focusHome()
    else if (backToMore) focusPanelButton(panelBody.value?.querySelector('[data-appearance]'))
    else focusPanelButton(panelBody.value?.querySelector<HTMLElement>('button[aria-current="true"]:enabled')
      ?? panelBody.value?.querySelector<HTMLElement>('button:not(:disabled)'))
  })
}

function focusHome(index = actionIndex.value): void {
  const button = home.value?.querySelector<HTMLButtonElement>(`[data-action="${index}"]:enabled`)
  actionIndex.value = button ? index : -1
  const target = button ?? home.value
  target?.focus({ preventScroll: true })
}

function runQuick(index: number): void {
  const choice = quickActions[index]
  if (!choice) return
  actionIndex.value = index
  if (choice === '存档管理') openSaves()
  else showPanel(choice)
}

const firstAction = computed(() => !cards.value && !primary.value.enabled ? 1 : 0)

function moveHome(action: string): boolean {
  const index = actionIndex.value
  if (action === 'up' || action === 'down') {
    const onButtons = index >= 0
    const onUpperRow = layout.value === 'cinema' ? onButtons : !onButtons
    if (action === 'up' && onUpperRow && !props.locked) {
      actionIndex.value = -1
      focusPanelButton(header.value?.querySelector('button[aria-current]'))
    } else if ((action === 'up' && onUpperRow) || (action === 'down' && !onUpperRow)) {
      edgeFeedback(action, onButtons ? document.activeElement : home.value?.querySelector('.bp-game-card.is-active') ?? null)
      return true
    } else focusHome(onButtons ? -1 : firstAction.value)
  } else if (index < 0) {
    return false
  } else if (action === 'activate') {
    home.value?.querySelector<HTMLButtonElement>(`[data-action="${index}"]`)?.click()
    return true
  } else if (action === 'left' || action === 'right') {
    const next = index + (action === 'left' ? -1 : 1)
    if (next < firstAction.value || next >= (cards.value ? quickActions.length : 3)) return true
    focusHome(next)
  } else if (action === 'back') {
    focusHome(-1)
  } else return false
  sound('move')
  return true
}

function cycleFocus(container: HTMLElement | null, step: number): void {
  if (!container) return
  const buttons = Array.from(container.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'))
  const current = buttons.findIndex(button => button === document.activeElement)
  const index = current < 0 && step < 0 ? buttons.length - 1 : (current + step + buttons.length) % buttons.length
  focusPanelButton(buttons[index])
}

function handleHome(action: string): void {
  if (panel.value) {
    if (action === 'back' || action === 'start') showPanel(null)
    else if (action === 'activate') {
      const button = panelBody.value?.querySelector<HTMLButtonElement>('button:focus')
      if (button) button.click()
      else cycleFocus(panelBody.value, 1)
    } else if (['up', 'left', 'down', 'right'].includes(action)) {
      cycleFocus(panelBody.value, action === 'up' || action === 'left' ? -1 : 1)
      sound('move')
    }
    return
  }
  if (header.value?.contains(document.activeElement)) {
    if (action === 'left' || action === 'right') {
      const buttons = Array.from(header.value.querySelectorAll<HTMLButtonElement>('button:enabled'))
      const index = buttons.findIndex(button => button === document.activeElement)
      const next = buttons[index + (action === 'left' ? -1 : 1)]
      if (!next) return
      focusPanelButton(next)
      sound('move')
    } else if (action === 'up') {
      edgeFeedback(action)
    } else if (action === 'activate' && document.activeElement instanceof HTMLButtonElement) {
      document.activeElement.click()
    } else if (action === 'down' || action === 'back') {
      if (page.value === 'records') recordsRef.value?.focus()
      else focusHome(action === 'down' && layout.value === 'cinema' ? firstAction.value : -1)
      sound(action === 'back' ? 'back' : 'move')
    } else if (page.value === 'records') recordsRef.value?.handleAction(action)
    else if (action === 'select' && selected.value) showPanel('全部游戏')
    else if (action === 'edit') showPanel(selected.value ? '更多选项' : '外观与音效')
    else if (action === 'backup') openSaves()
    return
  }
  if (page.value === 'records') return recordsRef.value?.handleAction(action)
  if (selected.value && moveHome(action)) return
  if (!selected.value && action === 'up') focusPanelButton(header.value?.querySelector('button'))
  else if (!selected.value && action === 'edit') showPanel('外观与音效')
  else if (!selected.value && (action === 'activate' || action === 'back')) close()
  else if (action === 'activate') runPrimary()
  else if (action === 'back') showPanel('返回桌面模式？')
  else if (!selected.value) return
  else if (action === 'backup') openSaves()
  else if (action === 'edit') showPanel('更多选项')
  else if (action === 'select') showPanel('全部游戏')
  else if (action === 'left') move(-1)
  else if (action === 'right') move(1)
}

function retryDetail(): void {
  if (props.detailError && selected.value) {
    requested.delete(selected.value.gameId)
    emit('requestDetail', selected.value.gameId)
  }
}

function leaveSaves(): void {
  page.value = 'home'
  emit('closeSaves')
}

function closeSaves(): void {
  if (props.deleting) return
  leaveSaves()
  if (fromDetail) {
    showPanel('游戏详情', 'back')
    nextTick(() => focusPanelButton(panelBody.value?.querySelector('[data-open-saves]')))
  } else showPanel(null)
}

function close(target?: 'edit' | 'storage'): void {
  sound('back')
  emit('close', selected.value?.gameId, target)
}

function onKeydown(event: KeyboardEvent): void {
  if (props.blocked) return
  if (props.pathPrompt) {
    const action = event.key === 'Tab' ? (event.shiftKey ? 'up' : 'down') : keyActions[event.key.toLowerCase()]
    if (action) {
      event.preventDefault()
      event.stopPropagation()
      if (!event.repeat || event.key.startsWith('Arrow')) emit('pathInput', action)
    }
    return
  }
  if (soundSettingsOpen.value) {
    const key = event.key.toLowerCase()
    const action = key === 'tab' ? (event.shiftKey ? 'up' : 'down') : keyActions[key]
    if (action) {
      event.preventDefault()
      event.stopPropagation()
      if (!event.repeat || key.startsWith('arrow')) soundSettingsRef.value?.handleAction(action)
    }
    return
  }
  if (props.pendingConfirm) {
    if (event.key === 'Tab') { event.preventDefault(); confirmRef.value?.handleAction(event.shiftKey ? 'up' : 'down'); return }
    if (event.repeat && !event.key.startsWith('Arrow')) { event.preventDefault(); return }
    if (['arrowup', 'arrowdown', 'enter', ' ', 'escape'].includes(event.key.toLowerCase())) event.preventDefault()
    const key = event.key.toLowerCase()
    if (key === 'arrowup') confirmRef.value?.handleAction('up')
    else if (key === 'arrowdown') confirmRef.value?.handleAction('down')
    else if (key === 'enter' || key === ' ') confirmRef.value?.handleAction('activate')
    else if (key === 'escape') confirmRef.value?.handleAction('back')
    return
  }
  const shortcutAction = keyActions[event.key.toLowerCase()]
  if (shortcutAction && !event.repeat && shortcut(shortcutAction)) {
    event.preventDefault()
    return
  }
  if (page.value === 'saves' && !panel.value) {
    if (event.key === 'Tab') { event.preventDefault(); savesRef.value?.handleAction(event.shiftKey ? 'up' : 'down'); return }
    if (!savesRef.value && (shortcutAction === 'back' || shortcutAction === 'activate')) {
      event.preventDefault()
      if (!event.repeat) {
        if (shortcutAction === 'back') closeSaves()
        else retryDetail()
      }
      return
    }
    if (['arrowleft', 'arrowright', 'arrowup', 'arrowdown', 'enter', ' ', 'escape', 'backspace', 'x', 'y', 'a', 'd', 'w', 's'].includes(event.key.toLowerCase())) {
      event.preventDefault()
      event.stopPropagation()
    }
    if (!event.repeat || event.key.startsWith('Arrow')) savesRef.value?.handleKey(event.key)
    return
  }
  const key = event.key.toLowerCase()
  const action = keyActions[key]
  if (!action && key !== 'tab') return
  event.preventDefault()
  event.stopPropagation()
  if (key === 'tab') {
    if (page.value === 'records' && !panel.value) return handleHome(event.shiftKey ? 'up' : 'down')
    cycleFocus(panelBody.value ?? home.value, event.shiftKey ? -1 : 1)
    return
  }
  if (!action || (event.repeat && !key.startsWith('arrow'))) return
  const focused = document.activeElement
  if (!panel.value && action === 'activate' && focused instanceof HTMLButtonElement && home.value?.contains(focused)) {
    focused.click()
    return
  }
  handleHome(action)
}

const keyActions: Record<string, string> = {
  arrowleft: 'left', arrowright: 'right', arrowdown: 'down', arrowup: 'up',
  enter: 'activate', ' ': 'activate', escape: 'back', x: 'backup', y: 'edit', contextmenu: 'start',
  q: 'tab-prev', e: 'tab-next', t: 'start',
}

function onGamepadInput(payload: { action?: string; name?: string }): void {
  const action = payload.action ?? ''
  const name = payload.name?.trim() ?? ''
  if (action === 'connected') {
    if (name) gamepadName.value = name
    return
  }
  if (action === 'disconnected' || action === 'no-gamepad') {
    releaseController()
    if (gamepadName.value) showNotice('手柄已断开，可重新连接或使用键鼠')
    gamepadName.value = ''
    return
  }
  if (name) gamepadName.value = name
  if (document.hidden || !document.hasFocus()) return releaseController()
  if (props.exitPrompt) return emit('exitInput', action)
  if (props.blocked) return
  if (props.pathPrompt) return emit('pathInput', action)
  if (controllerLocked.value) {
    if (action === 'start') controllerClaimed.value = true
    return
  }
  if (soundSettingsOpen.value) {
    soundSettingsRef.value?.handleAction(action)
    return
  }
  if (props.pendingConfirm) {
    confirmRef.value?.handleAction(action)
    return
  }
  if (shortcut(action)) return
  if (page.value === 'saves' && !panel.value) {
    if (!savesRef.value && action === 'back') closeSaves()
    else if (!savesRef.value && action === 'activate') retryDetail()
    else savesRef.value?.handleAction(action)
    return
  }
  handleHome(action)
}

async function startGamepadListener(): Promise<void> {
  try {
    let received = false
    const stop = await listen<{ action?: string; name?: string }>('gamepadInput', (event) => {
      received = true
      onGamepadInput(event.payload)
    })
    if (gamepadUnmounted) stop()
    else {
      unlistenGamepad = stop
      const name = await ipc.currentGamepad()
      if (!gamepadUnmounted && !received) gamepadName.value = name
    }
  } catch {
    // Keyboard and mouse remain available.
  }
}

watch(
  () => props.localSavesGame,
  (game) => {
    if (!game && page.value === 'saves' && !props.pendingConfirm) page.value = 'home'
  },
)

onMounted(() => {
  unlockAudio()
  void preloadSamples()
  home.value?.focus({ preventScroll: true })
  window.addEventListener('pointerdown', unlockAudio, true)
  window.addEventListener('keydown', unlockAudio, true)
  clockTimer = setInterval(() => {
    if (gameRunning.value || document.hidden) return
    const date = new Date()
    if (Math.floor(date.getTime() / 60000) !== Math.floor(now.value.getTime() / 60000)) now.value = date
  }, 1000)
  window.addEventListener('keydown', onKeydown, true)
  window.addEventListener('blur', releaseController)
  void startGamepadListener()
})

onBeforeUnmount(() => {
  gamepadUnmounted = true
  unlistenGamepad?.()
  unlistenGamepad = null
  window.removeEventListener('pointerdown', unlockAudio, true)
  window.removeEventListener('keydown', unlockAudio, true)
  window.removeEventListener('keydown', onKeydown, true)
  window.removeEventListener('blur', releaseController)
  if (clockTimer) clearInterval(clockTimer)
  void audioContext?.close()
  audioContext = null
  masterGain = null
})

function formatPlaytime(seconds = 0): string {
  if (!seconds) return '尚无游戏记录'
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor((seconds % 3600) / 60)
  if (hours > 0) return `${hours} 小时 ${minutes} 分钟`
  return minutes > 0 ? `${minutes} 分钟` : `${seconds} 秒`
}

function lastPlayedText(value?: string | null): string {
  if (!value) return '暂无记录'
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return '暂无记录'
  const today = new Date(now.value).setHours(0, 0, 0, 0)
  const days = Math.round((today - new Date(date).setHours(0, 0, 0, 0)) / 86400000)
  const day = days === 0 ? '今天' : days === 1 ? '昨天' : days > 1 && days < 7
    ? date.toLocaleDateString('zh-CN', { weekday: 'short' })
    : date.toLocaleDateString('zh-CN', { month: 'numeric', day: 'numeric' })
  return `${day} ${date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })}`
}

function cloudLabel(game: BigPictureGame): string {
  if (!props.cloudConnected || game.cloudState === 'DISCONNECTED') return '网盘未连接'
  if (game.cloudState === 'AVAILABLE') return '有云备份'
  if (game.cloudState === 'NO_BACKUP') return '暂无云备份'
  return '云存档待检查'
}

const noticeText = ref('')
let noticeTimer: ReturnType<typeof setTimeout> | undefined
function showNotice(text?: string | null): void {
  clearTimeout(noticeTimer)
  noticeText.value = text ?? ''
  noticeTimer = setTimeout(() => { noticeText.value = '' }, 7000)
}
watch(() => props.notice, showNotice)
onBeforeUnmount(() => clearTimeout(noticeTimer))

function taskStatus(task: TaskView): string {
  if (canResumeTask(task)) return `按 ${glyphs.value.menu} 核对结果`
  if (task.state === 'ROLLING_BACK') return '正在回滚'
  if (task.state === 'ACCEPTED') return '等待开始'
  const phase = task.progress?.phase
  if (phase === 'UPLOADING') {
    const completed = task.progress?.completedBytes ?? 0
    const total = task.progress?.totalBytes ?? 0
    return completed > 0 && total > 0 ? `上传中 ${progressPercent(completed, total)}%` : '上传中'
  }
  if (phase === 'DOWNLOADING') return '下载中'
  if (phase === 'RESTORING') return '写入存档中'
  if (phase === 'PACKING') return '打包中'
  if (phase === 'VERIFYING') return '校验中'
  return '处理中'
}
</script>

<template>
  <Teleport to="body">
    <div class="big-picture" :data-layout="layout" :data-skin="theme"
      :class="{ 'is-saves': page === 'saves', 'is-records': page === 'records', 'has-action': actionIndex >= 0 }"
      role="dialog" aria-modal="true" aria-label="GameHub 大屏模式" :inert="pathPrompt">
      <div v-if="scene !== 'hidden'" class="bp-scenes" aria-hidden="true">
        <div v-for="layer in layers" :key="layer.id" class="bp-backdrop">
          <img v-if="layer.url" :src="layer.url" :style="{ objectPosition: layer.position }" alt="" draggable="false" />
        </div>
      </div>
      <div class="bp-vignette"></div>
      <PaperDoodles v-if="theme === 'paper' && cards && page === 'home' && selected" />

        <header ref="header" class="bp-header" :inert="modalOpen || locked">
          <div class="bp-brand">
            <svg viewBox="0 0 32 24" fill="currentColor" aria-hidden="true">
              <path fill-rule="evenodd" d="M9 2.5c-3 0-5 2.2-6.1 6.2L.7 17.4c-.9 4.2 3.4 5.9 6.1 3.1l3.7-3.9h11l3.7 3.9c2.7 2.8 7 1.1 6.1-3.1l-2.2-8.7C28 4.7 26 2.5 23 2.5ZM8 6v3H5v2h3v3h2v-3h3V9h-3V6Zm15.7.1a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2Zm-3.6 4a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2Z" />
            </svg>GameHub
          </div>
          <nav v-if="selected" class="bp-nav" aria-label="大屏模式">
            <kbd>{{ glyphs.prev }}</kbd>
            <button v-for="(title, index) in pages" :key="title" type="button"
              :aria-current="index === currentPage ? 'page' : undefined" @click="navigate(index)">{{ title }}</button>
            <kbd>{{ glyphs.next }}</kbd>
          </nav>
          <button class="bp-task-link" type="button" title="后台任务（手柄菜单键 / 键盘 T）" aria-keyshortcuts="T" @click="shortcut('start')">
            <kbd aria-hidden="true">{{ glyphs.menu }}</kbd>后台任务<strong v-if="taskCount" :aria-label="`${taskCount} 项待处理`">{{ taskCount }}</strong>
          </button>
          <div class="bp-tools">
            <span v-if="gamepadName" class="bp-pad" :title="gamepadName" aria-label="手柄已连接">
              <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 5h10c2 0 3 2 4 6l1 5c.5 3-2 4-4 2l-3-3H9l-3 3c-2 2-4.5 1-4-2l1-5c1-4 2-6 4-6ZM6 10h4M8 8v4m8-1h.1m1.9-2h.1" /></svg>
            </span>
            <button type="button" aria-label="界面音效" :aria-pressed="!muted" :title="muted ? '开启界面音效' : '关闭界面音效'" @click="toggleMuted">
              <UiIcon :name="muted ? 'muted' : 'sound'" />
            </button>
            <time>{{ now.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' }) }}</time>
          </div>
        </header>

      <div v-if="page === 'home'" ref="home" class="bp-home" tabindex="-1" :inert="Boolean(panel || pendingConfirm)">
        <main v-if="selected" class="bp-main">
          <div :key="selected.gameId" class="bp-identity" aria-live="polite">
            <template v-if="logo && !cards">
              <img class="bp-logo" :src="logo" alt="" draggable="false" />
              <h1 class="bp-caption"><span>{{ selected.name }}</span></h1>
            </template>
            <h1 v-else class="bp-title" :title="selected.name">{{ selected.name }}</h1>
          </div>
          <p class="bp-subtitle">
            <span><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10" /><path d="M12 6v6l4 2" /></svg>{{ formatPlaytime(selected.playtimeSeconds) }}</span>
            <span v-if="selected.lastPlayedAt">上次游玩　{{ lastPlayedText(selected.lastPlayedAt) }}</span>
            <span>
              <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 18H5a4.5 4.5 0 0 1-.3-9A7.5 7.5 0 0 1 19 8a5.2 5.2 0 0 1 0 10h-1" /><path v-if="cloudConnected && selected.cloudState === 'AVAILABLE'" d="m8 15 3 3 5-6" /><path v-else d="M6 18h12" /></svg>
              {{ cloudLabel(selected) }}
            </span>
          </p>
        </main>
        <main v-else class="bp-main bp-empty"><h1 class="bp-title">游戏库是空的</h1>
          <button class="bp-action" type="button" @click="close()">返回桌面模式</button>
          <button type="button" @click="showPanel('外观与音效')"><i class="bp-key">{{ glyphs.y }}</i>外观与音效</button>
        </main>

        <div v-if="controllerLocked && gamepadName" class="bp-taskbar" role="status">按 {{ glyphs.menu }} 用手柄操作 GameHub</div>
        <div v-else-if="panel !== '后台任务' && unresolved?.[0]" class="bp-taskbar" role="status"><span>{{ unresolved[0].name }}</span>按 {{ glyphs.menu }} 核对结果</div>
        <div v-else-if="panel !== '后台任务' && focusedTask" class="bp-taskbar" role="status">
          <strong>{{ taskLabel(focusedTask) }}</strong>{{ taskStatus(focusedTask) }}
          <span>{{ games.find(game => game.gameId === focusedTask!.gameId)?.name }}</span>
        </div>
        <div v-else-if="cloudWait" class="bp-taskbar" role="status">{{ cloudWait }}</div>
        <div v-else-if="noticeText" class="bp-taskbar" role="status"><span>{{ noticeText }}</span></div>
        <footer v-if="selected" class="bp-footer">
          <h2 v-if="layout === 'cinema'" class="bp-rail-head">{{ railTitle }}</h2>
          <div class="bp-games" :style="{ '--slots': rail.length }" :aria-label="railTitle" @wheel.prevent="onWheel">
            <button
              v-for="(game, slot) in rail" :key="game.gameId" class="bp-game-card" type="button"
              :class="{ 'is-active': game.gameId === selected.gameId, 'is-after': slot + railStart > selectedIndex }"
              :style="{ '--slot': slot }" :aria-current="game.gameId === selected.gameId ? 'true' : undefined"
              :aria-label="`选择 ${game.name}`" :title="game.name" @click="choose(game)" @dblclick="runPrimary"
            >
              <img v-if="cover(game)" :src="cover(game)" alt="" draggable="false" />
              <span v-else class="bp-cover-fallback">{{ game.name }}</span>
              <span v-if="game.processState === 'RUNNING'" class="bp-live" aria-label="正在游戏"></span>
            </button>
          </div>
          <div v-if="!cards" class="bp-actions">
            <button class="bp-action" data-action="0" type="button" v-bind="stopAttrs" :disabled="!primary.enabled" @click="runPrimary">
              <i v-if="primary.enabled" class="bp-key" aria-hidden="true">{{ glyphs.a }}</i>
              <UiIcon v-if="stopAction" class="stop-icon" :name="stopIcon" />{{ primary.label }}
            </button>
            <button class="bp-appearance" data-action="1" type="button" title="外观与音效" aria-label="外观与音效" @click="showPanel('外观与音效')"><UiIcon name="palette" /></button>
            <button class="bp-all" data-action="2" type="button" @click="showPanel('全部游戏')"><UiIcon name="grid" />全部游戏</button>
          </div>
          <div v-else class="bp-quick">
            <button v-for="(choice, index) in quickActions" :key="choice" type="button" :data-action="index"
              :class="{ 'is-focused': actionIndex === index }" @click="runQuick(index)">
              <span><UiIcon :name="quickIcons[index]!" /></span>{{ choice }}
            </button>
          </div>
          <div class="bp-hints">
            <template v-if="actionIndex >= 0">
              <button type="button" @click="showPanel('更多选项')"><i class="bp-key">{{ glyphs.y }}</i>更多选项</button>
              <button type="button" @click="focusHome(-1)"><i class="bp-key">{{ glyphs.b }}</i>返回游戏</button>
              <button type="button" @click="moveHome('activate')"><i class="bp-key">{{ glyphs.a }}</i>确认</button>
            </template>
            <template v-else>
            <button type="button" @click="openSaves()"><i class="bp-key">{{ glyphs.x }}</i>管理存档</button>
            <button type="button" @click="showPanel('更多选项')"><i class="bp-key">{{ glyphs.y }}</i>更多选项</button>
            <button type="button" @click="showPanel('返回桌面模式？')"><i class="bp-key">{{ glyphs.b }}</i>退出大屏</button>
            <button v-if="cards" type="button" v-bind="stopAttrs" :disabled="!primary.enabled" @click="runPrimary">
              <i v-if="primary.enabled" class="bp-key" aria-hidden="true">{{ glyphs.a }}</i>
              <UiIcon v-if="stopAction" class="stop-icon" :name="stopIcon" />{{ primary.label }}
            </button>
            </template>
          </div>
        </footer>
      </div>

      <PlayRecords v-if="page === 'records'" ref="recordsRef" :games="games" :glyphs="glyphs" :cover="cover"
        :blocked="Boolean(panel || pendingConfirm || locked)" @sound="sound" @back="returnFromRecords()" @game="returnFromRecords"
        @header="focusPanelButton(header?.querySelector('button[aria-current]'))" />

      <div v-if="panel" class="bp-overlay" :inert="soundSettingsOpen"
        @click.self="handleLibraryClick($event)">
        <section ref="panelBody" class="bp-panel" @pointermove="pointPanel" role="dialog" aria-modal="true" :aria-label="panel">
          <header class="bp-panel-head">
            <h2>{{ panel }}</h2>
            <span v-if="panel === '全部游戏'">{{ games.length }} 款</span>
          </header>
          <div class="bp-panel-scroll">
          <template v-if="panel === '返回桌面模式？'">
            <button type="button" @click="showPanel(null)">留在大屏</button>
            <button type="button" @click="close()">返回桌面模式</button>
          </template>
          <template v-else-if="panel === '外观与音效'">
            <h3>主页布局</h3>
            <button v-for="choice in layouts" :key="choice.id" type="button" :data-layout-option="choice.id"
              :aria-current="layout === choice.id" @click="layout = choice.id">
              <UiIcon :name="choice.id === 'cards' ? 'grid' : 'screen'" />{{ choice.label }}<span>{{ layout === choice.id ? '✓' : '' }}</span>
            </button>
            <h3>大屏配色</h3>
            <button v-for="choice in themes" :key="choice.id" type="button" :aria-pressed="theme === choice.id"
              :data-theme-option="choice.id" @click="theme = choice.id">
              <i class="bp-swatch"></i>{{ choice.label }}<span>{{ theme === choice.id ? '✓' : '' }}</span>
            </button>
            <h3>声音</h3>
            <button type="button" data-sound-settings @click="soundSettingsOpen = true">
              <UiIcon name="sound" />界面音效<span aria-hidden="true">›</span>
            </button>
          </template>
          <template v-else-if="panel === '后台任务'">
            <p v-if="!tasks?.length && !unresolved?.length">暂无任务</p>
            <template v-for="item in unresolved" :key="item.gameId">
              <button type="button" :disabled="checkingReceipt" @click="emit('reconcile', item.gameId)">{{ item.name }} · 核对结果</button>
              <p v-if="item.error" role="alert">{{ item.error }}</p>
            </template>
            <article v-for="task in orderedTasks" :key="task.taskId" class="bp-task">
              <strong>{{ games.find(game => game.gameId === task.gameId)?.name ?? '已移出的游戏' }}</strong>
              <TaskStrip :tasks="[task]" :action-busy-task-id="actionBusyTaskId" :action-errors="actionErrors"
                :retry-launch-busy-id="retryLaunchBusyId" :launch-retried-ids="launchRetriedIds"
                @resume="emit('resume', $event)" @cancel="emit('cancelTask', $event)"
                @refresh="emit('refreshTask', $event)"
                @retry-launch="(taskId, gameId) => emit('retryLaunch', taskId, gameId)" @dismiss="emit('dismiss', $event)" />
            </article>
          </template>
          <template v-else-if="panel === '全部游戏'">
            <button v-for="game in games" :key="game.gameId" type="button"
              :data-record="game.gameId"
              class="bp-library-item" :aria-current="game.gameId === selected?.gameId ? 'true' : undefined" @click="handleLibraryClick($event, game)">
              <span class="bp-thumb">
                <img v-if="cover(game) || game.iconUrl" :src="cover(game) || game.iconUrl || undefined" :class="{ 'icon-only': !cover(game) }" loading="lazy" alt="" />
                <span v-else>{{ game.name.slice(0, 1) }}</span>
              </span>
              <span class="bp-library-copy">
                <span class="bp-library-line"><strong>{{ game.name }}</strong>
                  <svg v-if="game.gameId === selected?.gameId" viewBox="0 0 24 24" aria-label="当前游戏"><path d="m5 12 5 5L20 7" /></svg>
                </span>
                <small v-if="game.lastPlayedAt">上次游玩　{{ lastPlayedText(game.lastPlayedAt) }}</small>
              </span>
            </button>
          </template>
          <template v-else-if="selected">
            <div class="bp-game-summary">
              <img v-if="cover(selected)" :src="cover(selected)" alt="" />
              <strong>{{ selected.name }}</strong>
            </div>
            <template v-if="panel === '游戏详情'">
              <dl class="bp-stats">
                <dt>累计游玩</dt><dd>{{ formatPlaytime(selected.playtimeSeconds) }}</dd>
                <template v-if="selected.lastPlayedAt"><dt>上次游玩</dt><dd>{{ lastPlayedText(selected.lastPlayedAt) }}</dd></template>
                <dt>云存档</dt><dd>{{ cloudLabel(selected) }}</dd>
                <template v-if="selected.cloudLatestBackupAt"><dt>最近云备份</dt><dd>{{ formatDateTime(selected.cloudLatestBackupAt) }}</dd></template>
              </dl>
              <button v-if="stopAction || !['RESTORE_AND_LAUNCH', 'CHOOSE_PROGRESS'].includes(selected.primaryAction)"
                type="button" v-bind="stopAttrs" :disabled="!primary.enabled" @click="runPrimary">
                {{ primary.label }}<UiIcon v-if="stopAction" class="stop-icon" :name="stopIcon" /><UiIcon v-else name="play" />
              </button>
              <button type="button" data-open-saves @click="openSaves()">管理存档<UiIcon name="drive" /></button>
            </template>
            <template v-else>
              <button type="button" data-appearance @click="showPanel('外观与音效')">外观与音效<UiIcon name="palette" /></button>
              <button type="button" @click="showPanel('游戏详情')">游戏详情<UiIcon name="info" /></button>
              <AutoBackupToggle v-if="selected.saveState !== 'NOT_CONFIGURED'" :game-id="selected.gameId" :connected="cloudConnected" controller />
              <button type="button" @click="toggleMuted">{{ muted ? '开启界面音效' : '关闭界面音效' }}<UiIcon :name="muted ? 'muted' : 'sound'" /></button>
              <button v-if="!cloudConnected" type="button" @click="close('storage')">返回桌面连接网盘</button>
              <button v-if="selected.allowedActions.includes('EDIT')" type="button" @click="close('edit')">返回桌面编辑此游戏</button>
            </template>
          </template>
          </div>
          <button v-if="panel !== '返回桌面模式？'" class="bp-return" type="button" @click="showPanel(null)"><i class="bp-key">{{ glyphs.b }}</i>返回</button>
        </section>
      </div>

      <BigPictureSaves
        v-if="page === 'saves' && localSavesView && localSavesGame"
        ref="savesRef"
        :game="localSavesGame"
        :view="localSavesView"
        :initial-tab="initialTab"
        :logo="logo"
        :inert="Boolean(pendingConfirm || panel)"
        :cloud-wait="cloudWait"
        :version-keys="versionKeys"
        @tab="rememberedTabs.set(localSavesGame!.gameId, $event)"
        :cloud-connected="Boolean(cloudConnected)"
        :action-error="localActionError ?? null"
        :operation="operation"
        :locked="locked"
        :task="activeTasks.find(task => task.gameId === localSavesGame?.gameId)"
        :glyphs="glyphs"
        @close="closeSaves"
        @feedback="sound"
        @backup-local="emit('backupLocal')"
        @clear-local="emit('clearLocal')"
        @undo-clear="(recoveryId) => emit('undoClear', recoveryId)"
        @restore-local="(snapshotId) => emit('restoreLocal', snapshotId)"
        @restore-local-launch="(snapshotId) => emit('restoreLocalLaunch', snapshotId)"
        @retry-local="emit('retryLocal')"
        @upload-cloud="emit('uploadCloud')"
        @load-cloud="emit('loadCloud')"
        @refresh-cloud="emit('refreshCloud')"
        @restore-cloud="(snapshotId) => emit('restoreCloud', snapshotId)"
        @restore-cloud-launch="(snapshotId) => emit('restoreCloudLaunch', snapshotId)"
        @delete-cloud="(id) => emit('deleteCloud', id)"
      />
      <div v-else-if="page === 'saves'" class="bp-saves-loading" :inert="Boolean(panel || pendingConfirm)">
        <span role="status">{{ detailError || '正在读取游戏详情…' }}</span>
        <button v-if="detailError" type="button" @click="retryDetail"><i class="bp-key">{{ glyphs.a }}</i>重试</button>
        <button type="button" @click="closeSaves()"><i class="bp-key">{{ glyphs.b }}</i>返回</button>
      </div>

      <BigPictureConfirm
        v-if="pendingConfirm"
        ref="confirmRef"
        :plan="pendingConfirm.plan"
        :game-name="pendingConfirm.request.gameName"
        :busy="Boolean(confirmBusy)"
        :waiting="confirmWaiting"
        :error="confirmError ?? null"
        :can-replan="Boolean(confirmCanReplan)"
        :glyphs="glyphs"
        @feedback="sound"
        @confirm="(confirmations) => emit('confirm', confirmations)"
        @cancel="emit('cancelConfirm')"
        @replan="emit('replan')"
      />
      <UiSoundSettingsDialog v-if="soundSettingsOpen" ref="soundSettingsRef" :glyphs="glyphs" @close="closeSoundSettings" />
    </div>
  </Teleport>
</template>

<style scoped>
/* One unit is one design pixel at 1920 × 1080. Vertical anchors follow the screen. */
.big-picture {
  --u: min(.052083333vw, .092592593vh);
  --edge: 5.21vw;
  --tv: max(.78px, calc(1.5 * var(--u)));
  --mint: #9bf6dd;
  --scene: radial-gradient(ellipse at 74% 31%, #427770, transparent 40%), linear-gradient(135deg, #081b1e, #112c32 52%, #070d14);
  position: fixed;
  z-index: 250;
  inset: 0;
  overflow: clip;
  background: var(--scene);
  color: #f7fafb;
  user-select: none;
  isolation: isolate;
}
.bp-backdrop, .bp-vignette, .bp-home, .bp-overlay, .bp-saves-loading { position: absolute; inset: 0; }
.bp-scenes { position: absolute; inset: 0; isolation: isolate; }
.bp-backdrop { background: var(--scene); }
.bp-backdrop:first-child { z-index: 1; animation: bp-scene-in 420ms var(--motion-out); will-change: opacity, transform; }
.bp-backdrop img, .bp-game-card img { display: block; width: 100%; height: 100%; object-fit: cover; }
.bp-vignette {
  background:
    linear-gradient(0deg, #070a10 0%, #060c10fa 10%, #050e12c4 19%, #05111542 35%, transparent 54%),
    linear-gradient(90deg, #041014ed 0%, #041517c2 23%, #05141668 45%, transparent 68%),
    linear-gradient(180deg, #030a10b3, #0410141c 20%, transparent 45%);
  pointer-events: none;
}
.big-picture.is-saves .bp-vignette {
  background: linear-gradient(90deg,#041019c9, #07101970 33%,#050d16d6 64%), linear-gradient(0deg,#060c13f7,transparent 65%,#03090db0);
}
.bp-home, .bp-overlay { font-size: max(14px,calc(24 * var(--u))); text-shadow: 0 2px 9px #0009; outline: none; }
.bp-header button, .bp-home button, .bp-panel button {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: calc(12 * var(--u));
  padding: 0;
  border: 0;
  background: transparent;
  color: inherit;
  text-shadow: inherit;
  cursor: pointer;
  transition: transform 180ms ease, color 150ms ease, background-color 150ms ease;
}
.bp-home button:focus-visible, .bp-panel button:focus-visible { outline: max(2px, calc(3 * var(--u))) solid var(--mint); outline-offset: calc(6 * var(--u)); }
.bp-home button:hover { color: var(--mint); }
.bp-home button:disabled, .bp-panel button:disabled { opacity: .64; cursor: default; }
.bp-header svg, .bp-home svg, .bp-panel svg { width: 1.12em; height: 1.12em; fill: none; stroke: currentColor; stroke-width: 1.7; stroke-linecap: round; stroke-linejoin: round; }
.bp-header, .bp-brand, .bp-nav, .bp-tools, .bp-pad, .bp-actions, .bp-subtitle, .bp-subtitle span, .bp-rail-head, .bp-hints, .bp-caption, .bp-taskbar { display: flex; align-items: center; }
.bp-header, .bp-main, .bp-footer { position: absolute; left: var(--edge); right: var(--edge); }
.bp-header { top: 6.85%; z-index: 6; transform: translateY(-50%); font-size: max(13px,calc(26 * var(--u))); text-shadow: 0 2px 9px #0009; }
.bp-header button:hover, .bp-header button:focus-visible { color: var(--mint); }
.bp-header kbd { font: 600 .65em system-ui; color: #dce9ec; border: 1px solid #ffffff61; padding: .1em .45em; border-radius: .38em; }
.bp-header .bp-task-link { margin-left: auto; gap: .55em; }
.bp-task-link strong { min-width: 1.6em; padding: 0 .4em; border-radius: 1em; background: var(--mint); color: #092021; font-size: .78em; line-height: 1.6; font-variant-numeric: tabular-nums; }
.bp-brand { gap: calc(13 * var(--u)); font-size: calc(33 * var(--u)); font-weight: 750; letter-spacing: -.045em; }
.bp-brand svg { width: calc(48 * var(--u)); height: calc(36 * var(--u)); color: var(--mint); fill: currentColor; stroke: none; }
.bp-nav { gap: calc(46 * var(--u)); margin-left: calc(38 * var(--u)); color: #e0e6e7d6; }
.bp-nav::before { content: ''; height: 1em; width: 1px; background: #ffffff47; }
.bp-nav button[aria-current] { position: relative; color: white; font-weight: 650; }
.bp-nav button[aria-current]::after { content: ''; position: absolute; bottom: -.55em; left: 20%; width: 60%; height: max(2px, .14em); border-radius: 1em; background: var(--mint); box-shadow: 0 0 .55em #98ffdd69; }
.bp-tools { margin-left: auto; gap: calc(32 * var(--u)); font-size: calc(31 * var(--u)); font-variant-numeric: tabular-nums; }
.bp-tools button { width: 1.5em; height: 1.5em; border-radius: 50%; }
.bp-tools button:hover { background: #ffffff21; }
.bp-pad { gap: .35em; }
.bp-pad::after, .bp-live { content: ''; width: .32em; height: .32em; border-radius: 50%; background: var(--mint); box-shadow: 0 0 .5em #93ffda8c; }

.bp-main { bottom: 54%; }
.bp-main.bp-empty { bottom: 41.3%; }
.bp-identity { display: flex; flex-direction: column; align-items: flex-start; justify-content: flex-end; height: calc(218 * var(--u)); animation: bp-identity-in 360ms var(--motion-out) both; will-change: opacity, transform; }
@keyframes bp-scene-in { from { opacity: 0; transform: scale(1.035); } to { opacity: 1; transform: scale(1); } }
@keyframes bp-identity-in { from { opacity: 0; transform: translate3d(0, calc(14 * var(--u)), 0); filter: blur(4px); } to { opacity: 1; transform: translate3d(0, 0, 0); filter: blur(0); } }
@keyframes bp-reveal { from { opacity: 0; transform: translateY(calc(10 * var(--u))); } to { opacity: 1; transform: none; } }
.bp-logo { display: block; width: calc(688 * var(--u)); height: calc(164 * var(--u)); object-fit: contain; object-position: left bottom; filter: drop-shadow(0 5px 12px #0006); }
.bp-caption { width: calc(688 * var(--u)); gap: .75em; margin-top: calc(17 * var(--u)); font-family: SimSun, 'Songti SC', serif; font-size: calc(31 * var(--u)); font-weight: 500; line-height: 1.2; letter-spacing: .48em; }
.bp-caption span { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; margin-right: -.48em; }
.bp-caption::before, .bp-caption::after { content: ''; flex: 1 0 8%; height: max(1px, calc(1.4 * var(--u))); background: linear-gradient(90deg, transparent, #f1fffcc7); }
.bp-caption::after { transform: rotate(180deg); }
.bp-title { display: -webkit-box; max-width: 64%; -webkit-box-orient: vertical; -webkit-line-clamp: 2; overflow: hidden; overflow-wrap: anywhere; font-size: calc(92 * var(--u)); line-height: 1.18; letter-spacing: -.025em; font-weight: 750; text-wrap: balance; }
.bp-subtitle { gap: calc(51 * var(--u)); margin-top: calc(46 * var(--u)); color: #edf4f5; line-height: calc(36 * var(--u)); font-variant-numeric: tabular-nums; }
.bp-subtitle span { gap: .48em; }
.bp-subtitle svg { width: 1em; height: 1em; }
.bp-subtitle span:last-child svg { color: #bceede; width: 1.23em; height: 1.23em; }
.bp-actions { gap: calc(21 * var(--u)); margin-top: calc(54 * var(--u)); }
.bp-home .bp-action, .bp-home .bp-appearance { height: calc(82 * var(--u)); border-radius: calc(42 * var(--u)); box-shadow: 0 6px 24px #0003; text-shadow: none; }
.bp-home .bp-action { min-width: calc(279 * var(--u)); gap: calc(17 * var(--u)); color: #101319; background: var(--mint); font-size: calc(29 * var(--u)); font-weight: 650; }
.bp-home .bp-appearance { width: calc(82 * var(--u)); font-size: calc(31 * var(--u)); background: #ffffff1c; border: 1px solid #ffffff26; backdrop-filter: blur(14px); }
.bp-home .bp-action:enabled:hover { background: #cafff0; color: #081512; transform: scale(1.04); }
.bp-home .bp-appearance:hover { background: #ffffff30; transform: scale(1.06); }
.bp-key { display: inline-grid; width: calc(33 * var(--u)); height: calc(33 * var(--u)); place-items: center; border-radius: 50%; color: #11151a; background: #f2f6fa; font-size: calc(18 * var(--u)); line-height: 1; font-weight: 700; font-style: normal; text-shadow: none; }
.bp-action .bp-key { background: #101216; color: white; }

.bp-footer { bottom: 4.9%; }
.big-picture[data-layout="cinema"] .bp-footer { display: flex; flex-direction: column; }
.big-picture[data-layout="cinema"] .bp-actions { order: -1; margin: 0 0 calc(54 * var(--u)); }
.bp-rail-head { margin-bottom: calc(42 * var(--u)); font-size: calc(27 * var(--u)); line-height: 1.4; font-weight: 650; }
.bp-actions .bp-all { margin-left: auto; font-size: max(14px, calc(22 * var(--u))); font-weight: 600; color: #f5fbfa; padding: .55em 1em; border: 1px solid #ffffff73; border-radius: 2em; }
.bp-actions .bp-all svg { color: var(--mint); }
.bp-actions .bp-all:is(:hover,:focus) { color: #101319; background: var(--mint); text-shadow: none; }
.bp-actions .bp-all:is(:hover,:focus) svg { color: inherit; }
.bp-header button:focus, .bp-home [data-action]:focus { outline: var(--ring) solid currentColor; outline-offset: .28em; }
.bp-home .bp-action:focus { outline-color: white; }
.bp-games { position: relative; height: min(15.1vh, 7.8vw); }
/* Five slots: four regular cards, one 1.21x card and four gaps of 1/14 card. */
.bp-games .bp-game-card {
  --shift: 0%;
  --scale: 1;
  position: absolute;
  left: 0;
  top: 0;
  width: 18.196%;
  height: 100%;
  overflow: hidden;
  border-radius: calc(15 * var(--u));
  background: linear-gradient(135deg, #244345, #101c25);
  box-shadow: 0 6px 20px #0005;
  transform-origin: left center;
  transform: translateX(calc(var(--slot) * 107.143% + var(--shift))) scale(var(--scale));
  transition: transform 360ms cubic-bezier(.2,.82,.2,1), box-shadow 260ms ease;
}
.bp-game-card.is-after { --shift: 21%; }
.bp-game-card::after { content: ''; position: absolute; inset: 0; border-radius: inherit; box-shadow: inset 0 0 0 1px #ffffff1f; background: #050a101a; transition: opacity 200ms ease; }
.bp-game-card:hover::after, .bp-game-card.is-active::after { opacity: 0; }
.bp-games .bp-game-card.is-active {
  --scale: 1.21;
  z-index: 1;
  box-shadow: 0 0 0 max(1px, calc(2 * var(--u))) var(--mint), 0 0 calc(22 * var(--u)) #82ffd94d, 0 8px 20px #0005;
}
.bp-games .bp-game-card:not(.is-active):hover { box-shadow: 0 0 0 max(1px, calc(2 * var(--u))) #ffffffbd; }
.bp-cover-fallback { display: -webkit-box; padding: 0 .6em; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; overflow-wrap: anywhere; font-size: calc(27 * var(--u)); font-weight: 650; }
.bp-live { position: absolute; top: 9%; right: 5%; width: .6em; height: .6em; }
.bp-hints { justify-content: flex-end; gap: calc(37 * var(--u)); font-size: max(13px, calc(22 * var(--u))); }
.bp-taskbar { position: absolute; top: 13%; right: var(--edge); gap: .8em; padding: .6em 1em; max-width: 52%; background: #071316ab; backdrop-filter: blur(12px); border-radius: 2em; font-size: .9em; white-space: nowrap; }
.bp-taskbar strong { color: var(--mint); }
.bp-taskbar span { overflow: hidden; text-overflow: ellipsis; }

/* Keep transformed rail cards below every panel, even when a card has a positive z-index. */
.bp-home { isolation: isolate; }
.bp-overlay, .bp-saves-loading { z-index: 2; display: flex; align-items: center; justify-content: flex-end; padding-right: 3vw; background: #03070c73; }
.bp-saves-loading { justify-content: center; gap: 1em; background: #071017df; font-size: calc(24 * var(--u)); }
.bp-saves-loading span { max-width: 60vw; overflow-wrap: anywhere; }
.bp-saves-loading button { display: flex; align-items: center; gap: .4em; border: 0; background: transparent; color: var(--mint); cursor: pointer; }
.bp-panel { display: flex; flex-direction: column; width: min(84vw, calc(640 * var(--u))); max-height: 84vh; overflow: hidden; scrollbar-width: thin; scrollbar-color: #ffffff42 transparent; padding: 1.25em; background: #0b141ff2; border: 1px solid #ffffff21; border-radius: 1em; backdrop-filter: blur(24px); box-shadow: 0 16px 64px #0007; animation: bp-reveal 190ms ease-out; }
.bp-panel-head { display: flex; align-items: center; justify-content: space-between; padding: .15em .3em 1em; border-bottom: 1px solid #ffffff1a; }
.bp-panel h2 { font-size: 1.33em; }
.bp-panel-head span { font-size: .85em; color: #adc0cb; }
.bp-panel-head strong, .bp-library-line svg { color: var(--mint); }
.bp-panel-scroll { overflow: auto; scrollbar-width: thin; overscroll-behavior: contain; padding: .5em 0; }
.bp-overlay { z-index: 7; }
.bp-panel[aria-label="后台任务"] { width: min(86vw, calc(920 * var(--u))); }
.bp-task { padding: .7em .3em; }
.bp-task > strong { color: var(--mint); }
.bp-task :deep(.task-strip) { margin-top: .55em; }
.bp-task :deep(.task-strip-row) { flex-wrap: wrap; padding: .75em; font-size: .86em; }
.bp-task :deep(.task-strip-row *) { font-size: inherit; }
.bp-task :deep(button:focus) { outline: 2px solid var(--mint); }
.bp-panel .bp-library-item { gap: .9em; padding: .7em; }
.bp-thumb { width: 4.6em; height: 2.85em; flex-shrink: 0; display: grid; place-items: center; border-radius: .38em; overflow: hidden; background: #21303e; }
.bp-thumb img { width: 100%; height: 100%; min-height: 0; object-fit: cover; }
.bp-thumb .icon-only { object-fit: contain; }
.bp-library-copy { flex: 1; min-width: 0; display: grid; grid-template-columns: minmax(0,1fr); gap: .35em; }
.bp-library-line { display: flex; justify-content: space-between; align-items: center; gap: 1em; }
.bp-library-line strong { min-width: 0; font-weight: 590; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
.bp-library-line svg { flex-shrink: 0; }
.bp-library-copy > small { font-size: .75em; color: #c2cedc; }
.bp-game-summary { display: flex; align-items: center; gap: .9em; padding: .5em; overflow-wrap: anywhere; font-size: 1.08em; }
.bp-game-summary img { width: 5.6em; aspect-ratio: 1.95; object-fit: cover; border-radius: .4em; }
.bp-stats { display: grid; grid-template-columns: auto 1fr; gap: .85em; padding: 1em .7em 1.4em; margin: 0 0 .65em; border-bottom: 1px solid #ffffff1a; font-size: .93em; }
.bp-stats dt { color: #aec0ce; }
.bp-stats dd { margin: 0; text-align: right; font-variant-numeric: tabular-nums; }
.bp-panel button:focus .ui-icon { color: var(--mint); }
.bp-panel p { margin: .8em 0; color: #d3dfe1; overflow-wrap: anywhere; }
.bp-panel button { width: 100%; padding: .95em .8em; justify-content: space-between; border-radius: .55em; text-align: left; overflow-wrap: anywhere; }
.bp-panel button:focus { color: white; background: #79f1cf20; box-shadow: inset 0 0 0 max(1px, calc(2 * var(--u))) var(--mint); text-shadow: none; outline: none; }
.bp-panel small { flex-shrink: 0; opacity: .78; }
.bp-panel .bp-return { justify-content: center; flex: none; margin-top: .4em; padding: .65em; color: #dae7ef; }
@media (max-aspect-ratio: 3/2) {
  .big-picture { --u: min(.06vw, .092592593vh); }
  .bp-footer { bottom: 6%; }
  .bp-title { max-width: 84%; }
  .bp-games { height: min(9vw, 14vh); }
}
@media (min-aspect-ratio: 2/1) {
  .big-picture { --edge: max(5.21vw, (100vw - 184vh) / 2); }
}
@media (prefers-reduced-motion: reduce) {
  .big-picture *, .big-picture *::after { transition: none !important; animation: none !important; }
}
</style>
<style src="./bigPictureAppearance.css"></style>
