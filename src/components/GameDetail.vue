<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type {
  CloudSnapshotInfo,
  GameAction,
  GameDetail,
  PrimaryAction,
  RecoveryItem,
  SnapshotInfo,
  StorageStatus,
  TaskView,
} from '../ipc/contracts'
import UiIcon from './UiIcon.vue'
import { useBigPictureArt } from './useBigPictureArt'
import { formatBytes, formatDateTime, formatPlaytime, cloudSource } from '../utils/format'
import AutoBackupToggle from './AutoBackupToggle.vue'

const props = defineProps<{
  game: GameDetail
  storage: StorageStatus
  snapshots?: SnapshotInfo[]
  recoveryItems?: RecoveryItem[]
  localSavesLoading?: boolean
  localSavesLoaded?: boolean
  localSavesError?: string | null
  cloudSnapshots?: CloudSnapshotInfo[]
  cloudLoaded?: boolean
  cloudLoading?: boolean
  cloudError?: string | null
  operation?: string
  activeTask?: TaskView | null
}>()

const emit = defineEmits<{
  launch: [gameId: string]
  edit: [gameId: string]
  refreshCloud: [gameId: string]
  previewCloud: [gameId: string, snapshotId: string]
  openLocation: [gameId: string]
  unlink: [gameId: string]
  openLocalSaves: [gameId: string, local?: boolean]
  openStorage: []
  deleteGame: [gameId: string]
  cloudBackup: [gameId: string]
}>()

const moreOpen = ref(false)
const moreMenuStyle = ref<Record<string, string>>({})
const moreWrap = ref<HTMLElement | null>(null)
const moreButton = ref<HTMLButtonElement | null>(null)
const moreMenu = ref<HTMLElement | null>(null)
const connected = computed(() => props.storage.state === 'CONNECTED')
const recent = computed(() => [...(props.cloudSnapshots ?? [])]
  .sort((a,b) => Date.parse(b.createdAt) - Date.parse(a.createdAt)).slice(0, 3))
const { backdrop, logo } = useBigPictureArt(computed(() => [props.game]), computed(() => props.game), false)

watch(() => props.game.gameId, closeMenu)

const labels: Record<PrimaryAction, string> = {
  LAUNCH: '开始游戏',
  LAUNCH_ONLY: '开始游戏',
  START_NEW: '开始新游戏',
  RESTORE_AND_LAUNCH: '恢复并启动',
  RELINK: '重新关联',
  RUNNING: '运行中',
  CHOOSE_PROGRESS: '选择进度',
  CHECK_PATH: '检查路径',
  CONNECT_STORAGE: '重新连接网盘',
}

const primaryLabel = computed(() =>
  props.game.primaryAction === 'RUNNING' && props.game.processState === 'UNKNOWN'
    ? '运行状态待确认'
    : labels[props.game.primaryAction],
)
const primaryDisabled = computed(
  () =>
    props.game.primaryAction === 'RUNNING' ||
    Boolean(props.activeTask) ||
    !allows(props.game.primaryAction),
)

const primaryNote = computed(() => {
  switch (props.game.primaryAction) {
    case 'RUNNING':
      return props.game.processState === 'UNKNOWN'
        ? '无法确认游戏是否已退出，请先检查运行状态；GameHub 不会自动结束进程'
        : '游戏正在运行'
    case 'CHOOSE_PROGRESS':
      return '本地与云端进度不同，需要你选择要使用的版本'
    case 'CHECK_PATH':
      return '曾经有进度但当前找不到，需要检查存档位置'
    case 'RESTORE_AND_LAUNCH':
      return '先从云端恢复并核对，再启动游戏'
    case 'CONNECT_STORAGE':
      return '存档仅在云端，重新连接网盘后才能恢复'
    case 'START_NEW':
      return '本地存档已清空，可以从头开始'
    case 'RELINK':
      return '请重新选择本机游戏程序'
    default:
      return ''
  }
})

const localProgressText = computed(() => {
  switch (props.game.saveState) {
    case 'NOT_CONFIGURED':
      return '仅启动，未管理存档'
    case 'LOCAL':
      return `已登记 ${props.game.roots.length} 个位置`
    case 'NEW_GAME':
      return '已主动清空，等待开始新游戏'
    case 'OFFLOADED':
      return '仅云端保留'
    case 'MISSING':
      return '本地进度缺失'
    case 'UNKNOWN':
      return '本地进度待检查'
    default:
      return '未检查'
  }
})

const cloudText = computed(() => {
  if (props.storage.state !== 'CONNECTED') return '未连接'
  switch (props.game.cloudState) {
    case 'AVAILABLE':
      return '有可用备份'
    case 'NO_BACKUP':
      return '暂无备份'
    case 'UNKNOWN':
      return '待检查'
    default:
      return '未检查'
  }
})

