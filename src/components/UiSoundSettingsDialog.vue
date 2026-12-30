<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import UiIcon from './UiIcon.vue'
import {
  UI_SOUND_PRESETS,
  UI_SOUND_ACTIONS,
  loadUiSoundProfile,
  saveUiSoundProfile,
  uiSoundLibrary,
  uiSoundOption,
  type UiSoundKind,
  type UiSoundPresetId,
  type UiSoundSelection,
} from '../state/uiSounds'

const props = defineProps<{ glyphs?: { a: string; b: string } }>()
const emit = defineEmits<{ close: [] }>()
const dialog = ref<HTMLElement | null>(null)
const profile = loadUiSoundProfile()
const selection = ref<UiSoundSelection>(profile.selection)
const presetId = ref<UiSoundPresetId>(profile.presetId)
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

function choose(kind: UiSoundKind, id: string): void {
  selection.value = saveUiSoundProfile('custom', { ...selection.value, [kind]: id })
  presetId.value = 'custom'
  preview(kind)
}

function cycleSound(kind: UiSoundKind, step: number): void {
  const index = uiSoundLibrary.findIndex(option => option.id === selection.value[kind])
  const option = uiSoundLibrary[(index + step + uiSoundLibrary.length) % uiSoundLibrary.length]
  if (option) choose(kind, option.id)
}

function focusControl(control?: HTMLElement | null): void {
  control?.focus({ preventScroll: true })
  control?.scrollIntoView?.({ block: 'nearest' })
}

function focusRow(row?: HTMLElement): void {
  const preferred = row?.querySelector<HTMLElement>('[aria-pressed="true"], .ui-sound-preview, .btn-primary')
  focusControl(preferred ?? row?.querySelector('button'))
}

function handleAction(action: string): void {
  if (!props.glyphs || !dialog.value) return
  if (action === 'back') return close()
  const rows = Array.from(dialog.value.querySelectorAll<HTMLElement>('[data-sound-row]'))
  const index = rows.findIndex(row => row.contains(document.activeElement))
  const row = rows[index]
  if (!row) {
    if (action === 'activate' && document.activeElement === dialog.value.querySelector('.icon-button')) close()
    else focusRow(rows[0])
    return
  }
  if (action === 'up' || action === 'down') {
    const next = rows[(index + (action === 'up' ? -1 : 1) + rows.length) % rows.length]
    focusRow(next)
  } else if (action === 'left' || action === 'right') {
    const step = action === 'left' ? -1 : 1
    if (row.dataset.soundRow) {
      cycleSound(row.dataset.soundRow, step)
    } else {
      const buttons = Array.from(row.querySelectorAll('button'))
      const current = buttons.findIndex(button => button === document.activeElement)
      focusControl(buttons[(current + step + buttons.length) % buttons.length])
    }
  } else if (action === 'activate') {
    if (row.dataset.soundRow) preview(row.dataset.soundRow)
    else if (document.activeElement instanceof HTMLButtonElement) document.activeElement.click()
  }
}

defineExpose({ handleAction })

function selectPreset(id: Exclude<UiSoundPresetId, 'custom'>): void {
  stopPreview()
  const preset = UI_SOUND_PRESETS.find(item => item.id === id)
  if (!preset) return
  selection.value = saveUiSoundProfile(id, { ...preset.selection })
  presetId.value = id
}

