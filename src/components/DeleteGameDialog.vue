<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { GameDetail, PlanActionResult, TaskView } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import { submitPlan, pendingReceipts } from '../state/submission'
import { actionErrorInfo, confirmationEntries, confirmationsMatch, shouldReplanAfterError } from '../state/actions'
import { formatBytes } from '../utils/format'

const props = defineProps<{ game: GameDetail }>()
const emit = defineEmits<{ close: []; started: [task: TaskView] }>()

const mode = ref<'OFFICIAL' | 'PORTABLE'>('PORTABLE')
const installDirectory = ref('')
const uninstallerPath = ref('')
const plan = ref<PlanActionResult | null>(null)
const preview = computed(() => plan.value?.deletePreview ?? null)
const extraWarnings = computed(() => preview.value?.warnings.filter(warning =>
  !['NO_CONFIRMED_CLOUD_BACKUP', 'LOCAL_BACKUPS_AND_CLOUD_INDEX_RETAINED', 'OFFICIAL_UNINSTALLER_HANDLES_INSTALL_FILES'].includes(warning.code),
) ?? [])
const checked = ref<string[]>([])
const picking = ref(false)
const planning = ref(false)
const starting = ref(false)
const error = ref<string | null>(null)
const busy = computed(() => picking.value || planning.value || starting.value)
const entries = computed(() => confirmationEntries(plan.value?.requiredConfirmations ?? []))
const satisfied = computed(() => Boolean(plan.value) && confirmationsMatch(plan.value?.requiredConfirmations ?? [], checked.value))
const canGenerate = computed(() => {
  if (busy.value) return false
  return mode.value === 'OFFICIAL' ? uninstallerPath.value.trim().length > 0 : installDirectory.value.trim().length > 0
})

function clearPlan(): void {
  plan.value = null
  checked.value = []
  error.value = null
}

function setMode(next: 'OFFICIAL' | 'PORTABLE'): void {
  if (busy.value || mode.value === next) return
  mode.value = next
  clearPlan()
}

watch([installDirectory, uninstallerPath], () => {
  if (!planning.value) clearPlan()
})

async function pick(kind: 'UNINSTALLER' | 'INSTALL_DIRECTORY'): Promise<void> {
  if (busy.value) return
  picking.value = true
  error.value = null
  try {
    const result = await ipc.pickDeleteTarget({ kind })
    if (result.path) {
      if (kind === 'UNINSTALLER') uninstallerPath.value = result.path
      else installDirectory.value = result.path
      plan.value = null
      checked.value = []
    }
  } catch (cause) {
    error.value = `选择路径失败：${ipc.errorText(cause)}`
  } finally {
    picking.value = false
  }
}

async function generatePreview(): Promise<void> {
  if (!canGenerate.value || busy.value) return
  planning.value = true
  error.value = null
  plan.value = null
  checked.value = []
  try {
    const options =
      mode.value === 'OFFICIAL'
        ? { mode: 'OFFICIAL', uninstallerPath: uninstallerPath.value.trim() }
        : { mode: 'PORTABLE', installDirectory: installDirectory.value.trim() }
    plan.value = await ipc.planAction({
      gameId: props.game.gameId,
      action: 'DELETE_GAME',
      options,
    })
  } catch (cause) {
    error.value = actionErrorInfo(cause).message
  } finally {
    planning.value = false
  }
}

