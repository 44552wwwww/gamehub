<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import moveSoundUrl from '../assets/sounds/ui-move.ogg?url'
import confirmSoundUrl from '../assets/sounds/ui-confirm.ogg?url'
import backSoundUrl from '../assets/sounds/ui-back.ogg?url'
import launchSoundUrl from '../assets/sounds/ui-launch.ogg?url'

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

const props = defineProps<{
  games: BigPictureGame[]
  initialGameId?: string | null
  blocked?: boolean
}>()

const emit = defineEmits<{
  close: []
  launch: [gameId: string]
  openLocalSaves: [gameId: string]
  edit: [gameId: string]
  addGame: []
  openStorage: []
  deleteGame: [gameId: string]
  unlinkGame: [gameId: string]
}>()

const selectedIndex = ref(
  Math.max(0, props.games.findIndex((game) => game.gameId === props.initialGameId)),
)
const selected = computed(() => props.games[selectedIndex.value] ?? null)
const now = ref(new Date())
const gamepadName = ref('')
const muted = ref(false)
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
        // The synthesized fallback stays available if a sample cannot load.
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
    if (context.state === 'suspended') void context.resume().catch(() => {})
    const start = context.currentTime + offset
    const oscillator = context.createOscillator()
    const gain = context.createGain()
    oscillator.type = options.type ?? 'sine'
    oscillator.frequency.setValueAtTime(frequency, start)
    if (options.to) {
      oscillator.frequency.exponentialRampToValueAtTime(options.to, start + duration)
    }
    gain.gain.setValueAtTime(0.0001, start)
    gain.gain.exponentialRampToValueAtTime(options.volume ?? 0.036, start + 0.008)
    gain.gain.exponentialRampToValueAtTime(0.0001, start + duration)
    oscillator.connect(gain)
    gain.connect(masterGain ?? context.destination)
    oscillator.start(start)
    oscillator.stop(start + duration + 0.02)
  } catch {
    // Audio is optional; a missing/blocked AudioContext must never break navigation.
  }
}

