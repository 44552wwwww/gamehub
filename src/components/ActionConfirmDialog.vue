<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { PlanActionResult } from '../ipc/contracts'
import {
  confirmationEntries,
  confirmationsMatch,
  isDangerAction,
  restoreActionText,
  restoreItemSizeText,
  strategyText,
  submitLabel,
  actionLabel,
} from '../state/actions'
import { formatBytes, formatDateTime } from '../utils/format'

const props = defineProps<{
  plan: PlanActionResult
  gameName: string
  busy: boolean
  waiting?: boolean
  error: string | null
  canReplan: boolean
}>()

const emit = defineEmits<{
  confirm: [confirmations: string[]]
  cancel: []
  replan: []
}>()

const checked = ref<string[]>([])
watch(
  () => props.plan.planId,
  () => {
    checked.value = []
  },
)

const label = computed(() => actionLabel(props.plan.action))
const danger = computed(() => isDangerAction(props.plan.action))
const entries = computed(() => confirmationEntries(props.plan.requiredConfirmations))
const satisfied = computed(() => confirmationsMatch(props.plan.requiredConfirmations, checked.value))
const preview = computed(() => props.plan.restorePreview)
const submitText = computed(() => (props.busy ? '正在提交…' : submitLabel(props.plan.action)))

function submit(): void {
  if (props.busy || props.waiting || props.canReplan || !satisfied.value) return
  emit('confirm', [...props.plan.requiredConfirmations])
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && !props.busy) emit('cancel')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="!busy && emit('cancel')">
      <section
        class="action-confirm"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="plan-confirm-title"
        aria-describedby="plan-confirm-desc"
        data-testid="action-confirm"
      >
        <header class="action-confirm-head">
          <div class="action-icon" :class="{ danger }" aria-hidden="true">{{ danger ? '!' : '?' }}</div>
          <div class="action-confirm-copy">
            <p class="eyebrow">{{ gameName }}</p>
            <h2 id="plan-confirm-title">{{ label }}</h2>
          </div>
        </header>

        <div class="action-confirm-scroll">
          <p v-if="plan.snapshot" class="plan-fact">
            {{ plan.bindingId ? '云端备份' : '本地快照' }} · {{ formatDateTime(plan.snapshot.createdAt) }} · {{ formatBytes(plan.snapshot.totalBytes) }} · {{ plan.snapshot.fileCount }} 个文件
          </p>
          <p v-if="plan.recovery" class="plan-fact">
            清空前副本 · {{ formatDateTime(plan.recovery.createdAt) }} · {{ formatBytes(plan.recovery.totalBytes) }} · {{ plan.recovery.fileCount }} 个文件
          </p>
          <p id="plan-confirm-desc" :class="danger ? 'danger-callout' : 'action-confirm-message'"
            :data-testid="danger ? 'clear-callout' : undefined">{{ plan.message }}</p>

          <div v-if="preview" class="restore-preview" data-testid="restore-preview">
            <h3>本地文件变化</h3>
            <div class="restore-stats">
              <span class="restore-stat is-create">新建 <strong>{{ preview.createFiles }}</strong></span>
              <span class="restore-stat is-replace">替换 <strong>{{ preview.replaceFiles }}</strong></span>
              <span class="restore-stat is-delete">删除 <strong>{{ preview.deleteFiles }}</strong></span>
              <span class="restore-stat">相同 <strong>{{ preview.unchangedFiles }}</strong></span>
            </div>
            <p class="restore-bytes">
              写入 {{ formatBytes(preview.restoreBytes) }} · 删除 {{ formatBytes(preview.deleteBytes) }}
            </p>
            <p class="restore-strategy">{{ strategyText(preview.defaultStrategy) }}</p>
            <ul v-if="preview.items.length" class="restore-items">
              <li
                v-for="item in preview.items"
                :key="`${item.rootId}:${item.path}:${item.index}`"
                class="restore-item"
                :class="`is-${item.action.toLowerCase()}`"
                data-testid="restore-item"
              >
                <span class="restore-op">{{ restoreActionText(item.action) }}</span>
                <div class="restore-item-copy">
                  <strong>{{ item.path }}</strong>
                  <span class="restore-path">{{ item.target }}</span>
                  <span v-if="restoreItemSizeText(item)" class="restore-size">{{ restoreItemSizeText(item) }}</span>
                </div>
              </li>
            </ul>
            <p v-else-if="!preview.createFiles && !preview.replaceFiles && !preview.deleteFiles" class="muted">本地存档与此版本相同</p>
          </div>

          <fieldset v-if="entries.length" class="confirm-checks">
            <label v-for="entry in entries" :key="entry.key" class="confirm-check">
              <input v-model="checked" type="checkbox" :value="entry.key" :data-confirmation="entry.key" />
              <strong>{{ entry.label }}</strong>
            </label>
          </fieldset>

          <div v-if="error" class="form-error action-confirm-error" role="alert">
            <span aria-hidden="true">!</span>
            <p>{{ error }}</p>
          </div>
        </div>

        <div class="action-dialog-actions">
          <button v-if="canReplan" class="btn btn-quiet-bordered" type="button" :disabled="busy || waiting" @click="emit('replan')">
            重新预检
          </button>
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('cancel')">取消</button>
          <button
            class="btn"
            :class="danger ? 'btn-danger' : 'btn-primary'"
            type="button"
            :disabled="busy || waiting || canReplan || !satisfied"
            :title="satisfied ? '' : '请先勾选全部确认项'"
            data-testid="confirm-action"
            @click="submit"
          >
            {{ submitText }}
          </button>
        </div>
      </section>
    </div>
  </Teleport>
</template>
