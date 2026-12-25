<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from 'vue'
import type { CloudSnapshotInfo, GameAction, GameDetail, RecoveryItem, SnapshotInfo, StorageStatus } from '../ipc/contracts'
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
    storage: StorageStatus
    cloudSnapshots: CloudSnapshotInfo[]
    cloudLoading: boolean
    cloudLoaded: boolean
    cloudError: string | null
    /** 上层还有确认弹窗时，Escape / 遮罩点击不能把这一层也关掉。 */
    blocked?: boolean
  }>(),
  {
    actionError: null,
    blocked: false,
    cloudSnapshots: () => [],
    cloudLoading: false,
    cloudLoaded: false,
    cloudError: null,
  },
)

const emit = defineEmits<{
  close: []
  retry: []
  backup: []
  restore: [snapshotId: string]
  restoreLaunch: [snapshotId: string]
  clearLocal: []
  undoClear: [recoveryId: string]
  retryCloud: []
  offload: []
  restoreCloud: [snapshotId: string]
  restoreCloudLaunch: [snapshotId: string]
}>()

function allows(action: GameAction): boolean {
  return props.game.allowedActions.includes(action)
}

const canBackup = computed(() => allows('BACKUP'))
const canClear = computed(() => allows('CLEAR_LOCAL'))
const canUndo = computed(() => allows('UNDO_CLEAR'))
const cloudConnected = computed(() => props.storage.state === 'CONNECTED')
const canOffload = computed(
  () =>
    cloudConnected.value &&
    allows('OFFLOAD') &&
    props.game.saveState === 'LOCAL' &&
    props.game.installState === 'INSTALLED' &&
    props.game.processState !== 'RUNNING',
)
const canCloudRestore = computed(
  () =>
    cloudConnected.value &&
    props.cloudSnapshots.length > 0 &&
    props.game.installState === 'INSTALLED' &&
    props.game.processState !== 'RUNNING',
)
const canCloudRestoreAndLaunch = computed(
  () => canCloudRestore.value && props.game.processState !== 'RUNNING',
)
const offloadTitle = computed(() =>
  canOffload.value
    ? '先上传并通过独立完整回读/解包校验，再移除本地登记存档'
    : '当前状态不能上传并释放：需要已连接网盘、本地进度且游戏已退出',
)
const cloudRestoreTitle = computed(() =>
  canCloudRestore.value ? '从云端完整回读校验后恢复，并先显示差异预览' : '当前无法从云端恢复（网盘未连接、没有完整快照或游戏运行中）',
)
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

            <section class="local-saves-section cloud-snapshots-section" aria-labelledby="cloud-snapshots-title" data-testid="cloud-snapshots-section">
              <div class="local-saves-section-head">
                <h3 id="cloud-snapshots-title">云端快照</h3>
                <span class="local-saves-count">{{ cloudSnapshots.length }} 个</span>
                <button
                  class="btn btn-quiet-bordered btn-small"
                  type="button"
                  :disabled="!cloudConnected || cloudLoading"
                  data-testid="cloud-refresh"
                  @click="emit('retryCloud')"
                >
                  {{ cloudLoading ? '正在读取云端列表…' : '刷新云端列表' }}
                </button>
              </div>
              <p class="local-saves-copy">
                {{ cloudConnected ? `已连接 ${storage.provider ?? '本机 OpenList / WebDAV'}（启动时状态来自上次验证）。这里只显示清单合法且归档大小匹配的云端快照；恢复前会重新独立完整回读并逐文件解包校验。` : '网盘未连接：不会列出或下载任何云端快照，也不会把本机快照伪装成云端备份。' }}
              </p>
              <div v-if="cloudError" class="form-error local-saves-error" role="alert">
                <span aria-hidden="true">!</span>
                <p>{{ cloudError }}</p>
                <button class="btn btn-quiet-bordered btn-small" type="button" :disabled="cloudLoading" @click="emit('retryCloud')">重试</button>
              </div>
              <p v-if="cloudConnected && cloudLoading && !cloudLoaded" class="local-saves-loading" role="status">正在读取云端完整快照列表…</p>
              <ul v-if="cloudConnected && cloudSnapshots.length" class="snapshot-list">
                <li v-for="snapshot in cloudSnapshots" :key="snapshot.snapshotId" class="snapshot-item" data-testid="cloud-snapshot-item">
                  <div class="snapshot-main">
                    <div class="snapshot-line">
                      <strong>{{ formatDateTime(snapshot.createdAt) }}</strong>
                      <span class="snapshot-badge is-cloud">云端</span>
                    </div>
                    <p class="snapshot-meta">{{ formatBytes(snapshot.totalBytes) }} · {{ snapshot.fileCount }} 个文件 · 归档 {{ formatBytes(snapshot.archiveSize) }}</p>
                    <p class="snapshot-id" :title="snapshot.snapshotId">{{ snapshot.snapshotId }}</p>
                  </div>
                  <div class="snapshot-actions">
                    <button class="btn btn-secondary btn-small" type="button" :disabled="!canCloudRestore" :title="cloudRestoreTitle" data-testid="cloud-restore" @click="emit('restoreCloud', snapshot.snapshotId)">从云端恢复</button>
                    <button class="btn btn-quiet-bordered btn-small" type="button" :disabled="!canCloudRestoreAndLaunch" :title="cloudRestoreTitle" data-testid="cloud-restore-launch" @click="emit('restoreCloudLaunch', snapshot.snapshotId)">从云端恢复并启动</button>
                  </div>
                </li>
              </ul>
              <p v-else-if="cloudConnected && cloudLoaded && !cloudError" class="local-saves-empty" data-testid="cloud-snapshots-empty">
                网盘里还没有这款游戏的完整快照。连接成功不等于已有云端备份；请先使用“上传并释放空间”。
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

          <section class="local-saves-section local-offload-section" aria-labelledby="local-offload-title">
            <div class="local-saves-section-head">
              <h3 id="local-offload-title">上传到网盘并释放本地空间</h3>
            </div>
            <p class="local-saves-copy">
              将当前进度冻结打包并流式上传到已连接的网盘，再由独立新连接完整回读、核对摘要并逐文件隔离解包；只有全部校验通过才移除本地登记存档。任一步失败或源在打包后发生变化都会保留本地文件。
            </p>
            <button
              class="btn btn-primary btn-small"
              type="button"
              :disabled="!canOffload"
              :title="offloadTitle"
              data-testid="local-offload"
              @click="emit('offload')"
            >
              上传并释放空间…
            </button>
            <p v-if="!cloudConnected" class="rule-note">需先连接本机 OpenList / WebDAV；当前未连接，不会上传或删除。</p>
          </section>

          <p class="local-saves-note">卸载清理尚未启用 · 需单独授权；上传并释放需先连接网盘并逐项确认。</p>
        </div>
      </section>
    </div>
  </Teleport>
</template>
