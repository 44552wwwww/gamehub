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
import { formatBytes, formatDateTime } from '../utils/format'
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
  activeTask?: TaskView | null
}>()

const emit = defineEmits<{
  launch: [gameId: string]
  edit: [gameId: string]
  changePoster: [gameId: string]
  openLocation: [gameId: string]
  unlink: [gameId: string]
  openLocalSaves: [gameId: string]
  openStorage: []
  deleteGame: [gameId: string]
  cloudBackup: [gameId: string]
}>()

const moreOpen = ref(false)
const moreMenuStyle = ref<Record<string, string>>({})
const moreWrap = ref<HTMLElement | null>(null)
const moreButton = ref<HTMLButtonElement | null>(null)
const moreMenu = ref<HTMLElement | null>(null)
const expandedPaths = ref(new Set<string>())

watch(
  () => props.game.gameId,
  () => {
    closeMenu()
    expandedPaths.value = new Set()
  },
)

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
    props.game.primaryAction === 'CHOOSE_PROGRESS' ||
    props.game.primaryAction === 'CHECK_PATH',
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
      return `${props.game.roots.length} 个存档位置已登记`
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
function formatPlaytime(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds))
  if (safe < 60) return safe > 0 ? `${safe} 秒` : '尚无记录'
  const hours = Math.floor(safe / 3600)
  const minutes = Math.floor((safe % 3600) / 60)
  if (hours > 0) return minutes > 0 ? `${hours} 小时 ${minutes} 分钟` : `${hours} 小时`
  return `${minutes} 分钟`
}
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

const latestSnapshot = computed(() => {
  const snapshots = props.snapshots ?? []
  if (!snapshots.length) return null
  return snapshots.reduce((latest, snapshot) =>
    new Date(snapshot.createdAt).getTime() > new Date(latest.createdAt).getTime() ? snapshot : latest,
  )
})

const localSnapshotCount = computed(() => props.snapshots?.length ?? 0)
const recoveryCount = computed(() => props.recoveryItems?.filter((item) => item.status === 'AVAILABLE').length ?? 0)

/** 详情中的本地存档摘要：只呈现本机快照与恢复项，绝不借用/伪造云端状态。 */
const localSavesSummary = computed(() => {
  if (props.localSavesError) return '本地存档列表读取失败，可打开后重试'
  if (props.localSavesLoading && !props.localSavesLoaded) return '正在读取本地存档…'
  if (!props.localSavesLoaded) return '打开后读取本机快照与可撤销恢复项'
  const parts: string[] = []
  parts.push(localSnapshotCount.value ? `${localSnapshotCount.value} 个本地快照` : '尚无本地快照')
  if (latestSnapshot.value) {
    parts.push(
      `最近 ${formatDateTime(latestSnapshot.value.createdAt)} · ${formatBytes(latestSnapshot.value.totalBytes)} · ${latestSnapshot.value.fileCount} 个文件`,
    )
  }
  if (recoveryCount.value) parts.push(`${recoveryCount.value} 个可撤销清空`)
  return parts.join(' · ')
})

const glyph = computed(() => Array.from(props.game.name.trim())[0] ?? 'G')
const posterPosition = computed(
  () => `${Math.round(props.game.posterFocus.x * 100)}% ${Math.round(props.game.posterFocus.y * 100)}%`,
)

function allows(action: GameAction): boolean {
  return props.game.allowedActions.includes(action)
}

function onPrimary(): void {
  if (primaryDisabled.value) return
  const action = props.game.primaryAction
  if (action === 'RELINK') {
    emit('edit', props.game.gameId)
    return
  }
  if (action === 'CONNECT_STORAGE') {
    emit('openStorage')
    return
  }
  if (action === 'RESTORE_AND_LAUNCH' || action === 'CHOOSE_PROGRESS' || action === 'CHECK_PATH') {
    emit('openLocalSaves', props.game.gameId)
    return
  }
  if (allows('LAUNCH') || action === 'LAUNCH_ONLY' || action === 'START_NEW') {
    emit('launch', props.game.gameId)
  }
}

function togglePath(key: string): void {
  const next = new Set(expandedPaths.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  expandedPaths.value = next
}

const hasMoreActions = computed(() => allows('EDIT') || allows('OPEN_LOCATION') || allows('UNLINK'))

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
  if (moreOpen.value) void placeMoreMenu()
}

