<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import type { PlanActionResult } from '../ipc/contracts'
import {
  actionLabel,
  confirmationEntries,
  confirmationsMatch,
  isDangerAction,
  submitLabel,
} from '../state/actions'
import { formatBytes } from '../utils/format'

const props = defineProps<{
  plan: PlanActionResult
  gameName: string
  busy: boolean
  error: string | null
  canReplan: boolean
  glyphs: { a: string; b: string; x: string; y: string }
}>()

const emit = defineEmits<{
  confirm: [confirmations: string[]]
  cancel: []
  replan: []
  feedback: [kind: 'move' | 'confirm' | 'back']
}>()

const checked = ref<string[]>([])
const focus = ref(0)

const entries = computed(() => confirmationEntries(props.plan.requiredConfirmations))
const satisfied = computed(() => confirmationsMatch(props.plan.requiredConfirmations, checked.value))
const label = computed(() => actionLabel(props.plan.action))
const danger = computed(() => isDangerAction(props.plan.action))
const preview = computed(() => props.plan.restorePreview)

interface Choice {
  key: string
  label: string
  disabled?: boolean
  run: () => void
  toggle?: string
  checked?: boolean
}

const choices = computed<Choice[]>(() => {
  const list: Choice[] = entries.value.map((entry) => ({
    key: entry.key,
    label: entry.label,
    toggle: entry.key,
    checked: checked.value.includes(entry.key),
    run: () => {
      checked.value = checked.value.includes(entry.key)
        ? checked.value.filter((key) => key !== entry.key)
        : [...checked.value, entry.key]
    },
  }))
  list.push({ key: 'cancel', label: '取消', run: () => emit('cancel') })
  if (props.canReplan) list.push({ key: 'replan', label: '重新预检', disabled: props.busy, run: () => emit('replan') })
  list.push({
    key: 'confirm',
    label: props.busy ? '正在提交…' : submitLabel(props.plan.action),
    disabled: props.busy || !satisfied.value,
    run: () => emit('confirm', [...props.plan.requiredConfirmations]),
  })
  return list
})

const focused = computed(() => choices.value[focus.value] ?? null)

watch(
  () => props.plan.planId,
  () => {
    checked.value = []
    focus.value = 0
  },
)

watch(
  () => choices.value.length,
  (length) => {
    if (focus.value >= length) focus.value = Math.max(0, length - 1)
  },
)

function moveFocus(index: number): void {
  if (!choices.value.length) return
  focus.value = (index + choices.value.length) % choices.value.length
  emit('feedback', 'move')
  nextTick(() => {
    document.querySelector(`[data-bp-confirm-choice="${focus.value}"]`)?.scrollIntoView({ block: 'nearest' })
  })
}

function activate(index = focus.value): void {
  const choice = choices.value[index]
  if (!choice || choice.disabled) return
  emit('feedback', 'confirm')
  choice.run()
}

function handleAction(action: string): void {
  if (action === 'up') moveFocus(focus.value - 1)
  else if (action === 'down') moveFocus(focus.value + 1)
  else if (action === 'activate') activate()
  else if (action === 'back' && !props.busy) emit('cancel')
}

defineExpose({ handleAction })
</script>

<template>
  <div class="bp-confirm-backdrop" role="presentation">
    <section class="bp-confirm" role="alertdialog" aria-modal="true" aria-labelledby="bp-confirm-title">
      <div class="bp-confirm-top">
        <span class="bp-confirm-mark" :class="{ 'is-danger': danger }" aria-hidden="true">{{ danger ? '!' : '✓' }}</span>
        <div>
          <p class="bp-confirm-eyebrow">{{ label }}</p>
          <h2 id="bp-confirm-title">{{ label }} · {{ gameName }}</h2>
        </div>
      </div>

      <p class="bp-confirm-message">{{ plan.message }}</p>

      <div v-if="preview" class="bp-confirm-preview">
        <span>新建 <strong>{{ preview.createFiles }}</strong></span>
        <span>替换 <strong>{{ preview.replaceFiles }}</strong></span>
        <span>删除 <strong>{{ preview.deleteFiles }}</strong></span>
        <span>相同 <strong>{{ preview.unchangedFiles }}</strong></span>
        <small>将写入 {{ formatBytes(preview.restoreBytes) }} · 将删除 {{ formatBytes(preview.deleteBytes) }}</small>
      </div>

      <div class="bp-confirm-choices">
        <button
          v-for="(choice, index) in choices"
          :key="choice.key"
          :data-bp-confirm-choice="index"
          class="bp-confirm-choice"
          :class="{
            'is-focused': index === focus,
            'is-toggle': Boolean(choice.toggle),
            'is-checked': choice.checked,
            'is-danger': choice.key === 'confirm' && danger,
            'is-disabled': choice.disabled,
          }"
          type="button"
          :disabled="choice.disabled"
          @mouseenter="focus = index"
          @click="activate(index)"
        >
          <span v-if="choice.toggle" class="bp-confirm-check" aria-hidden="true">{{ choice.checked ? '✓' : '' }}</span>
          <span>{{ choice.label }}</span>
        </button>
      </div>

      <div v-if="error" class="bp-confirm-error" role="alert">{{ error }}</div>
      <footer class="bp-confirm-hints">
        <span><i class="bp-mini-key">↑↓</i> 选择</span>
        <span><i class="bp-mini-key bp-mini-a">{{ glyphs.a }}</i> 确认 / 勾选</span>
        <span><i class="bp-mini-key bp-mini-b">{{ glyphs.b }}</i> 取消</span>
      </footer>
    </section>
  </div>
