<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from 'vue'
import type { GameAction, GameDetail, RecoveryItem, SnapshotInfo } from '../ipc/contracts'
import { formatBytes, formatDateTime } from '../utils/format'

const props = withDefaults(
  defineProps<{
    game: GameDetail
    snapshots: SnapshotInfo[]
    recoveryItems: RecoveryItem[]
    loading: boolean
    loaded: boolean
    error: string | null
    actionError?: string | null
    /** 上层还有确认弹窗时，Escape / 遮罩点击不能把这一层也关掉。 */
    blocked?: boolean
  }>(),
  { actionError: null, blocked: false },
)

const emit = defineEmits<{
  close: []
  retry: []
  backup: []
  restore: [snapshotId: string]
  restoreLaunch: [snapshotId: string]
  clearLocal: []
  undoClear: [recoveryId: string]
}>()

function allows(action: GameAction): boolean {
  return props.game.allowedActions.includes(action)
}

const canBackup = computed(() => allows('BACKUP'))
const canClear = computed(() => allows('CLEAR_LOCAL'))
const canUndo = computed(() => allows('UNDO_CLEAR'))
const canRestore = computed(() => allows('RESTORE') || allows('RESTORE_AND_LAUNCH'))
/** 本地快照的“恢复并启动”是本机动作；后端 planAction 会再次校验程序是否可启动。 */
const canRestoreAndLaunch = computed(
  () => canRestore.value && props.game.installState === 'INSTALLED' && props.game.processState !== 'RUNNING',
)

const backupTitle = computed(() =>
  canBackup.value ? '把当前进度打包为本机快照' : '当前状态不能备份：请检查存档位置或退出游戏',
)
const clearTitle = computed(() =>
  canClear.value ? '清空前会先生成并校验可撤销恢复副本' : '当前状态不能清空本地存档',
)
const restoreTitle = computed(() =>
  canRestore.value ? '查看差异预览后确认恢复' : '当前没有可用的本地恢复条件',
)
const restoreLaunchTitle = computed(() =>
  canRestoreAndLaunch.value ? '恢复本地快照并启动游戏' : '当前无法恢复并启动（程序缺失、游戏运行中或没有本地快照）',
)
const undoTitle = computed(() => (canUndo.value ? '用清空前的恢复副本恢复本地进度' : '当前状态不能撤销清空'))

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && !props.blocked) emit('close')
}

function onBackdrop(): void {
  if (!props.blocked) emit('close')
}

