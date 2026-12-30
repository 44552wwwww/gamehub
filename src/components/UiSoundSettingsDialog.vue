<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import UiIcon from './UiIcon.vue'
import GamepadDirection from './GamepadDirection.vue'
import {
  UI_SOUND_PRESETS,
  UI_SOUND_ACTIONS,
  loadUiSoundProfile,
  loadPresetSounds,
  defaultPresetSounds,
  saveUiSoundProfile,
  uiSoundOptions,
  uiSoundOption,
  type UiSoundKind,
  type UiSoundPresetId,
  type UiSoundSelection,
} from '../state/uiSounds'

const props = defineProps<{ glyphs?: { a: string; b: string; x: string } }>()
const emit = defineEmits<{ close: [] }>()
const dialog = ref<HTMLElement | null>(null)
const profile = loadUiSoundProfile()
const selection = ref<UiSoundSelection>(profile.selection)
const presetId = ref<UiSoundPresetId>(profile.presetId)
const playing = ref<UiSoundKind | null>(null)
const picker = ref<{ kind: string; index: number; trigger: HTMLButtonElement } | null>(null)
const menuStyle = ref({})
let previewAudio: HTMLAudioElement | null = null

function stopPreview(): void {
  if (previewAudio) {
    previewAudio.pause()
    previewAudio = null
  }
  playing.value = null
}

function preview(kind: UiSoundKind, id = selection.value[kind]): void {
  stopPreview()
  const url = uiSoundOption(id ?? '')?.url ?? ''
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
  selection.value = saveUiSoundProfile(presetId.value, { ...selection.value, [kind]: id })
  preview(kind)
}

function cycleSound(kind: UiSoundKind, step: number): void {
  const index = uiSoundOptions.findIndex(option => option.id === selection.value[kind])
  const option = uiSoundOptions[(index + step + uiSoundOptions.length) % uiSoundOptions.length]
  if (option) choose(kind, option.id)
}

function focusControl(control?: HTMLElement | null): void {
  control?.focus({ preventScroll: true })
  control?.scrollIntoView?.({ block: 'nearest' })
}

function focusRow(row?: HTMLElement): void {
  const preferred = row?.querySelector<HTMLElement>('[aria-pressed="true"], .ui-sound-picker, .btn-primary')
  focusControl(preferred ?? row?.querySelector('button'))
}

function positionMenu(): void {
  if (!picker.value) return
  const rect = picker.value.trigger.getBoundingClientRect()
  const below = window.innerHeight - rect.bottom
  const upward = below < 264 && below < rect.top
  menuStyle.value = {
    left: `${rect.left}px`, width: `${rect.width}px`,
    maxHeight: `${Math.min(228, (upward ? rect.top : below) - 16)}px`,
    ...(upward ? { bottom: `${window.innerHeight - rect.top + 6}px` } : { top: `${rect.bottom + 6}px` }),
  }
}

function revealOption(block: ScrollLogicalPosition = 'nearest'): void {
  void nextTick(() => dialog.value?.querySelector('.sound-option.active')?.scrollIntoView?.({ block }))
}

function togglePicker(kind: string, event: MouseEvent): void {
  if (picker.value?.kind === kind) return dismissPicker()
  const trigger = event.currentTarget as HTMLButtonElement
  trigger.focus({ preventScroll: true })
  picker.value = { kind, trigger, index: uiSoundOptions.findIndex(option => option.id === selection.value[kind]) }
  positionMenu()
  revealOption('center')
}

function dismissPicker(): void {
  if (!picker.value) return
  stopPreview()
  picker.value.trigger.focus({ preventScroll: true })
  picker.value = null
}

function commitOption(index: number): void {
  const option = uiSoundOptions[index]
  if (!picker.value || !option) return
  const kind = picker.value.kind
  dismissPicker()
  if (option.id !== selection.value[kind]) choose(kind, option.id)
  else preview(kind)
}

function handleAction(action: string): void {
  if (!props.glyphs || !dialog.value) return
  const menu = picker.value
  if (menu) {
    if (action === 'back') return dismissPicker()
    if (action === 'activate') return commitOption(menu.index)
    if (['up', 'down', 'left', 'right'].includes(action)) {
      const step = action === 'up' || action === 'left' ? -1 : 1
      menu.index = (menu.index + step + uiSoundOptions.length) % uiSoundOptions.length
      preview(menu.kind, uiSoundOptions[menu.index]?.id)
      revealOption()
    }
    return
  }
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
  } else if (action === 'backup' && row.dataset.soundRow) {
    preview(row.dataset.soundRow)
  } else if (action === 'activate') {
    if (document.activeElement instanceof HTMLButtonElement) document.activeElement.click()
  }
}

defineExpose({ handleAction })

function selectPreset(id: UiSoundPresetId): void {
  stopPreview()
  if (id === presetId.value) return
  selection.value = saveUiSoundProfile(id, loadPresetSounds(id))
  presetId.value = id
}

