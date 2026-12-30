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
import { formatBytes, formatDateTime } from '../utils/format'

const props = defineProps<{
  plan: PlanActionResult
  gameName: string
  busy: boolean
  waiting?: boolean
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
const target = computed(() => props.plan.snapshot ?? props.plan.recovery)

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
  list.push({ key: 'cancel', label: '取消', disabled: props.busy, run: () => emit('cancel') })
  if (props.canReplan) list.push({ key: 'replan', label: '重新预检', disabled: props.busy || props.waiting, run: () => emit('replan') })
  list.push({
    key: 'confirm',
    label: props.busy ? '正在提交…' : submitLabel(props.plan.action),
    disabled: props.busy || props.waiting || props.canReplan || !satisfied.value,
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
    document.querySelector(`[data-bp-confirm-choice="${focus.value}"]`)?.scrollIntoView?.({ block: 'nearest' })
  })
}

function activate(index = focus.value): void {
  const choice = choices.value[index]
  if (!choice || choice.disabled) return
  emit('feedback', choice.key === 'cancel' ? 'back' : 'confirm')
  choice.run()
}

function handleAction(action: string): void {
  if (action === 'up') moveFocus(focus.value - 1)
  else if (action === 'down') moveFocus(focus.value + 1)
  else if (action === 'activate') activate()
  else if (action === 'back') activate(choices.value.findIndex(choice => choice.key === 'cancel'))
}

defineExpose({ handleAction })
</script>

<template>
  <div class="bp-confirm-backdrop" role="presentation">
    <section class="bp-confirm" role="alertdialog" aria-modal="true" aria-labelledby="bp-confirm-title">
      <div class="bp-confirm-top">
        <span class="bp-confirm-mark" :class="{ 'is-danger': danger }" aria-hidden="true">{{ danger ? '!' : '?' }}</span>
        <div>
          <p class="bp-confirm-eyebrow">{{ gameName }}</p>
          <h2 id="bp-confirm-title">{{ label }}</h2>
        </div>
      </div>

      <p v-if="target" class="bp-target">
        {{ plan.recovery ? '清空前副本' : plan.bindingId ? '云端备份' : '本地快照' }} · {{ formatDateTime(target.createdAt) }}
        · {{ formatBytes(target.totalBytes) }} · {{ target.fileCount }} 个文件
      </p>
      <p class="bp-confirm-message">{{ plan.message }}</p>

      <div v-if="preview" class="bp-confirm-preview">
        <span>新建 <strong class="bp-count-create">{{ preview.createFiles }}</strong></span>
        <span>替换 <strong>{{ preview.replaceFiles }}</strong></span>
        <span>删除 <strong class="bp-count-delete">{{ preview.deleteFiles }}</strong></span>
        <span>相同 <strong>{{ preview.unchangedFiles }}</strong></span>
        <small>写入 {{ formatBytes(preview.restoreBytes) }} · 删除 {{ formatBytes(preview.deleteBytes) }}</small>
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
          @pointermove="($event.movementX || $event.movementY) && (focus = index)"
          @click="activate(index)"
        >
          <span v-if="choice.toggle" class="bp-confirm-check" aria-hidden="true">{{ choice.checked ? '✓' : '' }}</span>
          <span>{{ choice.label }}</span>
          <i v-if="!choice.disabled && (choice.key === 'cancel' || index === focus)" class="bp-mini-key" aria-hidden="true">{{ choice.key === 'cancel' ? glyphs.b : glyphs.a }}</i>
        </button>
      </div>

      <div v-if="error" class="bp-confirm-error" role="alert">{{ error }}</div>
    </section>
  </div>
</template>