function sound(kind: SoundKind): void {
  // Prefer the real CC0 UI samples from Kenney when decoded; synthesized cues are
  // the fallback for first-frame/invalid-audio cases.
  const sampleVolume = kind === 'move' ? 0.38 : kind === 'launch' ? 0.62 : 0.5
  if (playSample(kind, sampleVolume)) return
  if (kind === 'move') {
    // Soft, warm "tick" rather than a sharp beep. Keeps quick stick navigation gentle.
    tone(620, 0.05, 0, { type: 'triangle', volume: 0.05, to: 560 })
  }
  if (kind === 'confirm') {
    tone(610, 0.075, 0, { type: 'sine', volume: 0.065, to: 660 })
    tone(920, 0.12, 0.055, { type: 'sine', volume: 0.052 })
  }
  if (kind === 'back') {
    tone(560, 0.075, 0, { type: 'sine', volume: 0.06, to: 500 })
    tone(370, 0.12, 0.055, { type: 'sine', volume: 0.047 })
  }
  if (kind === 'launch') {
    // Short three-note rise, inspired by console "start game" feedback.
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

function openBackup(): void {
  if (!selected.value) return
  sound('confirm')
  emit('openLocalSaves', selected.value.gameId)
}

function editSelected(): void {
  if (!selected.value) return
  sound('confirm')
  emit('edit', selected.value.gameId)
}

function addGame(): void {
  sound('confirm')
  emit('addGame')
}

function openStorage(): void {
  sound('confirm')
  emit('openStorage')
}

function deleteSelected(): void {
  if (!selected.value) return
  sound('back')
  emit('deleteGame', selected.value.gameId)
}

function unlinkSelected(): void {
  if (!selected.value) return
  sound('back')
  emit('unlinkGame', selected.value.gameId)
}

function close(): void {
  sound('back')
  emit('close')
}

function onKeydown(event: KeyboardEvent): void {
  if (props.blocked) return
  const key = event.key.toLowerCase()
  if (['arrowleft', 'arrowup', 'arrowright', 'arrowdown', 'enter', 'escape', ' ', 'x', 'y'].includes(key)) {
    event.stopPropagation()
  }
  if (event.repeat) return
  if (key === 'arrowleft' || key === 'arrowup') move(-1)
  else if (key === 'arrowright' || key === 'arrowdown') move(1)
  else if (key === 'enter' || key === ' ') launchSelected()
  else if (key === 'escape') close()
  else if (key === 'x') openBackup()
  else if (key === 'y') editSelected()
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
  if (action === 'activate') launchSelected()
  else if (action === 'back' || action === 'start') close()
  else if (action === 'backup') openBackup()
  else if (action === 'edit') editSelected()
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
    // The keyboard/mouse path remains available if the native bridge cannot start.
  }
}

watch(
  () => props.games.map((game) => game.gameId).join('|'),
  () => {
    if (!props.games.length) selectedIndex.value = 0
    else if (selectedIndex.value >= props.games.length) selectedIndex.value = props.games.length - 1
  },
)

onMounted(() => {
  // Prime/unlock Web Audio while the opening click is still a user gesture. Otherwise
  // the first gamepad-driven navigation can arrive outside a gesture and stay silent.
  unlockAudio()
  void preloadSamples()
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

function statusLabel(game: BigPictureGame): string {
  if (game.processState === 'RUNNING') return '正在游戏'
  if (game.installState !== 'INSTALLED') return '程序缺失'
  if (game.cloudState === 'AVAILABLE') return '已云备份'
  return game.saveState === 'LOCAL' ? '本地进度' : '等待设置'
}
</script>

<template>
  <Teleport to="body">
    <div class="big-picture" role="dialog" aria-modal="true" aria-label="GameHub 大屏模式">
      <Transition name="bp-bg">
        <div
          v-if="selected"
          :key="selected.gameId"
          class="bp-backdrop"
          :style="selected.posterUrl ? { backgroundImage: `url(${selected.posterUrl})` } : undefined"
        ></div>
      </Transition>
      <div class="bp-vignette"></div>

      <header class="bp-header">
        <div class="bp-brand">
          <span class="bp-brand-dot"></span> GameHub <small>大屏模式</small>
        </div>
        <div class="bp-header-right">
          <span class="bp-clock">{{ now.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' }) }}</span>
          <span class="bp-gamepad" :class="{ 'is-on': Boolean(gamepadName) }">
            {{ gamepadName ? `手柄：${gamepadName}` : '手柄未连接 · 可用键盘' }}
          </span>
          <button class="bp-sound" type="button" :aria-pressed="muted" @click="toggleMuted">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" aria-hidden="true">
              <path d="M4 9.5v5h3.2l4.3 3.4V6.1L7.2 9.5H4Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" />
              <path v-if="!muted" d="M14.5 9.2a4 4 0 0 1 0 5.6M17 6.7a7.5 7.5 0 0 1 0 10.6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
              <path v-else d="m15.2 9.5 4.3 5m0-5-4.3 5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
            </svg>
            {{ muted ? '音效已关' : '音效开启' }}
          </button>
          <button class="bp-exit" type="button" @click="close">
            <span class="bp-key bp-key-b bp-exit-glyph" aria-hidden="true">{{ glyphs.b }}</span> 退出大屏
          </button>
        </div>
      </header>

      <main v-if="selected" :key="selected.gameId" class="bp-main">
        <div class="bp-kicker">
          <span>YOUR LIBRARY</span>
          <span class="bp-index">{{ String(selectedIndex + 1).padStart(2, '0') }} <i>/ {{ String(games.length).padStart(2, '0') }}</i></span>
        </div>
        <h1 class="bp-title">{{ selected.name }}</h1>
        <p class="bp-subtitle">
          <span>{{ statusLabel(selected) }}</span>
          <span>本机游戏</span>
          <span>已玩 {{ formatPlaytime(selected.playtimeSeconds) }}</span>
        </p>
        <div class="bp-actions">
          <button class="bp-action bp-action-primary" type="button" @click="launchSelected">
            <span class="bp-key bp-key-a" aria-hidden="true">{{ glyphs.a }}</span> 开始游戏
          </button>
          <button class="bp-action" type="button" @click="openBackup">
            <span class="bp-key bp-key-x" aria-hidden="true">{{ glyphs.x }}</span> 备份与恢复
          </button>
          <button class="bp-action" type="button" @click="editSelected">
            <span class="bp-key bp-key-y" aria-hidden="true">{{ glyphs.y }}</span> 编辑游戏
          </button>
        </div>
        <div class="bp-secondary">
          <button type="button" @click="addGame"><span aria-hidden="true">＋</span> 添加游戏</button>
          <button type="button" @click="openStorage"><span aria-hidden="true">☁</span> 云盘与同步</button>
          <button class="is-danger" type="button" @click="deleteSelected"><span aria-hidden="true">×</span> 删除游戏…</button>
          <button type="button" @click="unlinkSelected"><span aria-hidden="true">↗</span> 移出列表</button>
        </div>
      </main>
      <main v-else class="bp-main"><h1 class="bp-title">游戏库是空的</h1></main>

      <footer class="bp-footer">
        <div v-if="games.length" class="bp-games">
          <button
            v-for="(game, index) in games"
            :key="game.gameId"
            class="bp-game-card"
            :class="{ 'is-active': index === selectedIndex }"
            type="button"
            :aria-current="index === selectedIndex ? 'true' : undefined"
            :aria-label="`选择 ${game.name}`"
            @click="selectedIndex = index; sound('move')"
            @dblclick="selectedIndex = index; launchSelected()"
          >
            <span class="bp-game-art">
              <img v-if="game.iconUrl" :src="game.iconUrl" alt="" draggable="false" />
              <span v-else>{{ game.name.slice(0, 1) }}</span>
            </span>
            <span class="bp-game-copy">
              <strong>{{ game.name }}</strong>
              <small>{{ statusLabel(game) }}<template v-if="game.processState === 'RUNNING'"> · 进行中</template></small>
            </span>
            <span v-if="game.processState === 'RUNNING'" class="bp-game-live" aria-hidden="true"></span>
          </button>
        </div>
        <div class="bp-hints">
          <span class="bp-hint"><span class="bp-dpad" aria-hidden="true">✦</span><b>方向键 / 左摇杆</b> 切换游戏</span>
          <span class="bp-hint"><span class="bp-key bp-key-a" aria-hidden="true">{{ glyphs.a }}</span><b>开始游戏</b><small>Enter</small></span>
          <span class="bp-hint"><span class="bp-key bp-key-x" aria-hidden="true">{{ glyphs.x }}</span><b>备份与恢复</b></span>
          <span class="bp-hint"><span class="bp-key bp-key-y" aria-hidden="true">{{ glyphs.y }}</span><b>编辑游戏</b></span>
          <span class="bp-hint"><span class="bp-key bp-key-b" aria-hidden="true">{{ glyphs.b }}</span><b>退出大屏</b><small>Esc</small></span>
        </div>
      </footer>
    </div>
  </Teleport>
</template>

<style scoped>
.big-picture {
  position: fixed;
  z-index: 2000;
  inset: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  color: #f4f8ff;
  background: #07111f;
  font-family: inherit;
  user-select: none;
}
.bp-backdrop {
  position: absolute;
  inset: -4%;
  background-position: center;
  background-size: cover;
  filter: blur(5px) saturate(1.08);
  opacity: 0.56;
  transform: scale(1.04);
}
.bp-bg-enter-active,
.bp-bg-leave-active {
  transition: opacity 420ms ease;
}
.bp-bg-enter-from,
.bp-bg-leave-to {
  opacity: 0;
}
.bp-vignette {
  position: absolute;
  inset: 0;
  background:
    radial-gradient(circle at 28% 38%, rgba(6, 20, 42, 0.08), rgba(3, 11, 24, 0.7) 70%),
    linear-gradient(180deg, rgba(3, 12, 26, 0.6) 0%, rgba(3, 12, 26, 0.08) 35%, rgba(3, 12, 26, 0.9) 100%);
  pointer-events: none;
}
.bp-header { position: relative; z-index: 2; display: flex; align-items: center; justify-content: space-between; padding: 28px 46px; }
.bp-brand { display: flex; align-items: center; gap: 10px; font-size: 22px; font-weight: 800; letter-spacing: -0.03em; }
.bp-brand small { margin-left: 3px; padding-left: 11px; border-left: 1px solid rgba(231, 243, 255, 0.28); color: #a7bcd8; font-size: 12px; font-weight: 500; letter-spacing: 0.08em; }
.bp-brand-dot { width: 10px; height: 10px; border-radius: 50%; background: #69e6b4; box-shadow: 0 0 18px #69e6b4; }
.bp-header-right { display: flex; align-items: center; gap: 14px; color: #a9bcd8; font-size: 12px; }
.bp-clock { color: #f1f7ff; font-size: 17px; font-weight: 650; font-variant-numeric: tabular-nums; }
.bp-gamepad { display: inline-flex; align-items: center; }
.bp-gamepad::before { width: 6px; height: 6px; margin-right: 7px; border-radius: 50%; background: #60758f; box-shadow: 0 0 0 3px rgba(96, 117, 143, 0.12); content: ''; }
.bp-gamepad.is-on { color: #8cf0c2; }
.bp-gamepad.is-on::before { background: #69e6b4; box-shadow: 0 0 10px rgba(105, 230, 180, 0.75); }
.bp-sound, .bp-exit { display: inline-flex; align-items: center; gap: 6px; padding: 7px 13px; border: 1px solid rgba(229, 243, 255, 0.18); border-radius: 999px; background: rgba(9, 23, 44, 0.48); color: #cfe1fb; font-size: 11px; cursor: pointer; }
.bp-exit { display: inline-flex; align-items: center; gap: 7px; background: rgba(8, 20, 36, 0.56); }
.bp-exit .bp-exit-glyph { flex-basis: 20px; width: 20px; height: 20px; border-color: rgba(255, 173, 173, 0.4); background: rgba(255, 255, 255, 0.07); color: #ffc7c7; font-size: 9.5px; font-weight: 700; text-shadow: 0 1px 0 rgba(255, 255, 255, 0.15); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.2), 0 1px 4px rgba(0, 0, 0, 0.22); }
.bp-sound:hover, .bp-exit:hover { border-color: rgba(128, 208, 255, 0.7); background: rgba(23, 59, 95, 0.72); }
.bp-main { position: relative; z-index: 2; display: flex; flex: 1; flex-direction: column; justify-content: center; padding: 10px 70px 40px; animation: bp-reveal 360ms cubic-bezier(0.2, 0.75, 0.25, 1) both; }
@keyframes bp-reveal {
  from { opacity: 0; transform: translateY(12px); filter: blur(4px); }
  to { opacity: 1; transform: translateY(0); filter: blur(0); }
}
.bp-kicker { display: flex; align-items: center; gap: 14px; color: #7ad9ff; font-size: 12px; font-weight: 700; letter-spacing: 0.24em; }
.bp-index { padding: 3px 9px; border: 1px solid rgba(135, 214, 255, 0.24); border-radius: 999px; color: #d6efff; font-size: 10px; font-weight: 650; letter-spacing: 0.08em; font-variant-numeric: tabular-nums; }
.bp-index i { color: #7397b8; font-style: normal; }
.bp-title { max-width: 85%; margin: 11px 0 0; color: #fff; font-size: clamp(44px, 6.3vw, 92px); font-weight: 780; letter-spacing: -0.055em; line-height: 1.04; text-shadow: 0 12px 40px rgba(0, 0, 0, 0.5); }
.bp-subtitle { display: flex; gap: 20px; margin: 23px 0 0; color: #c2d4ec; font-size: 15px; }
.bp-subtitle span + span { padding-left: 20px; border-left: 1px solid rgba(217, 235, 255, 0.28); }
.bp-actions { display: flex; flex-wrap: wrap; gap: 13px; margin-top: 34px; }
.bp-secondary { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 18px; }
.bp-secondary button { padding: 6px 11px; border: 1px solid rgba(205, 229, 255, 0.13); border-radius: 8px; background: rgba(5, 17, 33, 0.34); color: #a8c0dd; font-size: 11px; cursor: pointer; transition: color 140ms ease, border-color 140ms ease, background 140ms ease; }
.bp-secondary button span { margin-right: 4px; color: #88b8e6; }
.bp-secondary button:hover { border-color: rgba(135, 209, 255, 0.42); background: rgba(19, 48, 78, 0.65); color: #e2f0ff; }
.bp-secondary button.is-danger:hover { border-color: rgba(255, 153, 153, 0.42); background: rgba(74, 30, 39, 0.48); color: #ffc6c6; }
.bp-action { display: inline-flex; align-items: center; gap: 9px; padding: 11px 21px 11px 14px; border: 1px solid rgba(219, 237, 255, 0.24); border-radius: 15px; background: rgba(8, 24, 46, 0.55); color: #e7f1ff; font-size: 15px; font-weight: 650; cursor: pointer; transition: transform 150ms ease, border-color 150ms ease, background 150ms ease; }
.bp-action:hover { transform: translateY(-1px); border-color: rgba(143, 210, 255, 0.72); background: rgba(21, 49, 83, 0.72); }
.bp-action-primary { border-color: #60e2ad; background: linear-gradient(135deg, #3cda9b, #27bc90); color: #04281e; box-shadow: 0 12px 28px rgba(22, 210, 154, 0.2); }
.bp-action-primary:hover { border-color: #9bf6d2; background: linear-gradient(135deg, #5ee7b4, #38c7a0); }
.bp-play-icon { margin-right: 7px; font-size: 12px; }
.bp-footer { position: relative; z-index: 2; padding: 0 46px 26px; }
.bp-games { display: flex; gap: 12px; overflow-x: auto; padding: 11px 1px 13px; scrollbar-width: thin; }
.bp-game-card { display: flex; align-items: center; gap: 13px; min-width: 268px; padding: 12px 14px; border: 1px solid rgba(229, 243, 255, 0.16); border-radius: 17px; background: rgba(6, 18, 35, 0.62); color: #e7f2ff; text-align: left; cursor: pointer; transition: border-color 150ms ease, background 150ms ease, transform 150ms ease; }
.bp-game-card:hover { transform: translateY(-2px); background: rgba(16, 40, 69, 0.78); }
.bp-game-card.is-active { border-color: #6ee8c0; background: rgba(21, 64, 83, 0.82); box-shadow: 0 0 0 1px rgba(110, 232, 192, 0.35), 0 12px 26px rgba(0, 0, 0, 0.3); transform: translateY(-2px); }
.bp-game-art { display: grid; flex: 0 0 58px; width: 58px; height: 58px; place-items: center; overflow: hidden; border: 1px solid rgba(210, 232, 255, 0.18); border-radius: 16px; background: linear-gradient(145deg, #234a76, #11233e); color: #9adfff; font-size: 22px; font-weight: 700; box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.14), 0 6px 14px rgba(0, 0, 0, 0.25); }
.bp-game-art img { width: 100%; height: 100%; object-fit: cover; }
.bp-game-card.is-active .bp-game-art { border-color: rgba(157, 255, 213, 0.68); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.2), 0 0 0 2px rgba(112, 235, 190, 0.34), 0 0 22px rgba(112, 235, 190, 0.2); }
.bp-game-copy { display: flex; min-width: 0; flex-direction: column; gap: 3px; }
.bp-game-copy strong { overflow: hidden; max-width: 178px; font-size: 14px; text-overflow: ellipsis; white-space: nowrap; }
.bp-game-copy small { color: #9ab6d8; font-size: 11px; }
.bp-game-live { width: 7px; height: 7px; margin-left: auto; border-radius: 50%; background: #69e6b4; box-shadow: 0 0 10px #69e6b4; }
.bp-hints { display: flex; flex-wrap: wrap; gap: 8px 24px; padding-top: 10px; border-top: 1px solid rgba(219, 237, 255, 0.13); color: #8fa9ca; font-size: 11px; }
.bp-hints b { color: #dceaff; font-weight: 650; }
.bp-hint { display: inline-flex; align-items: center; gap: 7px; }
.bp-hint small { margin-left: -1px; padding: 2px 6px; border: 1px solid rgba(191, 218, 245, 0.19); border-radius: 5px; background: rgba(5, 15, 29, 0.42); color: #86a0c0; font-size: 9px; line-height: 1.2; }
.bp-key {
  display: inline-grid;
  flex: 0 0 25px;
  width: 25px;
  height: 25px;
  place-items: center;
  border: 1px solid rgba(255, 255, 255, 0.32);
  border-radius: 50%;
  font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif;
  font-size: 11px;
  font-weight: 800;
  line-height: 1;
  text-shadow: 0 1px 0 rgba(255, 255, 255, 0.2);
  box-shadow: inset 0 2px 2px rgba(255, 255, 255, 0.28), inset 0 -2px 3px rgba(0, 0, 0, 0.22), 0 3px 8px rgba(0, 0, 0, 0.32);
}
.bp-action .bp-key { flex-basis: 29px; width: 29px; height: 29px; font-size: 12.5px; }
.bp-key-a { border-color: rgba(164, 255, 197, 0.72); background: radial-gradient(circle at 36% 26%, #8de7aa 0%, #42bf70 48%, #167c43 100%); color: #052815; }
.bp-key-b { border-color: rgba(255, 180, 180, 0.72); background: radial-gradient(circle at 36% 26%, #ff9b9b 0%, #e45b62 48%, #982d3c 100%); color: #29080d; }
.bp-key-x { border-color: rgba(169, 213, 255, 0.75); background: radial-gradient(circle at 36% 26%, #9bd0ff 0%, #4a98e8 48%, #1e5ea9 100%); color: #061c38; }
.bp-key-y { border-color: rgba(255, 226, 150, 0.78); background: radial-gradient(circle at 36% 26%, #ffe99c 0%, #e8ba45 48%, #a37a17 100%); color: #2c1c03; }
.bp-dpad {
  display: inline-grid;
  width: 23px;
  height: 23px;
  place-items: center;
  border: 1px solid rgba(207, 230, 255, 0.3);
  border-radius: 8px;
  background: linear-gradient(145deg, #38536f, #13243b);
  color: #e0f2ff;
  font-size: 15px;
  line-height: 1;
  box-shadow: inset 0 1px 1px rgba(255, 255, 255, 0.25), 0 2px 7px rgba(0, 0, 0, 0.3);
}
@media (max-height: 640px) {
  .bp-header { padding-top: 18px; padding-bottom: 18px; }
  .bp-main { padding-bottom: 15px; }
  .bp-title { font-size: clamp(36px, 5vw, 62px); }
  .bp-actions { margin-top: 20px; }
}
</style>