function reset(): void {
  stopPreview()
  selection.value = saveUiSoundProfile(presetId.value, defaultPresetSounds(presetId.value))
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
  if (props.glyphs) {
    focusRow(dialog.value?.querySelector<HTMLElement>('.ui-sound-presets') ?? undefined)
    window.addEventListener('resize', positionMenu)
  }
  else window.addEventListener('keydown', onKeydown, true)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown, true)
  window.removeEventListener('resize', positionMenu)
  stopPreview()
})
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="close">
      <section ref="dialog" class="ui-sound-dialog" :class="{ 'is-controller': glyphs }" role="dialog" aria-modal="true" aria-labelledby="ui-sound-title">
        <header class="editor-head">
          <div>
            <h2 id="ui-sound-title"><UiIcon name="sound" /> 界面音效</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭音效设置" @click="close">×</button>
        </header>
        <div class="ui-sound-body" @scroll="positionMenu">
          <div class="ui-sound-presets" data-sound-row="" aria-label="音效组合">
            <button
              v-for="preset in UI_SOUND_PRESETS"
              :key="preset.id"
              :title="preset.hint"
              class="ui-sound-preset"
              :class="{ 'is-selected': presetId === preset.id }"
              type="button"
              :aria-pressed="presetId === preset.id"
              @click="selectPreset(preset.id)"
            >
              <strong>{{ preset.label }}</strong>
            </button>
            <button type="button" class="ui-sound-preset custom" :class="{ 'is-selected': presetId === 'custom' }"
              :aria-pressed="presetId === 'custom'" @click="selectPreset('custom')">
              <strong>自定义</strong>
            </button>
          </div>
          <div class="ui-sound-list">
            <div v-for="action in UI_SOUND_ACTIONS" :key="action.kind" :data-sound-row="action.kind" class="ui-sound-row" :class="{ 'is-playing': playing === action.kind }">
              <div class="ui-sound-copy">
                <strong>{{ action.label }}</strong>
                <small>{{ action.hint }}</small>
              </div>
              <button v-if="glyphs" class="ui-sound-picker" type="button" role="combobox" aria-haspopup="listbox"
                :aria-label="`${action.label}音效`" :aria-expanded="picker?.kind === action.kind"
                :aria-controls="picker?.kind === action.kind ? 'sound-options' : undefined"
                :aria-activedescendant="picker?.kind === action.kind ? `sound-option-${picker.index}` : undefined"
                @click="togglePicker(action.kind, $event)">
                <span aria-live="polite">{{ uiSoundOption(selection[action.kind] ?? '')?.name }}</span>
                <UiIcon name="chevron" />
              </button>
              <select v-else
                class="ui-sound-select"
                :aria-label="`${action.label}音效`"
                :value="selection[action.kind]"
                @change="choose(action.kind, ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="option in uiSoundOptions" :key="option.id" :value="option.id">{{ option.name }}</option>
              </select>
              <button class="btn btn-secondary btn-small ui-sound-preview" type="button" :disabled="selection[action.kind] === 'none'" @click="preview(action.kind)">
                <kbd v-if="glyphs" aria-hidden="true">{{ glyphs.x }}</kbd><UiIcon v-else name="play" />{{ playing === action.kind ? '播放中' : '试听' }}
              </button>
            </div>
          </div>
        </div>
        <div v-if="picker" class="sound-menu-layer" @mousedown.self.prevent="dismissPicker">
          <div id="sound-options" role="listbox" aria-label="选择音效" :style="menuStyle" @mousedown.prevent>
            <div v-for="(option, index) in uiSoundOptions" :key="option.id" :id="`sound-option-${index}`"
              role="option" class="sound-option" :class="{ active: picker.index === index }"
              :aria-selected="option.id === selection[picker.kind]" @click="commitOption(index)">
              {{ option.name }}<span v-if="option.id === selection[picker.kind]" aria-hidden="true">✓</span>
            </div>
          </div>
        </div>
        <footer class="ui-sound-footer" data-sound-row="">
          <button class="btn btn-quiet btn-small" type="button" @click="reset">恢复默认</button>
          <div v-if="glyphs" class="sound-controls">
            <span><GamepadDirection direction="vertical" />{{ picker ? '试听' : '移动' }}</span>
            <span v-if="!picker"><GamepadDirection direction="horizontal" />快切试听</span>
            <span><kbd>{{ glyphs.a }}</kbd>{{ picker ? '选用' : '选择' }}</span>
            <span><kbd>{{ glyphs.b }}</kbd>{{ picker ? '取消' : '返回' }}</span>
          </div>
          <span v-else>修改即时保存</span>
          <button class="btn btn-primary btn-small" type="button" @click="close">完成</button>
        </footer>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.ui-sound-dialog { --accent: var(--green); width: min(800px, 94vw); max-height: 94vh; overflow: hidden; display: flex; flex-direction: column; border: 1px solid var(--line-strong); border-radius: 18px; background: var(--panel); color: var(--text); box-shadow: var(--shadow); }
