<script setup lang="ts">
import { onMounted, onBeforeUnmount, ref } from 'vue'
import type { SuggestedRoot } from '../ipc/contracts'
import UiIcon from './UiIcon.vue'

const props = defineProps<{
  gameName: string
  programPath: string
  candidates: SuggestedRoot[]
  busy?: boolean
  controller?: boolean
  error?: string | null
}>()
const emit = defineEmits<{ confirm: [roots: SuggestedRoot[]]; skip: [] }>()
const checked = ref<boolean[]>(props.candidates.map((_, index) => index === 0))
const dialog = ref<HTMLElement | null>(null)
const previousFocus = document.activeElement

function handleAction(action: string): void {
  if (!props.controller || props.busy || !dialog.value) return
  if (action === 'back') return emit('skip')
  const controls = Array.from(dialog.value.querySelectorAll<HTMLElement>('input:enabled, footer button:enabled'))
  const index = controls.findIndex(control => document.activeElement === control)
  if (action === 'activate' && index >= 0) controls[index]?.click()
  else if (['up', 'down', 'left', 'right', 'activate'].includes(action)) {
    const step = action === 'up' || action === 'left' ? -1 : 1
    const next = index < 0 ? 0 : (index + step + controls.length) % controls.length
    controls[next]?.focus()
  }
}

defineExpose({ handleAction })
onMounted(() => { if (props.controller) handleAction('down') })
onBeforeUnmount(() => {
  if (props.controller && previousFocus instanceof HTMLElement) previousFocus.focus({ preventScroll: true })
})

function confirm(): void {
  const roots = props.candidates.filter((_, index) => checked.value[index])
  if (roots.length) emit('confirm', roots)
}
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="!busy && emit('skip')">
      <section ref="dialog" class="missing-save-dialog" role="dialog" aria-modal="true" aria-labelledby="missing-save-title">
        <header class="editor-head">
          <div>
            <p class="eyebrow">首次退出 · 还没有存档位置</p>
            <h2 id="missing-save-title"><UiIcon name="saved" /> {{ gameName }} 的存档还没配置</h2>
          </div>
          <button class="icon-button" type="button" aria-label="暂时跳过" :disabled="busy" @click="emit('skip')">×</button>
        </header>
        <div class="missing-save-body">
          <p class="missing-save-intro">游戏已经退出。我们重新按规则和名称线索找过，只列出下面这些候选。模糊匹配不会自动绑定，只有你确认后才会保存为存档位置并备份本次进度。</p>
          <p class="missing-save-program"><span>程序</span>{{ programPath }}</p>
          <div v-if="candidates.length" class="missing-save-candidates">
            <label v-for="(candidate, index) in candidates" :key="candidate.path" class="missing-save-candidate">
              <input v-model="checked[index]" type="checkbox" :disabled="busy" />
              <span class="missing-save-candidate-kind">{{ candidate.kind === 'DIRECTORY' ? '目录' : '文件' }}</span>
              <span class="missing-save-candidate-path">{{ candidate.path }}</span>
            </label>
          </div>
          <p v-else class="missing-save-empty">这次没有找到可信的候选。你可以在桌面游戏卡片的编辑窗口里手动添加存档目录或文件，或暂时跳过。</p>
          <p v-if="error" class="missing-save-error" role="alert">{{ error }}</p>
        </div>
        <footer class="missing-save-footer">
          <button type="button" class="btn btn-quiet" :disabled="busy" @click="emit('skip')">暂时跳过</button>
          <button type="button" class="btn btn-primary" :disabled="busy || !checked.some(Boolean)" @click="confirm">
            <UiIcon name="saved" />{{ busy ? '正在保存并备份…' : '确认并备份本次进度' }}
          </button>
        </footer>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.missing-save-dialog { width: min(660px, 94vw); max-height: 88vh; overflow: hidden; display: flex; flex-direction: column; border: 1px solid var(--line-strong); border-radius: 18px; background: var(--panel); color: var(--text); box-shadow: var(--shadow); }
.missing-save-dialog h2 { display: flex; align-items: center; gap: 8px; font-size: 19px; }
.missing-save-body { overflow: auto; padding: 18px 24px 14px; }
.missing-save-intro { color: var(--muted); font-size: 12px; line-height: 1.8; }
.missing-save-program { margin-top: 12px; display: flex; gap: 8px; align-items: baseline; color: var(--faint); font-size: 11px; word-break: break-all; }
.missing-save-program span { flex: 0 0 auto; padding: 2px 6px; border: 1px solid var(--line); border-radius: 5px; }
.missing-save-candidates { display: flex; flex-direction: column; gap: 8px; margin-top: 15px; }
.missing-save-candidate { display: grid; grid-template-columns: auto auto minmax(0, 1fr); gap: 8px; align-items: baseline; padding: 10px 11px; border: 1px solid var(--line); border-radius: 10px; background: rgba(5, 16, 28, .28); cursor: pointer; }
.missing-save-candidate:has(input:checked) { border-color: rgba(66, 223, 138, .5); background: rgba(26, 87, 64, .16); }
.missing-save-candidate input { accent-color: var(--green); }
.missing-save-candidate:focus-within, .missing-save-footer button:focus { outline: 2px solid var(--text); outline-offset: 2px; }
.missing-save-candidate-kind { color: var(--muted); font-size: 11px; }
.missing-save-candidate-path { font-size: 12px; line-height: 1.5; word-break: break-all; }
.missing-save-empty { margin-top: 16px; padding: 12px; border: 1px dashed var(--line-strong); border-radius: 10px; color: var(--muted); font-size: 12px; line-height: 1.7; }
.missing-save-error { margin-top: 12px; color: var(--red); font-size: 12px; line-height: 1.6; }
.missing-save-footer { display: flex; justify-content: flex-end; gap: 10px; padding: 13px 24px; border-top: 1px solid var(--line); }
</style>
