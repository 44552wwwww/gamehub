<script setup lang="ts">
import { computed, ref, watch, onBeforeUnmount, onMounted } from 'vue'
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
    operation?: string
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
  deleteCloud: [snapshotId: string]
  cloudBackup: []
  restoreCloud: [snapshotId: string]
  restoreCloudLaunch: [snapshotId: string]
}>()

const deleting = ref<CloudSnapshotInfo | null>(null)
watch(() => props.cloudSnapshots, () => { deleting.value = null })
function confirmDelete(item: CloudSnapshotInfo) {
  if (deleting.value?.snapshotId !== item.snapshotId || deleting.value.bindingId !== item.bindingId || deleting.value.manifestSha256 !== item.manifestSha256) return
  deleting.value = null
  emit('deleteCloud', item.snapshotId)
}

function allows(action: GameAction): boolean {
  return props.game.allowedActions.includes(action)
}

const canBackup = computed(() => allows('BACKUP'))
const canClear = computed(() => allows('CLEAR_LOCAL'))
const canUndo = computed(() => allows('UNDO_CLEAR'))
const cloudConnected = computed(() => props.storage.state === 'CONNECTED')
const canCloudBackup = computed(
  () =>
    cloudConnected.value &&
    allows('CLOUD_BACKUP') &&
    props.game.installState === 'INSTALLED' &&
    props.game.processState === 'STOPPED',
)
const canCloudRestore = computed(
  () =>
    cloudConnected.value &&
    props.cloudSnapshots.length > 0 &&
    props.game.installState === 'INSTALLED' &&
    props.game.processState === 'STOPPED',
)
const canCloudRestoreAndLaunch = computed(
  () => canCloudRestore.value && props.game.processState === 'STOPPED',
)
const cloudBackupTitle = computed(() =>
  canCloudBackup.value
    ? '上传当前存档并通过独立完整回读校验；成功后本地存档保持不变'
    : '当前状态不能上传云备份：需要已连接网盘、本地可打包存档且游戏已退出',
)
const cloudRestoreTitle = computed(() =>
  canCloudRestore.value ? '从云端完整回读校验后恢复，并先显示差异预览' : '当前无法从云端恢复（网盘未连接、没有完整快照或游戏运行中）',
)
const canRestore = computed(() => allows('RESTORE') || allows('RESTORE_AND_LAUNCH'))
/** 本地快照的“恢复并启动”是本机动作；后端 planAction 会再次校验程序是否可启动。 */
const canRestoreAndLaunch = computed(
  () => canRestore.value && props.game.installState === 'INSTALLED' && props.game.processState === 'STOPPED',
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
  if (event.key !== 'Escape' || props.blocked) return
  if (deleting.value) deleting.value = null
  else emit('close')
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
    <div class="modal-backdrop local-saves-backdrop" @mousedown.self="onBackdrop">
      <section
        class="local-saves-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="local-saves-title"
        data-testid="local-saves-dialog"
      >
        <header class="editor-head">
          <div>
            <p class="eyebrow">备份与恢复</p>
            <h2 id="local-saves-title">备份与恢复 · {{ game.name }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭备份与恢复" @click="emit('close')">×</button>
        </header>

        <div class="local-saves-scroll">
          <p class="local-saves-scope">本地快照与云端备份分开列出</p>
          <p class="local-saves-copy">
            本地快照保存在本机应用数据目录；云端快照来自已连接网盘并经完整校验。两类备份互不混用。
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
                <span class="local-saves-count">{{ cloudLoaded ? `${cloudSnapshots.length} 个` : '未加载' }}</span>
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
              <div class="cloud-backup-row">
                <button
                  class="btn btn-primary btn-small"
                  type="button"
                  :disabled="!canCloudBackup"
                  :title="cloudBackupTitle"
                  data-testid="cloud-backup"
                  @click="emit('cloudBackup')"
                >
                  上传云备份（保留本地）…
                </button>
                <span class="rule-note">先上传再独立完整回读校验；成功后云端新增可恢复快照，本地存档不删除。</span>
              </div>
              <div v-if="cloudError" class="form-error local-saves-error" role="alert">
                <span aria-hidden="true">!</span>
                <p>{{ cloudError }}</p>
                <button class="btn btn-quiet-bordered btn-small" type="button" :disabled="cloudLoading" @click="emit('retryCloud')">重试</button>
              </div>
              <p v-if="operation" class="local-saves-loading" role="status">{{ operation }}</p>
              <p v-if="cloudConnected && cloudLoading && !cloudLoaded" class="local-saves-loading" role="status">正在读取云端完整快照列表…</p>
              <ul v-if="cloudConnected && cloudSnapshots.length" class="snapshot-list">
                <li v-for="(snapshot, snapshotIndex) in cloudSnapshots" :key="snapshot.snapshotId" class="snapshot-item" data-testid="cloud-snapshot-item">
                  <div class="snapshot-main">
                    <div class="snapshot-line">
                      <strong>{{ formatDateTime(snapshot.createdAt) }}</strong>
                      <span v-if="snapshotIndex === 0" class="snapshot-badge is-latest">最新</span>
                      <span class="snapshot-badge is-cloud">{{ snapshot.snapshotId.startsWith('snap-auto-') ? '自动备份' : snapshot.snapshotId.startsWith('snap-manual-') ? '手动备份' : '云端' }}</span>
                    </div>
                    <p class="snapshot-meta">{{ formatBytes(snapshot.totalBytes) }} · {{ snapshot.fileCount }} 个文件 · 归档 {{ formatBytes(snapshot.archiveSize) }}</p>
                    <p class="snapshot-id" :title="snapshot.snapshotId">{{ snapshot.snapshotId }}</p>
                  </div>
                  <div v-if="deleting?.snapshotId === snapshot.snapshotId" class="snapshot-actions" role="alert">
                    <span>永久删除此云端版本？</span>
                    <button type="button" class="btn btn-secondary btn-small" @click="deleting = null">取消</button>
                    <button type="button" class="text-button danger-text" :disabled="Boolean(operation) || cloudLoading" @click="confirmDelete(snapshot)">确认删除</button>
                  </div>
                  <div v-else class="snapshot-actions">
                    <button type="button" class="text-button danger-text" :disabled="Boolean(operation) || cloudLoading || game.processState !== 'STOPPED'" @click="deleting = snapshot">删除</button>
                    <button class="btn btn-secondary btn-small" type="button" :disabled="!canCloudRestore || Boolean(operation)" :title="cloudRestoreTitle" data-testid="cloud-restore" @click="emit('restoreCloud', snapshot.snapshotId)">从云端恢复</button>
                    <button class="btn btn-quiet-bordered btn-small" type="button" :disabled="!canCloudRestoreAndLaunch" :title="cloudRestoreTitle" data-testid="cloud-restore-launch" @click="emit('restoreCloudLaunch', snapshot.snapshotId)">从云端恢复并启动</button>
                  </div>
                </li>
              </ul>
              <p v-else-if="cloudConnected && cloudLoaded && !cloudError" class="local-saves-empty" data-testid="cloud-snapshots-empty">
                网盘里还没有这款游戏的完整快照。连接成功不等于已有云端备份；请先使用“上传云备份（保留本地）”。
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

          <p class="local-saves-note">上传云备份只新增云端快照，不会删除本地存档；云端历史不会自动清空。</p>
        </div>
      </section>
    </div>
  </Teleport>
</template>
