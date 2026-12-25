<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { GameDetail, PlanActionResult, TaskView } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import { actionErrorInfo, confirmationEntries, confirmationsMatch, shouldReplanAfterError } from '../state/actions'
import { formatBytes } from '../utils/format'

const props = defineProps<{ game: GameDetail }>()
const emit = defineEmits<{ close: []; started: [task: TaskView] }>()

const mode = ref<'OFFICIAL' | 'PORTABLE'>('PORTABLE')
const installDirectory = ref('')
const uninstallerPath = ref('')
const plan = ref<PlanActionResult | null>(null)
const preview = computed(() => plan.value?.deletePreview ?? null)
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
    const result = await ipc.startAction({
      planId: current.planId,
      requestId: ipc.createRequestId(),
      confirmations: [...current.requiredConfirmations],
    })
    emit('started', result.task)
    emit('close')
  } catch (cause) {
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
            <p class="eyebrow">危险操作 · 删除游戏</p>
            <h2 id="delete-game-title">删除游戏 · {{ game.name }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭删除游戏" :disabled="busy" @click="emit('close')">×</button>
        </header>

        <div class="delete-game-scroll">
          <p class="delete-game-lead">将删除：<strong>游戏本体文件、本地登记的存档文件，以及 GameHub 中的游戏卡片与本机登记记录。</strong></p>
          <p class="delete-game-keep">保留：云端快照与云端历史、本地快照、清空恢复包（作为最后保护）。不会删除其他游戏、上级共享目录、云端内容或 GameHub 应用数据里的备份。海报、图标会随卡片清理。</p>

          <fieldset class="delete-mode-picker" :disabled="busy">
            <legend>选择删除方式</legend>
            <label class="delete-mode-option" :class="{ selected: mode === 'PORTABLE' }">
              <input type="radio" name="delete-game-mode" value="PORTABLE" :checked="mode === 'PORTABLE'" data-testid="delete-mode-portable" @change="setMode('PORTABLE')" />
              <span>
                <strong>免安装 / 绿色版：指定游戏专属安装目录</strong>
                <small>先展示只读候选清单（哪些文件、多少字节），执行前再核对；不跟随符号链接、不删共享上级。</small>
              </span>
            </label>
            <label class="delete-mode-option" :class="{ selected: mode === 'OFFICIAL' }">
              <input type="radio" name="delete-game-mode" value="OFFICIAL" :checked="mode === 'OFFICIAL'" data-testid="delete-mode-official" @change="setMode('OFFICIAL')" />
              <span>
                <strong>有官方卸载器：调用游戏自带的卸载程序</strong>
                <small>卸载窗口会显示、不隐藏；结果未知时不会自动再调用一次。GameHub 随后清理登记存档并核对结果。</small>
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
            <button class="btn btn-danger" type="button" :disabled="!canGenerate" data-testid="delete-generate-preview" @click="generatePreview">
              {{ planning ? '正在只读扫描候选文件…' : plan ? '重新生成只读候选清单' : '生成只读候选清单' }}
            </button>
            <span class="rule-note">生成清单不会删除或改动任何文件。</span>
          </div>

          <div v-if="error" class="form-error delete-game-error" role="alert">
            <span aria-hidden="true">!</span><p>{{ error }}</p>
          </div>

          <section v-if="preview" class="delete-preview" data-testid="delete-preview" aria-labelledby="delete-preview-title">
            <h3 id="delete-preview-title">只读候选清单与影响</h3>
            <div class="delete-summary-grid">
              <div><span>删除方式</span><strong>{{ preview.mode === 'OFFICIAL' ? '官方卸载程序' : '绿色版本机文件删除' }}</strong></div>
              <div><span>将删除的文件</span><strong>{{ preview.totalFiles }} 个 · {{ formatBytes(preview.totalBytes) }}</strong></div>
              <div><span>云端备份</span><strong :class="{ 'delete-no-backup-text': !preview.hasCloudBackup }">{{ preview.hasCloudBackup ? `有 ${preview.cloudBackupSnapshotCount} 个可用云端快照` : '没有已确认的云端备份' }}</strong></div>
              <div><span>安装文件处理</span><strong>{{ preview.installHandledBy === 'OFFICIAL_UNINSTALLER' ? '由官方卸载程序处理' : 'GameHub 删除候选文件' }}</strong></div>
            </div>
            <p class="delete-program-path">游戏程序：<code>{{ preview.programPath }}</code></p>
            <p v-if="preview.mode === 'OFFICIAL'" class="delete-official-note">官方卸载程序：<code>{{ preview.uninstallerPath }}</code>。安装文件由它处理；GameHub 随后删除上面登记的本地存档根并核对结果。</p>
            <p v-if="!preview.hasCloudBackup" class="delete-warning-block" data-testid="delete-no-cloud-warning">
              <strong>此游戏没有已确认的云端备份。</strong>删除后本地存档会永久消失，未来没有可恢复副本，只能重新开始。
            </p>
            <ul v-if="preview.warnings.length" class="delete-warning-list">
              <li v-for="warning in preview.warnings" :key="warning.code">{{ warning.message }}</li>
            </ul>
            <h4>候选文件（只读）</h4>
            <p v-if="!preview.installCandidates.length && !preview.saveCandidates.length" class="delete-no-candidates">没有可删除的候选文件。</p>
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
            <p class="rule-note">计划生成后如果文件或路径发生变化，执行会拒绝并保留卡片；卸载/删除结果不明确时也不会重复执行。实际执行结果由任务条显示，失败时卡片保留。</p>

            <fieldset class="confirm-checks">
              <legend>需要你逐项确认</legend>
              <label v-for="entry in entries" :key="entry.key" class="confirm-check">
                <input v-model="checked" type="checkbox" :value="entry.key" :data-confirmation="entry.key" />
                <span><strong>{{ entry.label }}</strong><small>{{ entry.hint }}</small></span>
              </label>
            </fieldset>
          </section>
        </div>

        <div class="action-dialog-actions">
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('close')">取消</button>
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="clearPlan">返回修改</button>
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
