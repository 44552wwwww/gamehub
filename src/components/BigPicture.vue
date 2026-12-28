<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import * as ipc from '../ipc/client'
import type {
  CloudSnapshotInfo,
  GameMediaView,
  PlanActionResult,
  RecoveryItem,
  SnapshotInfo,
  TaskView,
} from '../ipc/contracts'
import moveSoundUrl from '../assets/sounds/ui-move.ogg?url'
import confirmSoundUrl from '../assets/sounds/ui-confirm.ogg?url'
import backSoundUrl from '../assets/sounds/ui-back.ogg?url'
import launchSoundUrl from '../assets/sounds/ui-launch.ogg?url'
import BigPictureSaves from './BigPictureSaves.vue'
import BigPictureConfirm from './BigPictureConfirm.vue'

interface BigPictureGame {
  gameId: string
  name: string
  iconUrl: string | null
  posterUrl?: string | null
  installState: string
  processState: string
  saveState: string
  cloudState: string
  playtimeSeconds?: number
  lastPlayedAt?: string | null
}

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
  blocked?: boolean
  tasks?: TaskView[]
  localSavesGame?: { gameId: string; name: string } | null
  localSavesView?: SavesView | null
  localActionError?: string | null
  pendingConfirm?: { plan: PlanActionResult; request: { gameName: string; gameId: string; action: string } } | null
  confirmBusy?: boolean
  confirmError?: string | null
  confirmCanReplan?: boolean
  cloudConnected?: boolean
}>()

const emit = defineEmits<{
  close: []
  launch: [gameId: string]
  openLocalSaves: [gameId: string]
  closeSaves: []
  backupLocal: []
  clearLocal: []
  undoClear: [recoveryId: string]
  restoreLocal: [snapshotId: string]
  restoreLocalLaunch: [snapshotId: string]
  retryLocal: []
  uploadCloud: []
  refreshCloud: []
  restoreCloud: [snapshotId: string]
  restoreCloudLaunch: [snapshotId: string]
  confirm: [confirmations: string[]]
  cancelConfirm: []
  replan: []
}>()

const selectedIndex = ref(Math.max(0, props.games.findIndex((game) => game.gameId === props.initialGameId)))
const selected = computed(() => props.games[selectedIndex.value] ?? null)
const gameRunning = computed(() => props.games.some((game) => game.processState === 'RUNNING'))
const now = ref(new Date())
const gamepadName = ref('')
const muted = ref(false)
const page = ref<'home' | 'saves'>('home')
const deleteError = ref<string | null>(null)
const mediaMap = ref<Record<string, GameMediaView>>({})
const savesRef = ref<InstanceType<typeof BigPictureSaves> | null>(null)
const confirmRef = ref<InstanceType<typeof BigPictureConfirm> | null>(null)
const selectedMedia = computed(() => (selected.value ? mediaMap.value[selected.value.gameId] ?? null : null))
const backdropUrl = computed(
  () => selectedMedia.value?.backdropUrl ?? selected.value?.posterUrl ?? selected.value?.iconUrl ?? null,
)
const activeTasks = computed(() => (props.tasks ?? []).filter((task) => task.state !== 'FINISHED'))
const focusedTask = computed(
  () => activeTasks.value.find((task) => task.gameId === selected.value?.gameId) ?? activeTasks.value[0] ?? null,
)
const glyphs = computed(() =>
  /playstation|dualshock|dualsense|ps4|ps5|wireless controller/i.test(gamepadName.value)
    ? { a: '✕', b: '○', x: '□', y: '△' }
    : { a: 'A', b: 'B', x: 'X', y: 'Y' },
)

let clockTimer: ReturnType<typeof setInterval> | null = null
let audioContext: AudioContext | null = null
let masterGain: GainNode | null = null
let unlistenGamepad: UnlistenFn | null = null
let gamepadUnmounted = false
type SoundKind = 'move' | 'confirm' | 'back' | 'launch'
const sampleUrls: Record<SoundKind, string> = {
  move: moveSoundUrl,
  confirm: confirmSoundUrl,
  back: backSoundUrl,
  launch: launchSoundUrl,
}
const sampleBuffers: Partial<Record<SoundKind, AudioBuffer>> = {}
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
    (Object.keys(sampleUrls) as SoundKind[]).map(async (kind) => {
      try {
        const response = await fetch(sampleUrls[kind])
        const bytes = await response.arrayBuffer()
        sampleBuffers[kind] = await context.decodeAudioData(bytes)
      } catch {
        // Synthesized fallback remains available.
      }
    }),
  )
}

