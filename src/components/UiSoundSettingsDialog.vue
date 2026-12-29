<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import UiIcon from './UiIcon.vue'
import {
  DEFAULT_UI_SOUNDS,
  UI_SOUND_ACTIONS,
  loadUiSoundSelection,
  saveUiSoundSelection,
  uiSoundLibrary,
  uiSoundOption,
  type UiSoundKind,
  type UiSoundSelection,
} from '../state/uiSounds'

const emit = defineEmits<{ close: [] }>()
const selection = ref<UiSoundSelection>(loadUiSoundSelection())
const playing = ref<UiSoundKind | null>(null)
let previewAudio: HTMLAudioElement | null = null

function stopPreview(): void {
  if (previewAudio) {
    previewAudio.pause()
    previewAudio = null
  }
  playing.value = null
}

function preview(kind: UiSoundKind): void {
  stopPreview()
  const url = uiSoundOption(selection.value[kind] ?? '')?.url ?? ''
  if (!url) return
  const audio = new Audio(url)
  audio.volume = 0.82
  previewAudio = audio
  playing.value = kind
  audio.onended = () => {
    if (previewAudio === audio) stopPreview()
  }
  void audio.play().catch(() => {
    if (previewAudio === audio) stopPreview()
  })
}

function choose(kind: UiSoundKind, event: Event): void {
  const id = (event.target as HTMLSelectElement).value
  selection.value = saveUiSoundSelection({ ...selection.value, [kind]: id })
  preview(kind)
}

function reset(): void {
  stopPreview()
  selection.value = saveUiSoundSelection({ ...DEFAULT_UI_SOUNDS })
}

function close(): void {
  stopPreview()
  emit('close')
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== 'Escape') return
  event.preventDefault()
  event.stopPropagation()
  close()
}

onMounted(() => window.addEventListener('keydown', onKeydown, true))
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown, true)
  stopPreview()
})
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="close">
      <section class="ui-sound-dialog" role="dialog" aria-modal="true" aria-labelledby="ui-sound-title">
        <header class="editor-head">
          <div>
            <p class="eyebrow">大屏模式 · 声音</p>
            <h2 id="ui-sound-title"><UiIcon name="sound" /> UI 音效</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭音效设置" @click="close">×</button>
        </header>
        <div class="ui-sound-body">
          <p class="ui-sound-intro">为四个动作各选一个音效。选择会立即保存，下次打开大屏模式时生效；大屏里的静音开关仍然有效。</p>
          <div class="ui-sound-list">
            <div v-for="action in UI_SOUND_ACTIONS" :key="action.kind" class="ui-sound-row" :class="{ 'is-playing': playing === action.kind }">
              <div class="ui-sound-copy">
                <strong>{{ action.label }}</strong>
                <small>{{ action.hint }}</small>
              </div>
              <select
                class="ui-sound-select"
                :aria-label="`${action.label}音效`"
                :value="selection[action.kind]"
                @change="choose(action.kind, $event)"
              >
                <option v-for="option in uiSoundLibrary" :key="option.id" :value="option.id">{{ option.name }}</option>
              </select>
              <button class="btn btn-secondary btn-small ui-sound-preview" type="button" @click="preview(action.kind)">
                <UiIcon name="play" />{{ playing === action.kind ? '播放中' : '试听' }}
              </button>
            </div>
          </div>
          <p class="ui-sound-hint">音效素材：Nintendo Switch Sound Effects Library by GammelSami（{{ uiSoundLibrary.length }} 个 WAV，全部内置离线）。</p>
        </div>
        <footer class="ui-sound-footer">
          <button class="btn btn-quiet btn-small" type="button" @click="reset">恢复默认</button>
          <span>默认：tick / select / enter &amp; back / turnon</span>
          <button class="btn btn-primary btn-small" type="button" @click="close">完成</button>
        </footer>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.ui-sound-dialog { width: min(760px, 94vw); max-height: 88vh; overflow: hidden; display: flex; flex-direction: column; border: 1px solid var(--line-strong); border-radius: 18px; background: var(--panel); color: var(--text); box-shadow: var(--shadow); }
.ui-sound-dialog h2 { display: flex; align-items: center; gap: 8px; font-size: 20px; }
.ui-sound-body { min-height: 0; overflow: auto; padding: 18px 24px 8px; }
.ui-sound-intro { color: var(--muted); font-size: 12px; line-height: 1.75; }
.ui-sound-list { display: flex; flex-direction: column; gap: 9px; margin-top: 16px; }
.ui-sound-row { display: grid; align-items: center; gap: 12px; grid-template-columns: minmax(0, 1fr) minmax(160px, 220px) auto; padding: 11px 12px; border: 1px solid var(--line); border-radius: 12px; background: rgba(5, 16, 28, .28); transition: border-color 150ms ease, background-color 150ms ease; }
.ui-sound-row.is-playing { border-color: rgba(66, 223, 138, .55); background: rgba(26, 87, 64, .16); }
.ui-sound-copy { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.ui-sound-copy strong { font-size: 13px; font-weight: 620; }
.ui-sound-copy small { color: var(--muted); font-size: 11px; line-height: 1.45; }
.ui-sound-select { width: 100%; height: 32px; border: 1px solid var(--line-strong); border-radius: 8px; background: var(--panel-2); color: var(--text); padding: 0 8px; font-size: 12px; }
.ui-sound-preview { min-width: 77px; justify-content: center; white-space: nowrap; }
.ui-sound-hint { margin-top: 14px; color: var(--faint); font-size: 11px; line-height: 1.7; }
.ui-sound-footer { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; padding: 13px 24px; border-top: 1px solid var(--line); color: var(--muted); font-size: 11px; }
.ui-sound-footer span { flex: 1; }
@media (max-width: 620px) { .ui-sound-row { grid-template-columns: 1fr auto; } .ui-sound-copy { grid-column: 1; } .ui-sound-select { grid-column: 1; } .ui-sound-preview { grid-column: 2; grid-row: 1 / span 2; } }
</style>
