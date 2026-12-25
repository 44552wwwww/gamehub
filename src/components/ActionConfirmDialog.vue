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
  if (props.busy || !satisfied.value) return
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
            <p class="eyebrow">{{ label }}</p>
            <h2 id="plan-confirm-title">{{ label }} · {{ gameName }}</h2>
          </div>
        </header>

        <div class="action-confirm-scroll">
          <p id="plan-confirm-desc" class="action-confirm-message">{{ plan.message }}</p>

          <p v-if="plan.action === 'CLEAR_LOCAL'" class="danger-callout" data-testid="clear-callout">
            <strong>会清空本地存档</strong>：清空的是已登记的本地存档文件。清空前会先生成并校验恢复副本，之后可用“撤销清空”找回；不会删除游戏程序或配图。
          </p>
          <p v-if="plan.action === 'UNDO_CLEAR'" class="plan-note">
            将用清空前的恢复副本恢复本地进度，并把状态写回 LOCAL；不会再次执行清空或恢复之外的步骤。
          </p>
          <p v-if="plan.action === 'BACKUP'" class="plan-note">
            这是本机受管快照，保存在本机应用数据目录，不是网盘备份，也不会自动上传。
          </p>
          <p v-if="plan.action === 'OFFLOAD'" class="danger-callout">
            <strong>先上传、再独立回读校验，全部通过后才会删除本地登记存档。</strong>
            任一步失败、校验不一致或源在打包后变化都会保留本地文件；不会执行卸载，也不会删除游戏程序或配图。
          </p>

          <div v-if="preview" class="restore-preview" data-testid="restore-preview">
            <h3>恢复差异与影响（后端预检）</h3>
            <div class="restore-stats">
              <span class="restore-stat is-create">新建 <strong>{{ preview.createFiles }}</strong></span>
              <span class="restore-stat is-replace">替换 <strong>{{ preview.replaceFiles }}</strong></span>
              <span class="restore-stat is-delete">仅删除 <strong>{{ preview.deleteFiles }}</strong></span>
              <span class="restore-stat">相同 <strong>{{ preview.unchangedFiles }}</strong></span>
            </div>
            <p class="restore-bytes">
              将写入 {{ formatBytes(preview.restoreBytes) }} · 将删除 {{ formatBytes(preview.deleteBytes) }} · 相同文件 {{ formatBytes(preview.unchangedBytes) }}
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
            <p v-else class="muted">快照与当前本地内容没有差异项。</p>
            <p class="restore-footnote">未出现在差异预览中的文件不会被删除；目录根按合并策略保留快照外的文件。</p>
          </div>

          <p v-if="plan.snapshot" class="plan-fact">
            所选快照：{{ formatDateTime(plan.snapshot.createdAt) }} · {{ formatBytes(plan.snapshot.totalBytes) }} · {{ plan.snapshot.fileCount }} 个文件
          </p>
          <p v-if="plan.recovery" class="plan-fact">
            恢复项：{{ formatDateTime(plan.recovery.createdAt) }} · {{ formatBytes(plan.recovery.totalBytes) }} · {{ plan.recovery.fileCount }} 个文件
          </p>

          <fieldset v-if="entries.length" class="confirm-checks">
            <legend>需要你逐项确认</legend>
            <label v-for="entry in entries" :key="entry.key" class="confirm-check">
              <input v-model="checked" type="checkbox" :value="entry.key" :data-confirmation="entry.key" />
              <span>
                <strong>{{ entry.label }}</strong>
                <small>{{ entry.hint }}</small>
              </span>
            </label>
          </fieldset>
          <p v-else class="confirm-free">此计划没有额外的强制确认项，可以直接确认。确认后由后端再次校验计划与目标。</p>

          <div v-if="error" class="form-error action-confirm-error" role="alert">
            <span aria-hidden="true">!</span>
            <p>{{ error }}</p>
          </div>
        </div>

        <div class="action-dialog-actions">
          <button v-if="canReplan" class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('replan')">
            重新预检
          </button>
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('cancel')">取消</button>
          <button
            class="btn"
            :class="danger ? 'btn-danger' : 'btn-primary'"
            type="button"
            :disabled="busy || !satisfied"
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
