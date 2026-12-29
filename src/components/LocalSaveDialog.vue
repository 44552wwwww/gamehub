<script setup lang="ts">
import { computed, ref, watch, onBeforeUnmount, onMounted } from 'vue'
import type { CloudSnapshotInfo, GameAction, GameDetail, RecoveryItem, SnapshotInfo, SnapshotMark, StorageStatus } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import UiIcon from './UiIcon.vue'
import { cloudSource, formatBytes, formatDateTime } from '../utils/format'

const props = withDefaults(
  defineProps<{
    game: GameDetail
    startLocal?: boolean
    initialSnapshotId?: string
    versionKeys?: Map<string, string>
    snapshots: SnapshotInfo[]
    recoveryItems: RecoveryItem[]
    loading: boolean
    loaded: boolean
    error: string | null
    actionError?: string | null
    operation?: string
    cloudWait?: string
    locked?: boolean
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
  loadCloud: []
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
const tab = ref<'local' | 'cloud' | 'undo'>(props.startLocal || !cloudConnected.value ? 'local' : 'cloud')
const operation = computed(() => props.operation || (tab.value === 'cloud' ? props.cloudWait : ''))
const versionKeys = props.versionKeys ?? new Map<string, string>()
const scope = computed(() => tab.value === 'cloud'
  ? `cloud:${props.cloudSnapshots[0]?.bindingId ?? ''}:${props.game.gameId}`
  : `local:${props.game.gameId}`)
const chosen = ref('')
const versions = computed(() => tab.value === 'cloud' ? props.cloudSnapshots : props.snapshots)
const current = computed(() => tab.value === 'undo' ? undefined :
  versions.value.find(item => item.snapshotId === chosen.value) ?? versions.value[0])
const marks = ref<SnapshotMark[]>([])
const markNote = ref('')
const markKeep = ref(false)
const markSaving = ref(false)
const markError = ref<string | null>(null)
const markTarget = computed(() => {
  const item = current.value
  if (!item) return null
  return {
    snapshotId: item.snapshotId,
    bindingId: tab.value === 'cloud' ? (item as CloudSnapshotInfo).bindingId : null,
  }
})
const currentMark = computed(() => {
  const target = markTarget.value
  return target ? marks.value.find(mark =>
    mark.snapshotId === target.snapshotId && (mark.bindingId ?? null) === (target.bindingId ?? null)) ?? null : null
})
async function loadMarks(): Promise<void> {
  try {
    marks.value = await ipc.listSnapshotMarks({ gameId: props.game.gameId })
  } catch (error) {
    marks.value = []
    markError.value = ipc.errorText(error)
  }
}
function syncMarkDraft(): void {
  markNote.value = currentMark.value?.note ?? ''
  markKeep.value = Boolean(currentMark.value?.keep)
}
async function saveMark(): Promise<void> {
  const target = markTarget.value
  if (!target || markSaving.value) return
  markSaving.value = true
  markError.value = null
  try {
    const saved = await ipc.setSnapshotMark({
      gameId: props.game.gameId,
      snapshotId: target.snapshotId,
      bindingId: target.bindingId,
      note: markNote.value,
      keep: markKeep.value,
    })
    marks.value = marks.value.filter(mark =>
      mark.snapshotId !== saved.snapshotId || (mark.bindingId ?? null) !== (saved.bindingId ?? null))
    if (saved.note || saved.keep) marks.value.push(saved)
    syncMarkDraft()
  } catch (error) {
    markError.value = ipc.errorText(error)
    syncMarkDraft()
  } finally {
    markSaving.value = false
  }
}
function toggleKeep(event: Event): void {
  markKeep.value = (event.target as HTMLInputElement).checked
  void saveMark()
}
watch(scope, (key, previous) => {
  chosen.value = (!previous && props.initialSnapshotId) || versionKeys.get(key) || ''
}, { immediate: true })
watch(tab, next => {
  deleting.value = null
  if (next === 'cloud' && !props.cloudWait) emit('loadCloud')
})
watch(() => Boolean(props.cloudWait), waiting => {
  if (!waiting && tab.value === 'cloud' && cloudConnected.value && !props.cloudError) emit('loadCloud')
})
watch(current, item => {
  deleting.value = null
  if (item) {
    chosen.value = item.snapshotId
    versionKeys.set(scope.value, item.snapshotId)
  }
}, { immediate: true })
watch([markTarget, marks], () => syncMarkDraft(), { immediate: true })
watch(() => props.game.gameId, () => {
  marks.value = []
  markError.value = null
  void loadMarks()
}, { immediate: true })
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
    ? '上传后校验备份，保留本地存档'
    : '请连接网盘、退出游戏并检查存档位置',
)
const cloudRestoreTitle = computed(() =>
  canCloudRestore.value ? '下载并校验后预览差异' : '请检查网盘连接、游戏路径和运行状态',
)
const canRestore = computed(() => allows('RESTORE') || allows('RESTORE_AND_LAUNCH'))
/** 本地快照的“恢复并启动”是本机动作；后端 planAction 会再次校验程序是否可启动。 */
const canRestoreAndLaunch = computed(
  () => canRestore.value && props.game.installState === 'INSTALLED' && props.game.processState === 'STOPPED',
)

const backupTitle = computed(() =>
  canBackup.value ? '在本机创建快照' : '请退出游戏并检查存档位置',
)
const clearTitle = computed(() =>
  canClear.value ? '清空前会保留副本，可撤销' : '暂时无法清空存档',
)
const restoreTitle = computed(() =>
  canRestore.value ? '预览恢复差异' : '暂时无法恢复本地快照',
)
const restoreLaunchTitle = computed(() =>
  canRestoreAndLaunch.value ? '恢复后启动游戏' : '请检查游戏路径和运行状态',
)
const undoTitle = computed(() => (canUndo.value ? '还原到清空前的进度' : '暂时无法撤销'))

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== 'Escape' || props.blocked) return
  if (deleting.value) deleting.value = null
  else emit('close')
}