function playSample(kind: SoundKind, volume: number): boolean {
  if (muted.value) return false
  try {
    const context = ensureAudio()
    const buffer = sampleBuffers[kind]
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
  const sampleVolume = kind === 'move' ? 0.38 : kind === 'launch' ? 0.62 : 0.5
  if (playSample(kind, sampleVolume)) return
  if (kind === 'move') tone(620, 0.05, 0, { type: 'triangle', volume: 0.05, to: 560 })
  if (kind === 'confirm') {
    tone(610, 0.075, 0, { type: 'sine', volume: 0.065, to: 660 })
    tone(920, 0.12, 0.055, { type: 'sine', volume: 0.052 })
  }
  if (kind === 'back') {
    tone(560, 0.075, 0, { type: 'sine', volume: 0.06, to: 500 })
    tone(370, 0.12, 0.055, { type: 'sine', volume: 0.047 })
  }
  if (kind === 'launch') {
    tone(523.25, 0.12, 0, { type: 'sine', volume: 0.06, to: 545 })
    tone(659.25, 0.16, 0.08, { type: 'triangle', volume: 0.055 })
    tone(783.99, 0.24, 0.17, { type: 'sine', volume: 0.055 })
    tone(1046.5, 0.22, 0.2, { type: 'sine', volume: 0.03 })
  }
}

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

function move(delta: number): void {
  if (!props.games.length) return
  selectedIndex.value = (selectedIndex.value + delta + props.games.length) % props.games.length
  sound('move')
}

function launchSelected(): void {
  if (!selected.value) return
  sound('launch')
  emit('launch', selected.value.gameId)
}

function openSaves(): void {
  if (!selected.value) return
  sound('confirm')
  deleteError.value = null
  page.value = 'saves'
  emit('openLocalSaves', selected.value.gameId)
}

async function deleteCloudSnapshot(snapshotId: string): Promise<void> {
  if (!selected.value || !props.localSavesGame) return
  deleteError.value = null
  try {
    await ipc.deleteCloudSnapshot({
      gameId: props.localSavesGame.gameId,
      snapshotId,
    })
    emit('refreshCloud')
  } catch (error) {
    deleteError.value = ipc.errorText(error)
  }
}

function closeSaves(): void {
  sound('back')
  page.value = 'home'
  emit('closeSaves')
}

function close(): void {
  sound('back')
  emit('close')
}

function onKeydown(event: KeyboardEvent): void {
  if (props.blocked) return
  if (props.pendingConfirm) {
    if (['arrowup', 'arrowdown', 'enter', ' ', 'escape'].includes(event.key.toLowerCase())) event.preventDefault()
    const key = event.key.toLowerCase()
    if (key === 'arrowup') confirmRef.value?.handleAction('up')
    else if (key === 'arrowdown') confirmRef.value?.handleAction('down')
    else if (key === 'enter' || key === ' ') confirmRef.value?.handleAction('activate')
    else if (key === 'escape') confirmRef.value?.handleAction('back')
    return
  }
  if (page.value === 'saves') {
    if (['arrowleft', 'arrowright', 'arrowup', 'arrowdown', 'enter', ' ', 'escape', 'backspace', 'x', 'a', 'd', 'w', 's'].includes(event.key.toLowerCase())) {
      event.preventDefault()
      event.stopPropagation()
    }
    if (!event.repeat) savesRef.value?.handleKey(event.key)
    return
  }
  const key = event.key.toLowerCase()
  if (['arrowleft', 'arrowup', 'arrowright', 'arrowdown', 'enter', 'escape', ' ', 'x'].includes(key)) {
    event.stopPropagation()
  }
  if (event.repeat) return
  if (key === 'arrowleft' || key === 'arrowup') move(-1)
  else if (key === 'arrowright' || key === 'arrowdown') move(1)
  else if (key === 'enter' || key === ' ') launchSelected()
  else if (key === 'escape') close()
  else if (key === 'x') openSaves()
}

function onGamepadInput(payload: { action?: string; name?: string }): void {
  const action = payload.action ?? ''
  const name = payload.name?.trim() ?? ''
  if (action === 'connected') {
    if (name) gamepadName.value = name
    return
  }
  if (action === 'disconnected' || action === 'no-gamepad') {
    gamepadName.value = ''
    return
  }
  if (name) gamepadName.value = name
  if (props.blocked) return
  // While a game owns the controller, the launcher must not react to its ordinary
  // buttons (only connection state above remains live).
  if (gameRunning.value) return
  if (props.pendingConfirm) {
    confirmRef.value?.handleAction(action)
    return
  }
  if (page.value === 'saves') {
    savesRef.value?.handleAction(action)
    return
  }
  if (action === 'activate') launchSelected()
  else if (action === 'back' || action === 'start') close()
  else if (action === 'backup') openSaves()
  else if (action === 'left' || action === 'up') move(-1)
  else if (action === 'right' || action === 'down') move(1)
}

async function startGamepadListener(): Promise<void> {
  try {
    const stop = await listen<{ action?: string; name?: string }>('gamepadInput', (event) => {
      onGamepadInput(event.payload)
    })
    if (gamepadUnmounted) stop()
    else unlistenGamepad = stop
  } catch {
    // Keyboard and mouse remain available.
  }
}

async function loadMedia(): Promise<void> {
  const wanted = props.games.filter((game) => !mediaMap.value[game.gameId]).slice(0, 12)
  if (!wanted.length) return
  const results = await Promise.all(
    wanted.map(async (game) => {
      try {
        return [game.gameId, await ipc.getGameMedia({ gameId: game.gameId })] as const
      } catch {
        return null
      }
    }),
  )
  const next = { ...mediaMap.value }
  for (const entry of results) if (entry) next[entry[0]] = entry[1]
  mediaMap.value = next
  for (const media of Object.values(next).slice(0, 8)) {
    for (const url of [media.backdropUrl, media.coverUrl, media.logoUrl, media.posterUrl]) {
      if (!url) continue
      const image = new Image()
      image.src = url
    }
  }
}

watch(
  () => props.games.map((game) => game.gameId).join('|'),
  () => {
    if (!props.games.length) selectedIndex.value = 0
    else if (selectedIndex.value >= props.games.length) selectedIndex.value = props.games.length - 1
    void loadMedia()
  },
)

watch(
  () => props.localSavesGame,
  (game) => {
    if (!game && page.value === 'saves' && !props.pendingConfirm) page.value = 'home'
  },
)

watch(
  () => props.pendingConfirm,
  (confirm) => {
    if (confirm) page.value = 'saves'
  },
)

onMounted(() => {
  unlockAudio()
  void preloadSamples()
  void loadMedia()
  window.addEventListener('pointerdown', unlockAudio, true)
  window.addEventListener('keydown', unlockAudio, true)
  clockTimer = setInterval(() => {
    now.value = new Date()
  }, 1000)
  window.addEventListener('keydown', onKeydown, true)
  void startGamepadListener()
})

onBeforeUnmount(() => {
  gamepadUnmounted = true
  unlistenGamepad?.()
  unlistenGamepad = null
  window.removeEventListener('pointerdown', unlockAudio, true)
  window.removeEventListener('keydown', unlockAudio, true)
  window.removeEventListener('keydown', onKeydown, true)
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
  if (!value) return '尚未开始'
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return '尚未开始'
  return date.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })
}