async function confirmDelete(): Promise<void> {
  const current = plan.value
  if (!current || busy.value || !satisfied.value) return
  starting.value = true
  error.value = null
  try {
    const task = await submitPlan(props.game.gameId, current.planId, [...current.requiredConfirmations])
    emit('started', task)
    emit('close')
  } catch (cause) {
    if (pendingReceipts().some(receipt => receipt.gameId === props.game.gameId)) {
      emit('close')
      return
    }
    const info = actionErrorInfo(cause)
    error.value = info.message
    if (shouldReplanAfterError(info)) {
      plan.value = null
      checked.value = []
    }
  } finally {
    starting.value = false
  }
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && !busy.value) emit('close')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="!busy && emit('close')">
      <section
        class="delete-game-dialog"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="delete-game-title"
        data-testid="delete-game-dialog"
      >
        <header class="editor-head">
          <div>
            <p class="eyebrow">永久删除</p>
            <h2 id="delete-game-title">删除游戏 · {{ game.name }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭删除游戏" :disabled="busy" @click="emit('close')">×</button>
        </header>

        <div class="delete-game-scroll">
          <p class="delete-game-lead">将删除<strong>游戏本体、本地登记的存档文件、游戏卡片及其配图。</strong></p>
          <p class="delete-game-keep">保留云端备份、本地快照和清空前副本。只想隐藏游戏？请用“移出列表”。</p>

          <fieldset class="delete-mode-picker" :disabled="busy">
            <legend>选择删除方式</legend>
            <label class="delete-mode-option" :class="{ selected: mode === 'PORTABLE' }">
              <input type="radio" name="delete-game-mode" value="PORTABLE" :checked="mode === 'PORTABLE'" data-testid="delete-mode-portable" @change="setMode('PORTABLE')" />
              <span>
                <strong>免安装游戏</strong>
                <small>只选这款游戏的专属目录，勿选共享目录。</small>
              </span>
            </label>
            <label class="delete-mode-option" :class="{ selected: mode === 'OFFICIAL' }">
              <input type="radio" name="delete-game-mode" value="OFFICIAL" :checked="mode === 'OFFICIAL'" data-testid="delete-mode-official" @change="setMode('OFFICIAL')" />
              <span>
                <strong>使用官方卸载程序</strong>
                <small>确认卸载成功后，GameHub 再清理已登记的存档。</small>
              </span>
            </label>
          </fieldset>

          <div v-if="mode === 'PORTABLE'" class="delete-path-row">
            <div class="delete-path-copy">
              <span class="field-label">游戏专属安装目录</span>
              <code class="delete-path-value" data-testid="delete-install-directory">{{ installDirectory || '尚未选择' }}</code>
            </div>
            <button class="btn btn-secondary btn-small" type="button" :disabled="busy" data-testid="delete-pick-install" @click="pick('INSTALL_DIRECTORY')">
              {{ picking ? '正在等待选择…' : '选择目录…' }}
            </button>
          </div>
          <div v-else class="delete-path-row">
            <div class="delete-path-copy">
              <span class="field-label">游戏官方卸载程序</span>
              <code class="delete-path-value" data-testid="delete-uninstaller-path">{{ uninstallerPath || '尚未选择' }}</code>
            </div>
            <button class="btn btn-secondary btn-small" type="button" :disabled="busy" data-testid="delete-pick-uninstaller" @click="pick('UNINSTALLER')">
              {{ picking ? '正在等待选择…' : '选择卸载程序…' }}
            </button>
          </div>

          <div class="delete-plan-action">
            <button class="btn btn-secondary" type="button" :disabled="!canGenerate" data-testid="delete-generate-preview" @click="generatePreview">
              {{ planning ? '正在扫描…' : plan ? '刷新删除清单' : '预览删除清单' }}
            </button>
            <span class="rule-note">预览不会改动文件。</span>
          </div>

          <div v-if="error" class="form-error delete-game-error" role="alert">
            <span aria-hidden="true">!</span><p>{{ error }}</p>
          </div>

          <section v-if="preview" class="delete-preview" data-testid="delete-preview" aria-labelledby="delete-preview-title">
            <h3 id="delete-preview-title">删除范围</h3>
            <div class="delete-summary-grid">
              <div><span>将删除的文件</span><strong>{{ preview.totalFiles }} 个 · {{ formatBytes(preview.totalBytes) }}</strong></div>
              <div><span>当前网盘历史记录</span><strong :class="{ 'delete-no-backup-text': !preview.hasCloudBackup }">{{ preview.cloudBackupSnapshotCount ? `${preview.cloudBackupSnapshotCount} 份` : '未确认' }}</strong></div>
              <div><span>安装文件</span><strong>{{ preview.installHandledBy === 'OFFICIAL_UNINSTALLER' ? '由官方卸载程序处理' : '由 GameHub 删除' }}</strong></div>
            </div>
            <p class="delete-program-path">游戏程序：<code>{{ preview.programPath }}</code></p>
            <p v-if="preview.mode === 'OFFICIAL'" class="delete-official-note">卸载程序：<code>{{ preview.uninstallerPath }}</code></p>
            <p v-if="!preview.hasCloudBackup" class="delete-warning-block" data-testid="delete-no-cloud-warning">
              未确认云端版本仍可恢复。本地存档将永久删除，若没有其他备份，进度将无法找回。
            </p>
            <ul v-if="extraWarnings.length" class="delete-warning-list">
              <li v-for="warning in extraWarnings" :key="warning.code">{{ warning.message }}</li>
            </ul>
            <p v-if="!preview.installCandidates.length && !preview.saveCandidates.length" class="delete-no-candidates">未找到可删除的文件。</p>
            <div v-if="preview.installCandidates.length" class="delete-candidate-block">
              <strong>游戏安装文件 · {{ preview.installCandidates.length }} 个</strong>
              <ul class="delete-candidate-list" data-testid="delete-install-candidates">
                <li v-for="candidate in preview.installCandidates" :key="`install:${candidate.path}`">
                  <code>{{ candidate.path }}</code><span>{{ formatBytes(candidate.size) }}</span>
                </li>
              </ul>
            </div>
            <div v-if="preview.saveCandidates.length" class="delete-candidate-block">
              <strong>本地登记的存档文件 · {{ preview.saveCandidates.length }} 个</strong>
              <ul class="delete-candidate-list" data-testid="delete-save-candidates">
                <li v-for="candidate in preview.saveCandidates" :key="`save:${candidate.path}`">
                  <code>{{ candidate.path }}</code><span>{{ formatBytes(candidate.size) }}</span>
                </li>
              </ul>
            </div>
            <p class="rule-note">文件或路径变动后需要重新预览。删除失败时将保留游戏卡片。</p>

            <fieldset class="confirm-checks">
              <legend>确认删除</legend>
              <label v-for="entry in entries" :key="entry.key" class="confirm-check">
                <input v-model="checked" type="checkbox" :value="entry.key" :data-confirmation="entry.key" />
                <strong>{{ entry.label }}</strong>
              </label>
            </fieldset>
          </section>
        </div>

        <div class="action-dialog-actions">
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('close')">取消</button>
          <button v-if="plan" class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="clearPlan">返回修改</button>
          <button
            v-if="plan"
            class="btn btn-danger"
            type="button"
            :disabled="busy || !satisfied"
            :title="satisfied ? '' : '请先勾选全部确认项'"
            data-testid="delete-game-confirm"
            @click="confirmDelete"
          >
            {{ starting ? '正在提交删除任务…' : '永久删除游戏…' }}
          </button>
        </div>
      </section>
    </div>
  </Teleport>
</template>