function retry(): void {
  emit('retry')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="onBackdrop">
      <section
        class="local-saves-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="local-saves-title"
        data-testid="local-saves-dialog"
      >
        <header class="editor-head">
          <div>
            <p class="eyebrow">本地存档</p>
            <h2 id="local-saves-title">本地存档 · {{ game.name }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭本地存档" @click="emit('close')">×</button>
        </header>

        <div class="local-saves-scroll">
          <p class="local-saves-scope">本地快照（仅本机，不是网盘）</p>
          <p class="local-saves-copy">
            快照保存在本机应用数据目录，不会上传；这里的列表不代表网盘已连接，也不会显示云端快照。
          </p>

          <div v-if="actionError" class="form-error local-saves-action-error" role="alert">
            <span aria-hidden="true">!</span>
            <p>{{ actionError }}</p>
          </div>

          <div v-if="loading && !loaded" class="local-saves-loading" role="status">正在读取本地快照与恢复项…</div>

          <div v-if="error" class="form-error local-saves-error" role="alert" data-testid="local-saves-error">
            <span aria-hidden="true">!</span>
            <p>{{ error }}</p>
            <button class="btn btn-quiet-bordered btn-small" type="button" @click="retry">重试</button>
          </div>

          <template v-if="loaded">
            <section class="local-saves-section" aria-labelledby="local-snapshots-title">
              <div class="local-saves-section-head">
                <h3 id="local-snapshots-title">本地快照</h3>
                <span class="local-saves-count">{{ snapshots.length }} 个</span>
                <button
                  class="btn btn-secondary btn-small"
                  type="button"
                  :disabled="!canBackup"
                  :title="backupTitle"
                  data-testid="local-backup"
                  @click="emit('backup')"
                >
                  备份当前进度…
                </button>
              </div>
              <ul v-if="snapshots.length" class="snapshot-list">
                <li v-for="snapshot in snapshots" :key="snapshot.snapshotId" class="snapshot-item" data-testid="snapshot-item">
                  <div class="snapshot-main">
                    <div class="snapshot-line">
                      <strong>{{ formatDateTime(snapshot.createdAt) }}</strong>
                      <span class="snapshot-badge">仅本机</span>
                    </div>
                    <p class="snapshot-meta">{{ formatBytes(snapshot.totalBytes) }} · {{ snapshot.fileCount }} 个文件</p>
                    <p class="snapshot-id" :title="snapshot.snapshotId">{{ snapshot.snapshotId }}</p>
                  </div>
                  <div class="snapshot-actions">
                    <button
                      class="btn btn-secondary btn-small"
                      type="button"
                      :disabled="!canRestore"
                      :title="restoreTitle"
                      @click="emit('restore', snapshot.snapshotId)"
                    >
                      恢复
                    </button>
                    <button
                      class="btn btn-quiet-bordered btn-small"
                      type="button"
                      :disabled="!canRestoreAndLaunch"
                      :title="restoreLaunchTitle"
                      @click="emit('restoreLaunch', snapshot.snapshotId)"
                    >
                      恢复并启动
                    </button>
                  </div>
                </li>
              </ul>
              <p v-else class="local-saves-empty" data-testid="snapshots-empty">
                还没有本地快照。备份当前进度后会出现在这里；它们只保存在本机。
              </p>
            </section>

            <section class="local-saves-section" aria-labelledby="local-recovery-title">
              <div class="local-saves-section-head">
                <h3 id="local-recovery-title">可撤销的清空</h3>
                <span class="local-saves-count">{{ recoveryItems.length }} 项</span>
              </div>
              <ul v-if="recoveryItems.length" class="recovery-list">
                <li
                  v-for="item in recoveryItems"
                  :key="item.recoveryId"
                  class="recovery-item"
                  data-testid="recovery-item"
                >
                  <div class="snapshot-main">
                    <div class="snapshot-line">
                      <strong>{{ formatDateTime(item.createdAt) }}</strong>
                      <span class="snapshot-badge">{{ item.status === 'AVAILABLE' ? '可撤销' : '已撤销' }}</span>
                    </div>
                    <p class="snapshot-meta">{{ formatBytes(item.totalBytes) }} · {{ item.fileCount }} 个文件</p>
                    <p class="snapshot-id" :title="item.recoveryId">{{ item.recoveryId }}</p>
                  </div>
                  <button
                    class="btn btn-quiet-bordered btn-small"
                    type="button"
                    :disabled="!canUndo || item.status !== 'AVAILABLE'"
                    :title="undoTitle"
                    @click="emit('undoClear', item.recoveryId)"
                  >
                    撤销清空
                  </button>
                </li>
              </ul>
              <p v-else class="local-saves-empty" data-testid="recovery-empty">
                没有可撤销的清空恢复项。清空本地进度后，恢复副本会出现在这里。
              </p>
            </section>
          </template>

          <section class="local-saves-section local-clear-section" aria-labelledby="local-clear-title">
            <div class="local-saves-section-head">
              <h3 id="local-clear-title">清空本地进度</h3>
            </div>
            <p class="local-saves-copy">
              会清空已登记的本地存档文件；清空前先生成并校验可撤销恢复副本，之后可通过“撤销清空”恢复。不会删除游戏程序或配图。
            </p>
            <button
              class="btn btn-danger btn-small"
              type="button"
              :disabled="!canClear"
              :title="clearTitle"
              data-testid="local-clear"
              @click="emit('clearLocal')"
            >
              清空本地进度…
            </button>
          </section>

          <p class="local-saves-note">上传并释放 / 卸载清理尚未启用 · 需真实网盘 / 单独授权</p>
        </div>
      </section>
    </div>
  </Teleport>
</template>