function reset(): void {
  selectPreset('default')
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

onMounted(() => {
  if (props.glyphs) focusRow(dialog.value?.querySelector<HTMLElement>('.ui-sound-presets') ?? undefined)
  else window.addEventListener('keydown', onKeydown, true)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown, true)
  stopPreview()
})
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="close">
      <section ref="dialog" class="ui-sound-dialog" :class="{ 'is-controller': glyphs }" role="dialog" aria-modal="true" aria-labelledby="ui-sound-title">
        <header class="editor-head">
          <div>
            <p class="eyebrow">大屏模式 · 声音</p>
            <h2 id="ui-sound-title"><UiIcon name="sound" /> UI 音效</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭音效设置" @click="close">×</button>
        </header>
        <div class="ui-sound-body">
          <p class="ui-sound-intro">先选择整套音效，再按需调整单个动作。修改会立即保存，下次打开大屏模式时继续使用；静音开关仍然有效。</p>
          <div class="ui-sound-presets" data-sound-row="" aria-label="音效组合">
            <button
              v-for="preset in UI_SOUND_PRESETS"
              :key="preset.id"
              class="ui-sound-preset"
              :class="{ 'is-selected': presetId === preset.id }"
              type="button"
              :aria-pressed="presetId === preset.id"
              @click="selectPreset(preset.id)"
            >
              <strong>{{ preset.label }}</strong>
              <small>{{ preset.hint }}</small>
            </button>
            <div class="ui-sound-preset custom" :class="{ 'is-selected': presetId === 'custom' }">
              <strong>自定义</strong>
              <small>逐项调整后自动保存</small>
            </div>
          </div>
          <div class="ui-sound-list">
            <div v-for="action in UI_SOUND_ACTIONS" :key="action.kind" :data-sound-row="action.kind" class="ui-sound-row" :class="{ 'is-playing': playing === action.kind }">
              <div class="ui-sound-copy">
                <strong>{{ action.label }}</strong>
                <small>{{ action.hint }}</small>
              </div>
              <div v-if="glyphs" class="ui-sound-picker">
                <button type="button" :aria-label="`${action.label}上一个音效`" @click="cycleSound(action.kind, -1)">‹</button>
                <span aria-live="polite">{{ selection[action.kind] }}</span>
                <button type="button" :aria-label="`${action.label}下一个音效`" @click="cycleSound(action.kind, 1)">›</button>
              </div>
              <select v-else
                class="ui-sound-select"
                :aria-label="`${action.label}音效`"
                :value="selection[action.kind]"
                @change="choose(action.kind, ($event.target as HTMLSelectElement).value)"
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
        <footer class="ui-sound-footer" data-sound-row="">
          <button class="btn btn-quiet btn-small" type="button" @click="reset">恢复默认</button>
          <span v-if="glyphs">↑ ↓ 选行　← → 切换　{{ glyphs.a }} 确认 / 试听　{{ glyphs.b }} 返回</span>
          <span v-else>默认：tick / select / enter &amp; back / turnon</span>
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
.ui-sound-presets { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 8px; margin-top: 14px; }
.ui-sound-preset { min-width: 0; padding: 10px; border: 1px solid var(--line); border-radius: 10px; background: var(--panel-2); color: var(--text); text-align: left; cursor: pointer; transition: border-color 150ms ease, background-color 150ms ease, transform 150ms ease; }
.ui-sound-preset:hover { transform: translateY(-1px); border-color: var(--line-strong); }
.ui-sound-preset.is-selected { border-color: var(--accent); background: color-mix(in srgb, var(--accent) 12%, var(--panel-2)); }
.ui-sound-preset strong, .ui-sound-preset small { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ui-sound-preset strong { font-size: 12px; }
.ui-sound-preset small { margin-top: 4px; color: var(--muted); font-size: 10px; }
.ui-sound-preset.custom { cursor: default; }
.ui-sound-list { display: flex; flex-direction: column; gap: 9px; margin-top: 16px; }
.ui-sound-row { display: grid; align-items: center; gap: 12px; grid-template-columns: minmax(0, 1fr) minmax(160px, 220px) auto; padding: 11px 12px; border: 1px solid var(--line); border-radius: 12px; background: rgba(5, 16, 28, .28); transition: border-color 150ms ease, background-color 150ms ease; }
.ui-sound-row.is-playing { border-color: rgba(66, 223, 138, .55); background: rgba(26, 87, 64, .16); }
.ui-sound-copy { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.ui-sound-copy strong { font-size: 13px; font-weight: 620; }
.ui-sound-copy small { color: var(--muted); font-size: 11px; line-height: 1.45; }
.ui-sound-select { width: 100%; height: 32px; border: 1px solid var(--line-strong); border-radius: 8px; background: var(--panel-2); color: var(--text); padding: 0 8px; font-size: 12px; }
.ui-sound-preview { min-width: 77px; justify-content: center; white-space: nowrap; }
.ui-sound-picker { display: flex; align-items: center; justify-content: space-between; background: var(--panel-2); border-radius: 8px; font-size: 14px; }
.ui-sound-picker button { width: 38px; height: 36px; border: 0; border-radius: 8px; font-size: 24px; color: var(--text); background: transparent; cursor: pointer; }
.ui-sound-picker button:hover { background: var(--line); }
.is-controller .ui-sound-row:focus-within, .is-controller .ui-sound-preset:focus, .is-controller .ui-sound-footer button:focus { outline: 3px solid var(--accent); outline-offset: 2px; }
.is-controller .ui-sound-row { scroll-margin-block: 6px; }
.ui-sound-hint { margin-top: 14px; color: var(--faint); font-size: 11px; line-height: 1.7; }
.ui-sound-footer { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; padding: 13px 24px; border-top: 1px solid var(--line); color: var(--muted); font-size: 11px; }
.ui-sound-footer span { flex: 1; }
@media (max-width: 760px) { .ui-sound-presets { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 620px) { .ui-sound-row { grid-template-columns: 1fr auto; } .ui-sound-copy { grid-column: 1; } .ui-sound-select { grid-column: 1; } .ui-sound-preview { grid-column: 2; grid-row: 1 / span 2; } }
</style>