const latestCloudBackupAt = computed(() => {
  if (props.cloudLoaded) return recent.value[0]?.createdAt ?? ''
  const fromSummary = props.game.cloudLatestBackupAt?.trim()
  if (fromSummary) return fromSummary
  const snapshots = props.cloudSnapshots ?? []
  if (!snapshots.length) return ''
  return snapshots
    .reduce((latest, snapshot) =>
      new Date(snapshot.createdAt).getTime() > new Date(latest.createdAt).getTime() ? snapshot : latest,
    )
    .createdAt
})
const backupTimeText = computed(() =>
  latestCloudBackupAt.value ? formatDateTime(latestCloudBackupAt.value) : '尚无备份',
)
const backupTimeHint = computed(() =>
  latestCloudBackupAt.value ? '最近一次成功校验的云端备份' : '首次云端备份后显示',
)
const playtimeText = computed(() => formatPlaytime(props.game.playtimeSeconds ?? 0))
const playtimeHint = computed(() =>
  props.game.lastPlayedAt
    ? `上次 ${formatDateTime(props.game.lastPlayedAt)}`
    : '从 GameHub 启动后开始统计',
)

const TRANSFER_TEXT: Record<string, string> = {
  BACKUP: '备份中',
  CLOUD_BACKUP: '上传中',
  RESTORE: '恢复中',
  RESTORE_AND_LAUNCH: '恢复中',
  CLEAR_LOCAL: '清空中',
  UNDO_CLEAR: '撤销中',
  DELETE_GAME: '删除中',
}
const transferText = computed(() => {
  const task = props.activeTask
  if (!task) return '空闲'
  if (task.state === 'WAITING_USER') return '等待核对'
  return TRANSFER_TEXT[task.action] ?? '处理中'
})
const transferHint = computed(() => {
  const task = props.activeTask
  if (!task) return '没有进行中的任务'
  if (task.state === 'WAITING_USER') return '稍后继续只读核对'
  if (task.action === 'CLOUD_BACKUP') return '正在上传并校验存档，请稍候…'
  return '正在执行，请稍候…'
})

const localSavesSummary = computed(() => {
  if (props.localSavesError) return '快照读取失败'
  if (props.localSavesLoading && !props.localSavesLoaded) return '正在读取…'
  if (!props.localSavesLoaded || !props.game.roots.length) return ''
  return props.snapshots?.length ? `${props.snapshots.length} 个本地快照` : ''
})

const glyph = computed(() => Array.from(props.game.name.trim())[0] ?? 'G')
function allows(action: GameAction): boolean {
  return props.game.allowedActions.includes(action)
}

function onPrimary(): void {
  if (primaryDisabled.value) return
  const action = props.game.primaryAction
  if (action === 'RELINK' || action === 'CHECK_PATH') {
    emit('edit', props.game.gameId)
    return
  }
  if (action === 'CONNECT_STORAGE') {
    emit('openStorage')
    return
  }
  if (action === 'RESTORE_AND_LAUNCH' || action === 'CHOOSE_PROGRESS') {
    emit('openLocalSaves', props.game.gameId)
    return
  }
  if (allows('LAUNCH') || action === 'LAUNCH_ONLY' || action === 'START_NEW') {
    emit('launch', props.game.gameId)
  }
}

const hasMoreActions = computed(() => allows('EDIT') || allows('OPEN_LOCATION') || allows('UNLINK') || allows('DELETE_GAME'))

watch(hasMoreActions, (has) => {
  if (!has) closeMenu()
})

function closeMenu(): void {
  moreOpen.value = false
}

/** 菜单位于 body（fixed 定位）并夹在视口内，避免被详情滚动容器裁切。 */
async function placeMoreMenu(): Promise<void> {
  await nextTick()
  const button = moreButton.value
  const menu = moreMenu.value
  if (!button || !menu) return
  const rect = button.getBoundingClientRect()
  const menuRect = menu.getBoundingClientRect()
  const gap = 6
  const margin = 8
  let left = rect.right - menuRect.width
  left = Math.max(margin, Math.min(left, window.innerWidth - menuRect.width - margin))
  let top = rect.bottom + gap
  if (top + menuRect.height > window.innerHeight - margin) top = rect.top - gap - menuRect.height
  top = Math.max(margin, Math.min(top, window.innerHeight - menuRect.height - margin))
  moreMenuStyle.value = { left: `${Math.round(left)}px`, top: `${Math.round(top)}px` }
}

function toggleMore(): void {
  moreOpen.value = !moreOpen.value
  if (moreOpen.value) {
    void placeMoreMenu().then(() => moreMenu.value?.querySelector('button')?.focus({ preventScroll: true }))
  }
}