function statusLabel(game: BigPictureGame): string {
  if (game.processState === 'RUNNING') return '正在游戏'
  if (game.installState !== 'INSTALLED') return '程序缺失'
  if (game.cloudState === 'AVAILABLE') return '已云备份'
  return game.saveState === 'LOCAL' ? '本地进度' : '等待设置'
}

function taskTitle(task: TaskView): string {
  if (task.state === 'WAITING_USER') return '需要确认'
  if (task.action === 'CLOUD_BACKUP') return task.progress?.phase === 'VERIFYING' ? '正在校验上传' : '正在备份到云端'
  if (task.action === 'RESTORE') return '正在恢复存档'
  if (task.action === 'RESTORE_AND_LAUNCH') return '正在恢复并启动'
  if (task.action === 'BACKUP') return '正在创建本地快照'
  if (task.action === 'CLEAR_LOCAL') return '正在清空本地存档'
  if (task.action === 'UNDO_CLEAR') return '正在撤销清空'
  if (task.action === 'DELETE_GAME') return '正在删除游戏'
  return '正在处理'
}

function taskStatus(task: TaskView): string {
  if (task.state === 'WAITING_USER') return '等待确认'
  const phase = task.progress?.phase
  if (phase === 'UPLOADING') {
    const completed = task.progress?.completedBytes ?? 0
    const total = task.progress?.totalBytes ?? 0
    return completed > 0 && total > 0 ? `上传中 ${Math.min(100, Math.round((completed / total) * 100))}%` : '上传中'
  }
  if (phase === 'PACKING') return '准备中'
  if (phase === 'VERIFYING') return '校验中'
  return '处理中'
}
</script>