<style scoped>
.bp-target { margin-top: 1em; color: var(--mint); font-size: calc(17 * var(--tv)); }
.bp-confirm-backdrop { position: absolute; z-index: 8; inset: 0; display: grid; place-items: center; padding: calc(28 * var(--tv)); background: rgba(2, 8, 17, 0.78); backdrop-filter: blur(calc(12 * var(--tv))); }
.bp-confirm { width: min(calc(720 * var(--tv)), 100%); max-height: calc(100vh - 56 * var(--tv)); overflow-y: auto; padding: calc(28 * var(--tv)) calc(30 * var(--tv)) calc(22 * var(--tv)); border: 1px solid rgba(148, 193, 245, 0.24); border-radius: calc(24 * var(--tv)); background: #101a28; box-shadow: 0 calc(30 * var(--tv)) calc(90 * var(--tv)) rgba(0, 0, 0, 0.45); color: #edf6ff; }
.bp-confirm-top { display: flex; align-items: center; gap: calc(14 * var(--tv)); }
.bp-confirm-mark { display: grid; width: calc(44 * var(--tv)); height: calc(44 * var(--tv)); flex: 0 0 calc(44 * var(--tv)); place-items: center; border: 1px solid rgba(114, 237, 190, 0.38); border-radius: calc(14 * var(--tv)); background: rgba(65, 192, 147, 0.12); color: #8df0cb; font-size: calc(22 * var(--tv)); font-weight: 700; }
.bp-confirm-mark.is-danger { border-color: rgba(255, 155, 160, 0.38); background: rgba(170, 68, 78, 0.15); color: #ffb0b5; }
.bp-confirm-eyebrow { margin: 0 0 2px; color: #73dfb8; font-size: calc(14 * var(--tv)); overflow-wrap: anywhere; font-weight: 700; letter-spacing: 0.19em; }
.bp-confirm h2 { margin: 0; font-size: calc(25 * var(--tv)); letter-spacing: -0.035em; }
.bp-confirm-message { margin: calc(18 * var(--tv)) 0 0; color: #c5d5e4; font-size: calc(16 * var(--tv)); overflow-wrap: anywhere; line-height: 1.75; }
.bp-confirm-preview { display: grid; grid-template-columns: repeat(4, 1fr); gap: calc(7 * var(--tv)); margin-top: calc(16 * var(--tv)); padding: calc(13 * var(--tv)); border: 1px solid rgba(131, 180, 235, 0.15); border-radius: calc(13 * var(--tv)); background: rgba(4, 17, 33, 0.36); color: #8eaacb; font-size: calc(15 * var(--tv)); }
.bp-confirm-preview span { display: flex; flex-direction: column; gap: calc(4 * var(--tv)); }
.bp-confirm-preview strong { color: #e1f2ff; font-size: calc(19 * var(--tv)); font-variant-numeric: tabular-nums; }
.bp-confirm-preview small { grid-column: 1 / -1; color: #b4c7d5; font-size: .95em; }
.bp-confirm-choices { display: flex; flex-direction: column; gap: calc(8 * var(--tv)); margin-top: calc(18 * var(--tv)); }
.bp-confirm-choice { display: flex; align-items: center; gap: calc(10 * var(--tv)); width: 100%; min-height: calc(42 * var(--tv)); padding: calc(9 * var(--tv)) calc(14 * var(--tv)); border: 1px solid rgba(151, 193, 240, 0.14); border-radius: calc(11 * var(--tv)); background: rgba(7, 23, 41, 0.45); color: #d5e8fe; font-size: calc(16 * var(--tv)); text-align: left; cursor: pointer; }
.bp-confirm-choice.is-toggle { justify-content: flex-start; }
.bp-confirm-choice.is-focused { border-color: rgba(103, 235, 187, 0.62); background: rgba(36, 95, 85, 0.45); box-shadow: 0 0 0 1px rgba(103, 235, 187, 0.15); }
.bp-confirm-choice.is-danger.is-focused { border-color: rgba(255, 154, 161, 0.6); background: rgba(111, 42, 54, 0.45); }
.bp-confirm-choice.is-checked { border-color: rgba(112, 234, 190, 0.4); color: #e4fff2; }
.bp-confirm-choice.is-disabled { cursor: default; opacity: 0.42; }
.bp-confirm-check { display: grid; width: calc(20 * var(--tv)); height: calc(20 * var(--tv)); flex: 0 0 calc(20 * var(--tv)); place-items: center; border: 1px solid rgba(160, 205, 247, 0.35); border-radius: calc(6 * var(--tv)); background: rgba(255, 255, 255, 0.04); color: #a5f5d2; font-size: calc(13 * var(--tv)); font-weight: 800; }
.bp-confirm-choice.is-checked .bp-confirm-check { border-color: rgba(111, 235, 187, 0.65); background: rgba(64, 174, 138, 0.25); }
.bp-confirm-error { margin-top: calc(13 * var(--tv)); padding: calc(10 * var(--tv)) calc(12 * var(--tv)); border: 1px solid rgba(255, 146, 152, 0.28); border-radius: calc(10 * var(--tv)); background: rgba(90, 27, 38, 0.35); color: #ffc1c6; font-size: calc(12 * var(--tv)); line-height: 1.6; }
.bp-confirm-choice:focus { outline: none; }
.bp-mini-key { margin-left: auto; display: inline-grid; min-width: 1.9em; height: 1.9em; place-items: center; border-radius: 50%; background: #f3f7fa; color: #10151a; font-size: .88em; font-style: normal; font-weight: 700; }
.bp-confirm-preview .bp-count-create { color: var(--mint); }
.bp-confirm-preview .bp-count-delete { color: #ffafb4; }
</style>