function onWindowClick(event: MouseEvent): void {
  if (!moreOpen.value) return
  const target = event.target as Node | null
  if (target && (moreMenu.value?.contains(target) || moreWrap.value?.contains(target))) return
  closeMenu()
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (!moreOpen.value) return
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    const buttons = Array.from(moreMenu.value?.querySelectorAll('button') ?? [])
    const index = buttons.findIndex(item => item === document.activeElement)
    event.preventDefault()
    buttons[(index + buttons.length + (event.key === 'ArrowDown' ? 1 : -1)) % buttons.length]?.focus()
    return
  }
  if (event.key !== 'Escape' && event.key !== 'Tab') return
  closeMenu()
  moreButton.value?.focus()
}

function onViewportChange(): void {
  // 滚动 / 缩放时浮层仍锚定在“更多”按钮：重新定位而不是把菜单关掉。
  // （浏览器在点击前把菜单项滚入视口时会触发 scroll，直接关闭会让点击落空。）
  if (moreOpen.value) void placeMoreMenu()
}

onMounted(() => {
  window.addEventListener('click', onWindowClick)
  window.addEventListener('keydown', onWindowKeydown)
  window.addEventListener('resize', onViewportChange)
  window.addEventListener('scroll', onViewportChange, true)
})

onBeforeUnmount(() => {
  window.removeEventListener('click', onWindowClick)
  window.removeEventListener('keydown', onWindowKeydown)
  window.removeEventListener('resize', onViewportChange)
  window.removeEventListener('scroll', onViewportChange, true)
})

function pick(action: 'edit' | 'location' | 'unlink' | 'delete'): void {
  closeMenu()
  if (action === 'edit') emit('edit', props.game.gameId)
  else if (action === 'location') emit('openLocation', props.game.gameId)
  else if (action === 'delete') emit('deleteGame', props.game.gameId)
  else emit('unlink', props.game.gameId)
}
</script>