.ui-sound-dialog h2 { display: flex; align-items: center; gap: 8px; font-size: 20px; }
.ui-sound-body { min-height: 0; overflow: auto; padding: 10px 24px 8px; }
.ui-sound-presets { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 8px; margin-top: 10px; }
.ui-sound-preset { min-width: 0; padding: 10px 4px; border: 1px solid var(--line); border-radius: 10px; background: var(--panel); color: var(--text); cursor: pointer; transition: border-color 150ms ease, transform 150ms ease; }
.ui-sound-preset:hover { transform: translateY(-1px); border-color: var(--line-strong); }
.ui-sound-preset.is-selected { border-color: var(--accent); box-shadow: inset 0 0 0 1px var(--accent); }
.ui-sound-preset.is-selected strong::after { content: ' ✓'; color: var(--accent); }
.ui-sound-preset strong { font-size: 13px; }
.ui-sound-list { display: flex; flex-direction: column; gap: 5px; margin-top: 12px; }
.ui-sound-row { display: grid; align-items: center; gap: 12px; grid-template-columns: minmax(0, 1fr) minmax(160px, 220px) auto; padding: 5px 12px; border: 1px solid var(--line); border-radius: 12px; background: var(--panel); transition: border-color 150ms ease; }
.ui-sound-row.is-playing .ui-sound-preview { border-color: var(--accent); color: var(--accent); }
.ui-sound-copy { display: flex; align-items: baseline; flex-wrap: wrap; gap: 2px 14px; min-width: 0; }
.ui-sound-copy strong { font-size: 13px; font-weight: 620; }
.ui-sound-copy small { color: var(--muted); font-size: 11px; line-height: 1.45; }
.ui-sound-select { width: 100%; height: 32px; border: 1px solid var(--line-strong); border-radius: 8px; background: var(--panel-2); color: var(--text); padding: 0 8px; font-size: 12px; }
.ui-sound-preview { min-width: 77px; justify-content: center; white-space: nowrap; }
.ui-sound-picker { display: flex; align-items: center; justify-content: space-between; padding: 0 12px; background: var(--panel-2); border: 1px solid var(--line-strong); border-radius: 8px; font-size: 14px; color: var(--text); cursor: pointer; height: 36px; }
.ui-sound-picker svg { transform: rotate(90deg); }
.ui-sound-picker:hover, .ui-sound-picker[aria-expanded=true] { border-color: var(--accent); }
.sound-menu-layer { position: fixed; inset: 0; z-index: 2; }
#sound-options { position: absolute; background: var(--panel); border: 1px solid var(--line-strong); border-radius: 12px; padding: 5px; overflow: auto; overscroll-behavior: contain; box-shadow: 0 12px 36px #0005; }
.sound-option { display: flex; align-items: center; height: 36px; justify-content: space-between; padding: 0 10px; border-radius: 7px; font-size: 14px; cursor: pointer; }
.sound-option:hover { text-decoration: underline; text-underline-offset: 3px; }
.sound-option.active { box-shadow: inset 0 0 0 2px var(--accent); }
.is-controller .ui-sound-row:focus-within { border-color: var(--accent); box-shadow: inset 0 0 0 1px var(--accent); }
.is-controller .ui-sound-preset:focus, .is-controller .ui-sound-footer button:focus { outline: 2px solid var(--accent); outline-offset: 2px; }
.is-controller .ui-sound-row { scroll-margin-block: 6px; }
.is-controller .ui-sound-preset strong, .is-controller .ui-sound-copy strong { font-size: 14px; }
.is-controller .ui-sound-copy small, .is-controller .ui-sound-footer { font-size: 12px; }
.ui-sound-footer { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; padding: 13px 24px; border-top: 1px solid var(--line); color: var(--muted); font-size: 11px; }
.ui-sound-footer > span, .sound-controls { flex: 1; }
.sound-controls { display: flex; justify-content: center; flex-wrap: wrap; gap: 6px 18px; color: var(--text); }
.sound-controls > span { display: inline-flex; align-items: center; gap: 6px; white-space: nowrap; }
.sound-controls kbd, .ui-sound-preview kbd { display: inline-grid; place-items: center; width: 20px; height: 20px; border-radius: 50%; font: inherit; font-weight: 700; background: var(--text); color: var(--panel); }
.sound-controls :deep(.gamepad-direction) { width: 24px; height: 24px; }
@media (max-width: 780px) { .ui-sound-presets { grid-template-columns: repeat(3, minmax(0, 1fr)); } }
@media (max-width: 620px) { .ui-sound-row { grid-template-columns: 1fr auto; } .ui-sound-copy { grid-column: 1; } .ui-sound-select { grid-column: 1; } .ui-sound-preview { grid-column: 2; grid-row: 1 / span 2; } }
</style>