function onWindowClick(event: MouseEvent): void {
  if (!moreOpen.value) return
  const target = event.target as Node | null
  if (target && (moreMenu.value?.contains(target) || moreWrap.value?.contains(target))) return
  closeMenu()
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (event.key !== 'Escape' || !moreOpen.value) return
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

function pick(action: 'edit' | 'location' | 'unlink'): void {
  closeMenu()
  if (action === 'edit') emit('edit', props.game.gameId)
  else if (action === 'location') emit('openLocation', props.game.gameId)
  else emit('unlink', props.game.gameId)
}
</script>

<template>
  <article class="game-detail">
    <div class="hero">
      <img
        v-if="game.posterUrl"
        class="hero-poster"
        :src="game.posterUrl"
        :style="{ objectPosition: posterPosition }"
        alt=""
        draggable="false"
      />
      <div v-else class="hero-fallback" aria-hidden="true">
        <span class="hero-orbit"></span>
        <span class="hero-letter">{{ glyph }}</span>
      </div>
      <div class="hero-shade"></div>
      <div class="hero-content">
        <div class="hero-tags">
          <span class="tag" :class="game.installState === 'INSTALLED' ? 'tag-ready' : 'tag-warn'">
            {{ game.installState === 'INSTALLED' ? '本机可启动' : '程序缺失' }}
          </span>
          <span v-if="game.processState === 'RUNNING'" class="tag tag-live"><i></i>运行中</span>
          <span v-else-if="game.processState === 'UNKNOWN'" class="tag tag-warn">运行状态待确认</span>
        </div>
        <h1>{{ game.name }}</h1>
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
          <span v-if="primaryNote" class="primary-note">{{ primaryNote }}</span>
        </div>
      </div>
    </div>

    <div v-if="game.installState === 'MISSING'" class="relink-banner">
      <span class="banner-icon" aria-hidden="true">!</span>
      <div>
        <strong>找不到已登记的游戏程序</strong>
        <p>游戏文件可能已移动或卸载。重新选择本机程序后，存档规则和配图会保留。</p>
      </div>
      <button v-if="allows('EDIT')" class="btn btn-secondary btn-small" type="button" @click="emit('edit', game.gameId)">重新关联</button>
    </div>

    <section class="detail-body">
      <div class="status-grid">
        <div class="status-card">
          <div class="status-label">
            <span class="status-icon status-icon-green" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><path d="M4 8.5c0-1 .7-1.8 1.7-1.9l2.8-.3c.7-.1 1.3.2 1.8.7l1 1.1h6.9A1.8 1.8 0 0 1 20 9.9v7.3a1.8 1.8 0 0 1-1.8 1.8H5.8A1.8 1.8 0 0 1 4 17.2V8.5Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" /><path d="M4.3 10h15.4" stroke="currentColor" stroke-width="1.6" /></svg>
            </span>
            本地进度
          </div>
          <strong>{{ localProgressText }}</strong>
          <span v-if="game.roots.length" class="muted">{{ game.roots.length }} 个已登记位置</span>
          <span v-else class="muted">没有配置存档规则</span>
        </div>
        <div
          class="status-card status-card-clickable"
          role="button"
          tabindex="0"
          :aria-label="`打开 ${game.name} 的备份与恢复`"
          @click="emit('openLocalSaves', game.gameId)"
          @keydown.enter.prevent="emit('openLocalSaves', game.gameId)"
          @keydown.space.prevent="emit('openLocalSaves', game.gameId)"
        >
          <div class="status-label">
            <span class="status-icon status-icon-blue" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><path d="M7.4 18.2a4.2 4.2 0 0 1-.5-8.4A5.6 5.6 0 0 1 17.6 10a4.1 4.1 0 1 1-.3 8.2H7.4Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" /></svg>
            </span>
            云端备份
          </div>
          <strong>{{ cloudText }}</strong>
          <span class="muted">{{ storage.state === 'CONNECTED' ? (storage.provider ?? '') : '尚未连接真实网盘' }}</span>
          <button
            v-if="allows('CLOUD_BACKUP') && storage.state === 'CONNECTED'"
            class="btn btn-primary btn-small status-card-action"
            type="button"
            data-testid="quick-cloud-backup"
            @click.stop="emit('cloudBackup', game.gameId)"
          >
            备份到云端
          </button>
        </div>
        <div class="status-card">
          <div class="status-label">
            <span class="status-icon status-icon-violet" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><path d="M12 7v5l3 2" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" /><circle cx="12" cy="12" r="8.2" stroke="currentColor" stroke-width="1.6" /></svg>
            </span>
            备份时间
          </div>
          <strong data-testid="backup-time">{{ backupTimeText }}</strong>
          <span class="muted">{{ backupTimeHint }}</span>
        </div>
        <div class="status-card">
          <div class="status-label">
            <span class="status-icon status-icon-green" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><circle cx="12" cy="12" r="8.2" stroke="currentColor" stroke-width="1.6" /><path d="M12 7.5V12l3 1.8" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" /></svg>
            </span>
            游戏时长
          </div>
          <strong data-testid="playtime-total">{{ playtimeText }}</strong>
          <span class="muted">{{ playtimeHint }}</span>
        </div>
        <div class="status-card">
          <div class="status-label">
            <span class="status-icon status-icon-amber" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><path d="M5 12h14M13 6l6 6-6 6" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" /></svg>
            </span>
            传输状态
          </div>
          <strong data-testid="transfer-status">{{ transferText }}</strong>
          <span class="muted">{{ transferHint }}</span>
        </div>
      </div>

      <div class="info-panel">
        <div class="info-row">
          <span class="info-key">游戏程序</span>
          <button
            class="path-button"
            :class="{ expanded: expandedPaths.has('program') }"
            type="button"
            :title="game.programPath"
            @click="togglePath('program')"
          >
            <span>{{ game.programPath }}</span>
            <svg viewBox="0 0 20 20" width="14" height="14" fill="none" aria-hidden="true"><path d="m6 8 4 4 4-4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" /></svg>
          </button>
        </div>
        <div v-for="root in game.roots" :key="root.rootId" class="info-row">
          <span class="info-key">{{ root.kind === 'DIRECTORY' ? '存档目录' : '存档文件' }}</span>
          <button
            class="path-button"
            :class="{ expanded: expandedPaths.has(root.rootId) }"
            type="button"
            :title="root.path"
            @click="togglePath(root.rootId)"
          >
            <span>{{ root.path }}</span>
            <svg viewBox="0 0 20 20" width="14" height="14" fill="none" aria-hidden="true"><path d="m6 8 4 4 4-4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" /></svg>
          </button>
        </div>
        <div v-if="!game.roots.length" class="info-row info-row-muted">
          <span class="info-key">存档规则</span>
          <span>未登记存档位置，GameHub 只负责启动游戏，不读取或改动存档。</span>
        </div>
      </div>

      <AutoBackupToggle :game-id="game.gameId" />

      <section class="local-saves-entry" aria-labelledby="local-saves-entry-title">
        <div class="local-saves-entry-copy">
          <div class="local-saves-entry-head">
            <span class="status-icon status-icon-green" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="17" height="17" fill="none"><path d="M5 7.2A2.2 2.2 0 0 1 7.2 5h7.9L19 8.9v7.9a2.2 2.2 0 0 1-2.2 2.2H7.2A2.2 2.2 0 0 1 5 16.8V7.2Z" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" /><path d="M8.5 5v4.2h6V5M8.5 19v-5.6h7V19" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" /></svg>
            </span>
            <div>
              <h2 id="local-saves-entry-title">备份与恢复</h2>
              <p class="local-saves-entry-scope">本地快照与云端备份</p>
            </div>
          </div>
          <p class="local-saves-entry-summary" data-testid="local-saves-summary">{{ localSavesSummary }}</p>
          <p class="local-saves-entry-note">上传云备份只新增云端快照，不会删除本地存档</p>
        </div>
        <button class="btn btn-quiet-bordered btn-small" type="button" @click="emit('openLocalSaves', game.gameId)">打开备份与恢复</button>
      </section>

      <div class="detail-footer">
        <div class="detail-footer-left">
          <button v-if="allows('CHANGE_POSTER')" class="btn btn-secondary" type="button" @click="emit('changePoster', game.gameId)">更换海报</button>
          <button v-if="allows('EDIT')" class="btn btn-quiet-bordered" type="button" @click="emit('edit', game.gameId)">编辑游戏</button>
          <button
            v-if="allows('DELETE_GAME')"
            class="btn btn-danger btn-small delete-game-trigger"
            type="button"
            title="删除游戏本体、本地登记存档与卡片；云端/本地备份保留"
            @click="emit('deleteGame', game.gameId)"
          >
            删除游戏…
          </button>
        </div>
        <div v-if="hasMoreActions" ref="moreWrap" class="more-wrap">
          <button ref="moreButton" class="btn btn-quiet-bordered" type="button" :aria-expanded="moreOpen" aria-haspopup="menu" @click="toggleMore">
            更多 <span aria-hidden="true">⌄</span>
          </button>
        </div>
      </div>
    </section>

    <Teleport to="body">
      <div v-if="moreOpen && hasMoreActions" ref="moreMenu" class="more-menu more-menu-floating" role="menu" :style="moreMenuStyle">
        <button v-if="allows('EDIT')" type="button" role="menuitem" @click="pick('edit')">编辑游戏与外观</button>
        <button v-if="allows('OPEN_LOCATION')" type="button" role="menuitem" @click="pick('location')">{{ game.installState === 'INSTALLED' ? '打开程序位置' : '打开登记位置' }}</button>
        <button v-if="allows('UNLINK')" class="danger-item" type="button" role="menuitem" @click="pick('unlink')">移出列表</button>
      </div>
    </Teleport>
  </article>
</template>