function onBackdrop(): void {
  if (!props.blocked) emit('close')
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
        :inert="blocked"
      >
        <header class="editor-head">
          <div>
            <p class="eyebrow">{{ game.name }}</p>
            <h2 id="local-saves-title">备份与恢复</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭备份与恢复" @click="emit('close')">×</button>
        </header>
        <nav class="desktop-tabs" aria-label="存档类型" :inert="locked">
          <button v-if="cloudConnected" type="button" :aria-pressed="tab === 'cloud'" @click="tab = 'cloud'">云端备份 {{ cloudLoaded ? cloudSnapshots.length : '' }}</button>
          <button type="button" :aria-pressed="tab === 'local'" @click="tab = 'local'">本地快照 {{ loaded ? snapshots.length : '' }}</button>
          <button type="button" :aria-pressed="tab === 'undo'" @click="tab = 'undo'">清空记录 {{ loaded ? recoveryItems.length : '' }}</button>
        </nav>
        <div class="local-saves-scroll">
          <div v-if="actionError" class="form-error local-saves-action-error" role="alert">{{ actionError }}</div>
          <div v-if="tab === 'local' && game.roots.length" class="version-paths">
            <span>本机存档位置</span>
            <p v-for="root in game.roots" :key="root.rootId"><UiIcon name="folder" /> {{ root.path }}</p>
          </div>
          <p v-if="operation" class="local-saves-loading" role="status">{{ operation }}</p>
          <div v-if="tab !== 'cloud' && error" class="form-error local-saves-error" role="alert" data-testid="local-saves-error">
            <p>{{ error }}</p><button class="btn btn-secondary btn-small" type="button" @click="emit('retry')">重试</button>
          </div>
          <div v-if="tab === 'cloud' && cloudError && !cloudWait" class="form-error" role="alert">{{ cloudError }}</div>
          <div v-if="tab === 'cloud'" class="version-tools" data-testid="cloud-snapshots-section">
            <span><UiIcon name="cloud" /> {{ storage.provider || '已连接网盘' }}</span>
            <button type="button" class="btn btn-quiet btn-small" :disabled="cloudLoading || Boolean(operation)" data-testid="cloud-refresh" @click="emit('retryCloud')"><UiIcon name="refresh" />{{ cloudLoading ? '正在刷新…' : '刷新' }}</button>
            <button type="button" class="btn btn-primary btn-small" :disabled="!canCloudBackup || Boolean(operation)" :title="cloudBackupTitle" data-testid="cloud-backup" @click="emit('cloudBackup')">上传云备份</button>
          </div>
          <div v-if="tab === 'local'" class="version-tools">
            <span><UiIcon name="drive" /> 仅保存在本机</span>
            <button v-if="canClear" type="button" class="text-button danger-text" :title="clearTitle" data-testid="local-clear" :disabled="Boolean(operation)" @click="emit('clearLocal')">清空本地存档…</button>
            <button class="btn btn-primary btn-small" type="button" :disabled="!canBackup || Boolean(operation)" :title="backupTitle" data-testid="local-backup" @click="emit('backup')">备份当前进度</button>
          </div>
          <p v-if="tab === 'cloud' ? cloudLoading && !cloudLoaded : loading && !loaded" class="local-saves-loading" role="status">正在读取存档…</p>
          <template v-else-if="tab === 'undo'">
            <ul v-if="recoveryItems.length" class="recovery-list">
              <li v-for="item in recoveryItems" :key="item.recoveryId" class="recovery-item" data-testid="recovery-item">
                <div class="snapshot-main">
                  <strong>{{ formatDateTime(item.createdAt) }}</strong>
                  <p class="snapshot-meta">{{ formatBytes(item.totalBytes) }} · {{ item.fileCount }} 个文件</p>
                </div>
                <button class="btn btn-secondary btn-small" type="button" :disabled="!canUndo || item.status !== 'AVAILABLE' || Boolean(operation)" :title="undoTitle" @click="emit('undoClear', item.recoveryId)">{{ item.status === 'AVAILABLE' ? '撤销清空' : '已撤销' }}</button>
              </li>
            </ul>
            <p v-else-if="!error" class="recent-placeholder" data-testid="recovery-empty">暂无清空记录</p>
          </template>
          <div v-else-if="current" class="version-layout">
            <div class="version-list">
              <button v-for="snapshot in versions" :key="snapshot.snapshotId" type="button" class="version-option" :disabled="locked" :aria-pressed="current.snapshotId === snapshot.snapshotId" :title="snapshot.snapshotId" @click="chosen = snapshot.snapshotId">
                <UiIcon :name="tab === 'cloud' ? 'cloud' : 'drive'" />
                <span><strong>{{ formatDateTime(snapshot.createdAt) }}</strong><small>{{ tab === 'cloud' ? cloudSource(snapshot.snapshotId) : formatBytes(snapshot.totalBytes) }}</small></span>
                <UiIcon name="chevron" />
              </button>
            </div>
            <section class="version-details" :data-testid="tab === 'cloud' ? 'cloud-snapshot-item' : 'snapshot-item'">
              <h3><UiIcon name="history" /> {{ formatDateTime(current.createdAt) }}</h3>
              <dl>
                <dt>存档大小</dt><dd>{{ formatBytes(current.totalBytes) }}</dd>
                <dt>文件数量</dt><dd>{{ current.fileCount }} 个</dd>
                <template v-if="'bindingId' in current"><dt>归档大小</dt><dd>{{ formatBytes(current.archiveSize) }}</dd></template>
              </dl>
              <div class="version-paths" v-if="tab === 'cloud' && game.roots.length">
                <span>本机存档位置</span>
                <p v-for="root in game.roots" :key="root.rootId" :title="root.path"><UiIcon name="folder" /> {{ root.path }}</p>
              </div>
              <div class="snapshot-mark">
                <label class="snapshot-note-label">
                  <span>存档备注</span>
                  <input
                    v-model="markNote"
                    class="snapshot-note-input"
                    type="text"
                    maxlength="120"
                    placeholder="例如：最终 Boss 前"
                    :disabled="markSaving"
                    @keydown.enter.prevent="saveMark"
                  />
                  <button class="btn btn-quiet btn-small" type="button" :disabled="markSaving" @click="saveMark">保存备注</button>
                </label>
                <label class="snapshot-keep">
                  <input type="checkbox" :checked="markKeep" :disabled="markSaving" @change="toggleKeep" />
                  永久保留
                  <small>自动清理不会删除已保留的云端版本</small>
                </label>
                <p v-if="markError" class="form-error" role="alert">{{ markError }}</p>
              </div>
              <p v-if="!deleting" class="local-saves-copy">确认前可预览文件变化</p>
              <template v-if="'bindingId' in current">
                <div v-if="deleting" class="version-buttons" role="alert">
                  <span>永久删除此版本？本地存档不受影响。</span>
                  <button type="button" class="btn btn-secondary btn-small" @click="deleting = null">取消</button>
                  <button type="button" class="text-button danger-text" :disabled="Boolean(operation) || cloudLoading" @click="confirmDelete(current)">确认删除</button>
                </div>
                <div v-else class="version-buttons">
                  <button class="btn btn-primary btn-small" type="button" :disabled="!canCloudRestoreAndLaunch || Boolean(operation) || cloudLoading" :title="cloudRestoreTitle" data-testid="cloud-restore-launch" @click="emit('restoreCloudLaunch', current.snapshotId)">恢复并启动</button>
                  <button class="btn btn-secondary btn-small" type="button" :disabled="!canCloudRestore || Boolean(operation) || cloudLoading" :title="cloudRestoreTitle" data-testid="cloud-restore" @click="emit('restoreCloud', current.snapshotId)">仅恢复</button>
                  <button type="button" class="text-button danger-text" :disabled="Boolean(operation) || cloudLoading || game.processState !== 'STOPPED'" @click="deleting = current">删除</button>
                </div>
              </template>
              <div v-else class="version-buttons">
                <button class="btn btn-primary btn-small" type="button" :disabled="!canRestoreAndLaunch || Boolean(operation)" :title="restoreLaunchTitle" @click="emit('restoreLaunch', current.snapshotId)">恢复并启动</button>
                <button class="btn btn-secondary btn-small" type="button" :disabled="!canRestore || Boolean(operation)" :title="restoreTitle" @click="emit('restore', current.snapshotId)">仅恢复</button>
              </div>
            </section>
          </div>
          <p v-else-if="tab === 'cloud' && !cloudError && !operation" class="recent-placeholder" data-testid="cloud-snapshots-empty">{{ cloudLoaded ? '还没有云端备份' : '刷新以查看云端备份' }}</p>
          <p v-else-if="tab === 'local' && loaded && !error" class="recent-placeholder" data-testid="snapshots-empty">还没有本地快照</p>
        </div>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.local-saves-backdrop .local-saves-dialog { width: min(900px, 94vw); max-height: calc(100vh - 48px); overflow: hidden; }
.local-saves-backdrop .local-saves-scroll { overflow: auto; flex: 1 1 auto; min-height: 0; padding: 18px 24px 26px; font-size: var(--copy); }
.editor-head { border-bottom: 0; padding-bottom: 10px; }
.eyebrow { color: var(--green); overflow-wrap: anywhere; }
.local-saves-scroll > .version-paths { border: 0; padding: 0; margin: 0; }
.version-tools, .version-buttons, .version-option { display: flex; align-items: center; gap: .8em; }
.version-tools { margin-bottom: .5em; color: var(--muted); }
.version-tools > span { margin-right: auto; }
.version-layout { display: grid; grid-template-columns: minmax(235px,.83fr) minmax(0,1.4fr); gap: 1.2em; }
.version-list { display: flex; flex-direction: column; gap: .5em; max-height: 45vh; overflow: auto; scrollbar-width: thin; padding: 3px; }
.version-option, .version-details { background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: var(--radius); padding: 1em; }
.version-option { text-align: left; cursor: pointer; }
.version-option span { flex: 1; }
.version-option small { display: block; margin-top: .4em; color: var(--muted); }
.version-option:hover { border-color: var(--line-strong); }
.version-option[aria-pressed=true] { background: var(--mint-soft); color: var(--green); border-color: currentColor; }
.version-details { padding: 1.4em; align-self: start; }
dl { display: grid; grid-template-columns: 1fr auto; font-size: .94em; gap: .65em; }
dt, .version-paths { color: var(--muted); }
dd { text-align: right; margin: 0; }
.version-paths { font-size: .9em; margin-bottom: 1em; border-top: 1px solid var(--line); padding-top: 1em; }
.version-paths p { margin-top: .5em; color: var(--text); overflow-wrap: anywhere; }
.version-buttons { flex-wrap: wrap; margin-top: 1.2em; }
.version-buttons .danger-text { margin-left: auto; }
</style>

/* Per-snapshot note and permanent retention mark (existing palette, no layout change). */
.snapshot-mark { display: flex; flex-direction: column; gap: 8px; margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--line); }
.snapshot-note-label { display: flex; align-items: center; gap: 8px; color: var(--muted); font-size: var(--copy-sm, 12px); }
.snapshot-note-label > span { flex: 0 0 auto; color: var(--text); font-weight: 600; }
.snapshot-note-input { min-width: 0; flex: 1; height: 32px; padding: 0 10px; border: 1px solid var(--line); border-radius: 8px; background: rgba(5, 16, 28, 0.45); color: var(--text); font: inherit; }
.snapshot-note-input:focus { border-color: var(--green); outline: none; }
.snapshot-keep { display: inline-flex; align-items: center; gap: 7px; color: var(--text); font-size: var(--copy-sm, 12px); cursor: pointer; }
.snapshot-keep input { accent-color: var(--green); }
.snapshot-keep small { color: var(--muted); font-size: 11px; }
@media (max-width: 720px) { .snapshot-note-label { flex-wrap: wrap; } .snapshot-note-input { flex-basis: 100%; } }