</template>

<style scoped>
.bp-confirm-backdrop { position: absolute; z-index: 8; inset: 0; display: grid; place-items: center; padding: 28px; background: rgba(2, 8, 17, 0.78); backdrop-filter: blur(12px); }
.bp-confirm { width: min(720px, 100%); max-height: calc(100vh - 56px); overflow-y: auto; padding: 28px 30px 22px; border: 1px solid rgba(148, 193, 245, 0.24); border-radius: 24px; background: linear-gradient(155deg, #102844, #081628 68%); box-shadow: 0 30px 90px rgba(0, 0, 0, 0.45); color: #edf6ff; }
.bp-confirm-top { display: flex; align-items: center; gap: 14px; }
.bp-confirm-mark { display: grid; width: 44px; height: 44px; flex: 0 0 44px; place-items: center; border: 1px solid rgba(114, 237, 190, 0.38); border-radius: 14px; background: rgba(65, 192, 147, 0.12); color: #8df0cb; font-size: 22px; font-weight: 700; }
.bp-confirm-mark.is-danger { border-color: rgba(255, 155, 160, 0.38); background: rgba(170, 68, 78, 0.15); color: #ffb0b5; }
.bp-confirm-eyebrow { margin: 0 0 2px; color: #73dfb8; font-size: 10px; font-weight: 700; letter-spacing: 0.19em; }
.bp-confirm h2 { margin: 0; font-size: 25px; letter-spacing: -0.035em; }
.bp-confirm-message { margin: 18px 0 0; color: #a7bfdc; font-size: 13px; line-height: 1.75; }
.bp-confirm-preview { display: grid; grid-template-columns: repeat(4, 1fr); gap: 7px; margin-top: 16px; padding: 13px; border: 1px solid rgba(131, 180, 235, 0.15); border-radius: 13px; background: rgba(4, 17, 33, 0.36); color: #8eaacb; font-size: 11px; }
.bp-confirm-preview span { display: flex; flex-direction: column; gap: 4px; }
.bp-confirm-preview strong { color: #e1f2ff; font-size: 19px; font-variant-numeric: tabular-nums; }
.bp-confirm-preview small { grid-column: 1 / -1; color: #7f9bbd; }
.bp-confirm-choices { display: flex; flex-direction: column; gap: 8px; margin-top: 18px; }
.bp-confirm-choice { display: flex; align-items: center; gap: 10px; width: 100%; min-height: 42px; padding: 9px 14px; border: 1px solid rgba(151, 193, 240, 0.14); border-radius: 11px; background: rgba(7, 23, 41, 0.45); color: #d5e8fe; font-size: 13px; text-align: left; cursor: pointer; }
.bp-confirm-choice.is-toggle { justify-content: flex-start; }
.bp-confirm-choice.is-focused { border-color: rgba(103, 235, 187, 0.62); background: rgba(36, 95, 85, 0.45); box-shadow: 0 0 0 1px rgba(103, 235, 187, 0.15); }
.bp-confirm-choice.is-danger.is-focused { border-color: rgba(255, 154, 161, 0.6); background: rgba(111, 42, 54, 0.45); }
.bp-confirm-choice.is-checked { border-color: rgba(112, 234, 190, 0.4); color: #e4fff2; }
.bp-confirm-choice.is-disabled { cursor: default; opacity: 0.42; }
.bp-confirm-check { display: grid; width: 20px; height: 20px; flex: 0 0 20px; place-items: center; border: 1px solid rgba(160, 205, 247, 0.35); border-radius: 6px; background: rgba(255, 255, 255, 0.04); color: #a5f5d2; font-size: 13px; font-weight: 800; }
.bp-confirm-choice.is-checked .bp-confirm-check { border-color: rgba(111, 235, 187, 0.65); background: rgba(64, 174, 138, 0.25); }
.bp-confirm-error { margin-top: 13px; padding: 10px 12px; border: 1px solid rgba(255, 146, 152, 0.28); border-radius: 10px; background: rgba(90, 27, 38, 0.35); color: #ffc1c6; font-size: 12px; line-height: 1.6; }
.bp-confirm-hints { display: flex; flex-wrap: wrap; gap: 8px 21px; margin-top: 20px; padding-top: 13px; border-top: 1px solid rgba(168, 208, 250, 0.1); color: #88a3c4; font-size: 11px; }
.bp-confirm-hints span { display: inline-flex; align-items: center; gap: 6px; }
.bp-mini-key { display: inline-grid; min-width: 22px; height: 22px; padding: 0 5px; place-items: center; border: 1px solid rgba(197, 226, 255, 0.22); border-radius: 6px; background: rgba(8, 24, 42, 0.65); color: #d4e9ff; font-size: 9px; font-style: normal; font-weight: 700; line-height: 1; }
.bp-mini-a { border-color: rgba(155, 247, 192, 0.5); background: rgba(61, 171, 116, 0.28); color: #ccffe0; }
.bp-mini-b { border-color: rgba(255, 172, 172, 0.42); background: rgba(177, 79, 91, 0.23); color: #ffd7d7; }
</style>