<template>
  <Teleport to="body">
    <div class="big-picture" :class="{ 'is-saves': page === 'saves' }" role="dialog" aria-modal="true" aria-label="GameHub 大屏模式">
      <Transition name="bp-bg">
        <div
          v-if="selected"
          :key="selected.gameId"
          class="bp-backdrop"
          :class="{ 'is-cover': !selectedMedia?.backdropUrl && !selected.posterUrl }"
          :style="backdropUrl ? { backgroundImage: `url(${backdropUrl})` } : undefined"
        ></div>
      </Transition>
      <div class="bp-vignette"></div>

      <header class="bp-header">
        <div class="bp-brand">
          <span class="bp-brand-mark" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="19" height="19" fill="none"><path d="M7.5 8.2h9a3.5 3.5 0 0 1 3.4 2.7l1 4.3a2.3 2.3 0 0 1-4 2l-2-1.7h-5.8l-2 1.7a2.3 2.3 0 0 1-4-2l1-4.3a3.5 3.5 0 0 1 3.4-2.7Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" /><path d="M8 11.5v3M6.5 13h3M15.5 12h.01M17.5 14h.01" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" /></svg>
          </span>
          <span>Game<b>Hub</b></span>
        </div>
        <div class="bp-header-right">
          <span class="bp-clock">{{ now.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' }) }}</span>
          <span class="bp-gamepad" :class="{ 'is-on': Boolean(gamepadName) }">{{ gamepadName ? `手柄：${gamepadName.split(' (')[0]}` : '手柄未连接' }}</span>
          <button class="bp-sound" type="button" :aria-pressed="muted" @click="toggleMuted">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" aria-hidden="true"><path d="M4 9.5v5h3.2l4.3 3.4V6.1L7.2 9.5H4Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" /><path v-if="!muted" d="M14.5 9.2a4 4 0 0 1 0 5.6M17 6.7a7.5 7.5 0 0 1 0 10.6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /><path v-else d="m15.2 9.5 4.3 5m0-5-4.3 5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
            {{ muted ? '静音' : '音效' }}
          </button>
          <button class="bp-exit" type="button" @click="close"><span class="bp-exit-glyph" aria-hidden="true">{{ glyphs.b }}</span> 退出大屏</button>
        </div>
      </header>

      <main v-if="selected" :key="selected.gameId" class="bp-main">
        <div class="bp-kicker"><span>YOUR LIBRARY</span><span class="bp-index">{{ String(selectedIndex + 1).padStart(2, '0') }} <i>/ {{ String(games.length).padStart(2, '0') }}</i></span></div>
        <img v-if="selectedMedia?.logoUrl" :src="selectedMedia.logoUrl" class="bp-logo" alt="" draggable="false" />
        <h1 v-else class="bp-title">{{ selected.name }}</h1>
        <p class="bp-subtitle">
          <span>{{ formatPlaytime(selected.playtimeSeconds) }}</span>
          <span>上次游玩 {{ lastPlayedText(selected.lastPlayedAt) }}</span>
          <span>{{ statusLabel(selected) }}</span>
        </p>
        <div class="bp-actions">
          <button class="bp-action bp-action-primary" type="button" @click="launchSelected"><span class="bp-key bp-key-a" aria-hidden="true">{{ glyphs.a }}</span> 开始游戏</button>
          <button class="bp-action" type="button" @click="openSaves"><span class="bp-key bp-key-x" aria-hidden="true">{{ glyphs.x }}</span> 存档管理</button>
        </div>
      </main>
      <main v-else class="bp-main"><h1 class="bp-title">游戏库是空的</h1></main>

      <div v-if="focusedTask && page === 'home'" class="bp-taskbar">
        <span class="bp-task-dot" aria-hidden="true"></span>
        <strong>{{ taskTitle(focusedTask) }}</strong>
        <span>{{ taskStatus(focusedTask) }}</span>
        <span class="bp-task-game">{{ games.find((game) => game.gameId === focusedTask!.gameId)?.name }}</span>
      </div>

      <footer v-if="page === 'home'" class="bp-footer">
        <div class="bp-rail-head"><span>最近游玩</span><span>{{ games.length }} 款游戏</span></div>
        <div v-if="games.length" class="bp-games">
          <button
            v-for="(game, index) in games"
            :key="game.gameId"
            class="bp-game-card"
            :class="{ 'is-active': index === selectedIndex }"
            :aria-current="index === selectedIndex ? 'true' : undefined"
            :aria-label="`选择 ${game.name}`"
            type="button"
            @click="selectedIndex = index; sound('move')"
            @dblclick="selectedIndex = index; launchSelected()"
          >
            <span class="bp-cover">
              <img v-if="mediaMap[game.gameId]?.coverUrl || mediaMap[game.gameId]?.posterUrl || game.posterUrl || game.iconUrl" :src="mediaMap[game.gameId]?.coverUrl ?? mediaMap[game.gameId]?.posterUrl ?? game.posterUrl ?? game.iconUrl ?? undefined" alt="" draggable="false" />
              <span v-else class="bp-cover-fallback">{{ game.name.slice(0, 1) }}</span>
              <span class="bp-cover-shade"></span>
            </span>
            <span class="bp-card-copy"><strong>{{ game.name }}</strong><small>{{ statusLabel(game) }}</small></span>
            <span v-if="game.processState === 'RUNNING'" class="bp-game-live" aria-hidden="true"></span>
          </button>
        </div>
        <div class="bp-hints">
          <span><i class="bp-dpad">✦</i><b>方向键 / 左摇杆</b> 切换游戏</span>
          <span><i class="bp-key bp-key-a">{{ glyphs.a }}</i><b>开始游戏</b></span>
          <span><i class="bp-key bp-key-x">{{ glyphs.x }}</i><b>存档管理</b></span>
          <span><i class="bp-key bp-key-b">{{ glyphs.b }}</i><b>退出大屏</b></span>
        </div>
      </footer>

      <BigPictureSaves
        v-if="page === 'saves' && localSavesView"
        ref="savesRef"
        :game-name="localSavesGame?.name ?? selected?.name ?? ''"
        :view="localSavesView"
        :cloud-connected="Boolean(cloudConnected)"
        :action-error="deleteError ?? localActionError ?? null"
        :task="focusedTask"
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
        @refresh-cloud="emit('refreshCloud')"
        @restore-cloud="(snapshotId) => emit('restoreCloud', snapshotId)"
        @restore-cloud-launch="(snapshotId) => emit('restoreCloudLaunch', snapshotId)"
        @delete-cloud="deleteCloudSnapshot"
      />
      <div v-if="page === 'saves' && !localSavesView" class="bp-saves-loading"><i></i> 正在准备存档列表…</div>

      <BigPictureConfirm
        v-if="pendingConfirm"
        ref="confirmRef"
        :plan="pendingConfirm.plan"
        :game-name="pendingConfirm.request.gameName"
        :busy="Boolean(confirmBusy)"
        :error="confirmError ?? null"
        :can-replan="Boolean(confirmCanReplan)"
        :glyphs="glyphs"
        @feedback="sound"
        @confirm="(confirmations) => emit('confirm', confirmations)"
        @cancel="emit('cancelConfirm')"
        @replan="emit('replan')"
      />
    </div>
  </Teleport>
</template>

<style scoped>
.big-picture { position: fixed; z-index: 250; inset: 0; display: flex; flex-direction: column; overflow: hidden; color: #f4f8ff; background: #06101c; font-family: inherit; user-select: none; }
.bp-backdrop { position: absolute; inset: -3%; background-position: center 42%; background-size: cover; filter: blur(3px) saturate(1.04); opacity: 0.78; transform: scale(1.04); }
.bp-backdrop.is-cover { filter: blur(12px) saturate(0.9); opacity: 0.45; }
.bp-bg-enter-active, .bp-bg-leave-active { transition: opacity 480ms ease; }
.bp-bg-enter-from, .bp-bg-leave-to { opacity: 0; }
.bp-vignette { position: absolute; inset: 0; background: radial-gradient(ellipse at 28% 45%, rgba(3, 12, 25, 0.03), rgba(3, 12, 25, 0.62) 68%), linear-gradient(90deg, rgba(3, 12, 24, 0.78) 0%, rgba(3, 12, 24, 0.22) 50%, rgba(3, 12, 24, 0.1) 100%), linear-gradient(180deg, rgba(3, 11, 23, 0.62) 0%, transparent 22%, rgba(3, 11, 23, 0.94) 100%); pointer-events: none; }
.bp-header { position: relative; z-index: 3; display: flex; align-items: center; justify-content: space-between; padding: 24px 48px 12px; }
.bp-brand { display: flex; align-items: center; gap: 10px; color: #f3f9ff; font-size: 20px; font-weight: 800; letter-spacing: -0.02em; }
.bp-brand b { color: #67e6ba; }
.bp-brand-mark { display: grid; width: 30px; height: 30px; place-items: center; border: 1px solid rgba(121, 231, 193, 0.25); border-radius: 9px; background: rgba(36, 114, 100, 0.16); color: #84f0cc; }
.bp-header-right { display: flex; align-items: center; gap: 12px; color: #a9bcd8; font-size: 11px; }
.bp-clock { color: #f1f7ff; font-size: 17px; font-weight: 650; font-variant-numeric: tabular-nums; }
.bp-gamepad { display: inline-flex; align-items: center; }
.bp-gamepad::before { width: 6px; height: 6px; margin-right: 7px; border-radius: 50%; background: #637890; content: ''; }
.bp-gamepad.is-on { color: #8cf0c2; }
.bp-gamepad.is-on::before { background: #69e6b4; box-shadow: 0 0 10px rgba(105, 230, 180, 0.75); }
.bp-sound, .bp-exit { display: inline-flex; align-items: center; gap: 6px; padding: 7px 13px; border: 1px solid rgba(229, 243, 255, 0.18); border-radius: 999px; background: rgba(9, 23, 44, 0.48); color: #cfe1fb; font-size: 11px; cursor: pointer; }
.bp-sound:hover, .bp-exit:hover { border-color: rgba(128, 208, 255, 0.7); background: rgba(23, 59, 95, 0.72); }
.bp-exit-glyph { display: inline-grid; width: 19px; height: 19px; place-items: center; border: 1px solid rgba(255, 173, 173, 0.4); border-radius: 50%; background: rgba(255, 255, 255, 0.07); color: #ffc7c7; font-size: 9px; font-weight: 700; }
.bp-main { position: relative; z-index: 2; display: flex; flex: 1; flex-direction: column; justify-content: center; padding: 10px 78px 36px; animation: bp-reveal 360ms cubic-bezier(0.2, 0.75, 0.25, 1) both; }
@keyframes bp-reveal { from { opacity: 0; transform: translateY(12px); filter: blur(4px); } to { opacity: 1; transform: translateY(0); filter: blur(0); } }
.bp-kicker { display: flex; align-items: center; gap: 13px; color: #8edfff; font-size: 11px; font-weight: 700; letter-spacing: 0.22em; }
.bp-index { padding: 3px 9px; border: 1px solid rgba(135, 214, 255, 0.2); border-radius: 999px; color: #d6efff; font-size: 10px; font-weight: 650; letter-spacing: 0.06em; font-variant-numeric: tabular-nums; }
.bp-index i { color: #7397b8; font-style: normal; }
.bp-title { max-width: 78%; margin: 12px 0 0; color: #fff; font-size: clamp(46px, 6.3vw, 96px); font-weight: 780; letter-spacing: -0.055em; line-height: 1.04; text-shadow: 0 12px 40px rgba(0, 0, 0, 0.5); }
.bp-logo { display: block; width: auto; max-width: min(58%, 760px); height: clamp(72px, 13vh, 154px); margin-top: 10px; object-fit: contain; object-position: left center; filter: drop-shadow(0 11px 26px rgba(0, 0, 0, 0.48)); }
.bp-subtitle { display: flex; flex-wrap: wrap; gap: 16px; margin: 19px 0 0; color: #c0d3eb; font-size: 13px; text-shadow: 0 1px 4px rgba(0, 0, 0, 0.4); }
.bp-subtitle span + span { padding-left: 16px; border-left: 1px solid rgba(217, 235, 255, 0.24); }
.bp-actions { display: flex; gap: 11px; margin-top: 28px; }
.bp-action { display: inline-flex; align-items: center; gap: 9px; padding: 11px 22px 11px 14px; border: 1px solid rgba(219, 237, 255, 0.24); border-radius: 15px; background: rgba(8, 24, 46, 0.55); color: #e7f1ff; font-size: 15px; font-weight: 650; cursor: pointer; transition: transform 150ms ease, border-color 150ms ease, background 150ms ease; }
.bp-action:hover { transform: translateY(-1px); border-color: rgba(143, 210, 255, 0.72); background: rgba(21, 49, 83, 0.72); }
.bp-action-primary { border-color: #60e2ad; background: linear-gradient(135deg, #3cda9b, #27bc90); color: #04281e; box-shadow: 0 12px 28px rgba(22, 210, 154, 0.2); }
.bp-action-primary:hover { border-color: #9bf6d2; background: linear-gradient(135deg, #5ee7b4, #38c7a0); }
.bp-key { display: inline-grid; flex: 0 0 26px; width: 26px; height: 26px; place-items: center; border: 1px solid rgba(255, 255, 255, 0.32); border-radius: 50%; font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif; font-size: 11px; font-weight: 700; line-height: 1; text-shadow: 0 1px 0 rgba(255, 255, 255, 0.2); box-shadow: inset 0 2px 2px rgba(255, 255, 255, 0.28), inset 0 -2px 3px rgba(0, 0, 0, 0.22), 0 3px 8px rgba(0, 0, 0, 0.32); position: relative; }
.bp-key-a { border-color: rgba(164, 255, 197, 0.72); background: radial-gradient(circle at 36% 26%, #8de7aa 0%, #42bf70 48%, #167c43 100%); color: #052815; }
.bp-key-b { border-color: rgba(255, 180, 180, 0.72); background: radial-gradient(circle at 36% 26%, #ff9b9b 0%, #e45b62 48%, #982d3c 100%); color: #29080d; }
.bp-key-x { border-color: rgba(169, 213, 255, 0.75); background: radial-gradient(circle at 36% 26%, #9bd0ff 0%, #4a98e8 48%, #1e5ea9 100%); color: #061c38; }
.bp-key-y { border-color: rgba(255, 226, 150, 0.78); background: radial-gradient(circle at 36% 26%, #ffe99c 0%, #e8ba45 48%, #a37a17 100%); color: #2c1c03; }
.bp-footer { position: relative; z-index: 2; padding: 0 48px 20px; }
.bp-rail-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 8px; padding: 0 2px; color: #d6e7fb; font-size: 11px; font-weight: 650; letter-spacing: 0.08em; }
.bp-rail-head span:last-child { color: #7f9fc1; font-size: 10px; font-weight: 500; }
.bp-games { display: flex; gap: 13px; overflow-x: auto; padding: 6px 7px 14px 1px; scrollbar-width: none; }
.bp-games::-webkit-scrollbar { display: none; }
.bp-game-card { position: relative; display: flex; flex: 0 0 252px; flex-direction: column; gap: 8px; padding: 0; border: 0; background: transparent; color: #edf6ff; text-align: left; cursor: pointer; transition: transform 210ms cubic-bezier(0.2, 0.8, 0.2, 1), filter 210ms ease; }
.bp-game-card:hover { transform: translateY(-2px); }
.bp-game-card.is-active { transform: translateY(-4px) scale(1.045); z-index: 1; }
.bp-cover { position: relative; display: block; width: 100%; aspect-ratio: 16 / 9; overflow: hidden; border: 1px solid rgba(231, 243, 255, 0.18); border-radius: 12px; background: #12283e; box-shadow: 0 12px 26px rgba(0, 0, 0, 0.24); }
.bp-cover img { width: 100%; height: 100%; object-fit: cover; display: block; }
.bp-cover-fallback { position: absolute; inset: 0; display: grid; place-items: center; color: #8edfff; font-size: 38px; font-weight: 700; }
.bp-cover-shade { position: absolute; inset: 0; background: linear-gradient(180deg, transparent 48%, rgba(2, 10, 20, 0.54)); }
.bp-game-card.is-active .bp-cover { border-color: rgba(125, 244, 198, 0.86); box-shadow: 0 0 0 2px rgba(103, 234, 184, 0.24), 0 14px 35px rgba(0, 0, 0, 0.35); }
.bp-card-copy { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; padding: 0 2px; }
.bp-card-copy strong { overflow: hidden; font-size: 12px; font-weight: 600; text-overflow: ellipsis; white-space: nowrap; }
.bp-card-copy small { flex: 0 0 auto; color: #91aac7; font-size: 9.5px; }
.bp-card-copy strong { color: #b7c8da; }
.bp-game-card.is-active .bp-card-copy strong { color: #fff; }
.bp-game-live { position: absolute; top: 8px; right: 8px; width: 7px; height: 7px; border-radius: 50%; background: #6ee9bd; box-shadow: 0 0 10px #6ee9bd; }
.bp-hints { display: flex; flex-wrap: wrap; gap: 7px 22px; padding-top: 12px; border-top: 1px solid rgba(219, 237, 255, 0.11); color: #8fa9ca; font-size: 11px; }
.bp-hints span { display: inline-flex; align-items: center; gap: 7px; }
.bp-hints b { color: #dceaff; font-weight: 600; }
.bp-dpad { display: inline-grid; width: 23px; height: 23px; place-items: center; border: 1px solid rgba(207, 230, 255, 0.3); border-radius: 8px; background: linear-gradient(145deg, #38536f, #13243b); color: #e0f2ff; font-size: 15px; font-style: normal; box-shadow: inset 0 1px 1px rgba(255, 255, 255, 0.25), 0 2px 7px rgba(0, 0, 0, 0.3); }
.bp-taskbar { position: absolute; z-index: 4; top: 82px; right: 48px; display: flex; align-items: center; gap: 9px; padding: 8px 13px; border: 1px solid rgba(124, 225, 191, 0.22); border-radius: 999px; background: rgba(5, 23, 33, 0.62); backdrop-filter: blur(9px); color: #b8d9dc; font-size: 11px; }
.bp-taskbar strong { color: #dcfbef; font-weight: 600; }
.bp-taskbar small { margin-left: 4px; color: #d8f3e8; }
.bp-taskbar .bp-task-game { color: #7f9fbd; }
.bp-task-dot { width: 6px; height: 6px; border-radius: 50%; background: #6ee9bd; box-shadow: 0 0 9px #6ee9bd; animation: bp-pulse 1s ease infinite alternate; }
@keyframes bp-pulse { to { opacity: 0.3; } }
.bp-saves-loading { position: absolute; z-index: 5; inset: 0; display: flex; align-items: center; justify-content: center; gap: 10px; background: rgba(2, 9, 19, 0.92); color: #99cfc5; font-size: 13px; }
@media (max-width: 1100px) { .bp-header { padding-left: 28px; padding-right: 28px; } .bp-main { padding-left: 42px; padding-right: 42px; } .bp-footer { padding-left: 28px; padding-right: 28px; } .bp-game-card { flex-basis: 220px; } .bp-taskbar { right: 28px; } }
@media (max-height: 720px) { .bp-header { padding-top: 16px; } .bp-main { padding-bottom: 10px; } .bp-title { font-size: clamp(38px, 5vw, 62px); } .bp-logo { height: 70px; } .bp-actions { margin-top: 18px; } .bp-footer { padding-bottom: 12px; } .bp-game-card { flex-basis: 215px; } .bp-hints { padding-top: 9px; } }
</style>