<template>
  <article class="game-detail">
    <div class="hero">
      <img
        v-if="backdrop.url"
        class="hero-poster"
        :src="backdrop.url"
        :style="{ objectPosition: backdrop.position }"
        alt=""
        draggable="false"
      />
      <div v-else class="hero-fallback" aria-hidden="true">
        <span class="hero-orbit"></span>
        <span class="hero-letter">{{ glyph }}</span>
      </div>
      <div class="hero-shade"></div>
      <div class="hero-content">
        <img v-if="logo" :src="logo" class="desktop-logo" alt="" />
        <h1 :class="{ 'has-logo': logo }" :title="game.name">{{ game.name }}</h1>
        <div class="desktop-meta">
          <span :title="playtimeHint"><UiIcon name="clock" /><b data-testid="playtime-total">{{ playtimeText }}</b></span>
          <span v-if="game.lastPlayedAt"><UiIcon name="history" />上次游玩 {{ formatDateTime(game.lastPlayedAt) }}</span>
        </div>
        <div class="hero-actions">
          <button
            class="btn btn-primary btn-launch"
            :class="{ 'is-disabled': primaryDisabled }"
            type="button"
            :disabled="primaryDisabled"
            @click="onPrimary"
          >
            <svg v-if="game.primaryAction === 'RUNNING'" viewBox="0 0 24 24" width="17" height="17" fill="none" aria-hidden="true">
              <rect x="7" y="6" width="3.5" height="12" rx="1" fill="currentColor" /><rect x="13.5" y="6" width="3.5" height="12" rx="1" fill="currentColor" />
            </svg>
            <svg v-else-if="game.primaryAction === 'START_NEW' || game.primaryAction === 'RESTORE_AND_LAUNCH'" viewBox="0 0 24 24" width="17" height="17" fill="none" aria-hidden="true">
              <path d="M12 5v14M5 12h14" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" />
            </svg>
            <svg v-else viewBox="0 0 24 24" width="17" height="17" aria-hidden="true">
              <path d="M8 5.8v12.4a.8.8 0 0 0 1.2.7l10.1-6.2a.8.8 0 0 0 0-1.4L9.2 5.1A.8.8 0 0 0 8 5.8Z" fill="currentColor" />
            </svg>
            {{ primaryLabel }}
          </button>
          <button v-if="!['RESTORE_AND_LAUNCH','CHOOSE_PROGRESS'].includes(game.primaryAction)" class="btn desktop-saves" type="button" @click="emit('openLocalSaves', game.gameId)"><UiIcon name="history" />备份与恢复</button>
          <div v-if="hasMoreActions" ref="moreWrap" class="more-wrap">
            <button ref="moreButton" class="btn desktop-more" type="button" aria-label="更多操作" :aria-expanded="moreOpen" aria-haspopup="menu" @click="toggleMore"><UiIcon name="more" /></button>
          </div>
        </div>
        <p v-if="primaryNote" class="desktop-warning">{{ primaryNote }}</p>
      </div>
    </div>
    <section class="desktop-content">
      <div class="save-overview">
        <button class="save-tile" type="button" :title="game.roots.map(root => root.path).join('\n')" @click="emit('openLocalSaves', game.gameId, true)">
          <UiIcon name="drive" />
          <span><strong>本地存档</strong><small>{{ localProgressText }}<template v-if="localSavesSummary"> · {{ localSavesSummary }}</template></small></span>
          <UiIcon name="chevron" />
        </button>
        <AutoBackupToggle v-if="game.roots.length" :game-id="game.gameId" :connected="connected" />
        <button v-else class="save-tile" type="button" :disabled="!allows('EDIT')" @click="emit('edit', game.gameId)"><UiIcon name="folder" /><span><strong>配置存档位置</strong><small>登记目录后可备份游戏进度</small></span><UiIcon name="plus" /></button>
      </div>
      <slot />
      <section class="recent-backups" aria-label="最近云备份">
        <div class="recent-heading">
          <h2>最近云备份</h2>
          <span v-if="operation">{{ operation }}</span>
          <span v-else-if="activeTask" data-testid="transfer-status" :title="transferHint">{{ transferText }}</span>
          <div v-if="connected" class="recent-actions">
            <button type="button" class="btn btn-quiet" :disabled="cloudLoading || Boolean(operation)" title="刷新云端列表" aria-label="刷新云端列表" @click="emit('refreshCloud', game.gameId)"><UiIcon name="refresh" :class="{ rotating: cloudLoading }" /></button>
            <button v-if="allows('CLOUD_BACKUP')" class="btn btn-secondary" type="button" :disabled="Boolean(operation || activeTask)" data-testid="quick-cloud-backup" @click="emit('cloudBackup', game.gameId)"><UiIcon name="upload" />立即备份</button>
          </div>
          <button v-else-if="game.primaryAction !== 'CONNECT_STORAGE'" type="button" class="btn btn-secondary" @click="emit('openStorage')">连接网盘</button>
        </div>
        <p v-if="cloudError" class="form-error" role="alert">{{ cloudError }}</p>
        <template v-if="connected && recent.length">
          <div v-for="(snapshot,index) in recent" :key="snapshot.snapshotId" class="recent-line">
            <span><UiIcon name="cloud" />{{ formatDateTime(snapshot.createdAt) }}<em v-if="index === 0">最新</em></span>
            <span>{{ cloudSource(snapshot.snapshotId) }}</span><span>{{ formatBytes(snapshot.totalBytes) }}</span>
            <button class="btn btn-quiet" type="button" :disabled="Boolean(operation || activeTask || cloudLoading) || game.processState !== 'STOPPED' || game.installState !== 'INSTALLED'" @click="emit('previewCloud', game.gameId, snapshot.snapshotId)"><UiIcon name="history" />恢复</button>
          </div>
        </template>
        <div v-else-if="latestCloudBackupAt" class="recent-line summary-line">
          <span><UiIcon name="saved" /><time data-testid="backup-time">{{ backupTimeText }}</time><span class="summary-caption">{{ backupTimeHint }}</span></span>
          <button v-if="connected" class="btn btn-quiet" type="button" @click="emit('openLocalSaves', game.gameId)">查看历史<UiIcon name="chevron" /></button>
        </div>
        <div v-else class="recent-placeholder"><UiIcon name="cloud" />{{ cloudLoading ? '正在读取云端列表…' : !connected ? '连接网盘后可在这里查看云端备份' : cloudLoaded || game.cloudState === 'NO_BACKUP' ? '还没有云备份' : cloudText }}
          <button v-if="connected && !cloudLoaded && !cloudLoading && game.cloudState === 'UNKNOWN'" type="button" class="text-button" @click="emit('refreshCloud', game.gameId)">读取云端记录</button>
        </div>
      </section>
    </section>

    <Teleport to="body">
      <div v-if="moreOpen && hasMoreActions" ref="moreMenu" class="more-menu more-menu-floating" role="menu" :style="moreMenuStyle">
        <button v-if="allows('EDIT')" type="button" role="menuitem" @click="pick('edit')">编辑游戏</button>
        <button v-if="allows('OPEN_LOCATION')" type="button" role="menuitem" @click="pick('location')">{{ game.installState === 'INSTALLED' ? '打开程序位置' : '打开登记位置' }}</button>
        <button v-if="allows('UNLINK')" type="button" role="menuitem" @click="pick('unlink')">移出列表</button>
        <button v-if="allows('DELETE_GAME')" class="danger-item" type="button" role="menuitem" @click="pick('delete')">删除游戏…</button>
      </div>
    </Teleport>
  </article>
</template>
