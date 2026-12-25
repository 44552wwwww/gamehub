<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import ActionDialog from './components/ActionDialog.vue'
import GameDetail from './components/GameDetail.vue'
import GameEditor from './components/GameEditor.vue'
import GameList from './components/GameList.vue'
import StorageDialog from './components/StorageDialog.vue'
import TaskStrip from './components/TaskStrip.vue'
import * as ipc from './ipc/client'
import type {
  GameDetail as GameDetailModel,
  GameSummary,
  TaskChangedEvent,
  TaskView,
} from './ipc/contracts'
import { createLibraryStore } from './state/library'
import { createTaskStore } from './state/tasks'

const store = createLibraryStore()
const { state } = store
const taskStore = createTaskStore({ getTask: (taskId) => ipc.getTask({ taskId }) })

const editor = ref<{ key: number; gameId: string | null; game: GameDetailModel | null } | null>(null)
const unlinkTarget = ref<{ gameId: string; name: string } | null>(null)
const storageOpen = ref(false)
const unlinking = ref(false)

const selectedGame = computed<GameSummary | null>(() =>
  state.selectedGameId ? (state.gamesById[state.selectedGameId] ?? null) : null,
)
const selectedDetail = computed<GameDetailModel | null>(() =>
  state.selectedGameId ? (state.detailsById[state.selectedGameId] ?? null) : null,
)
const allTasks = computed<TaskView[]>(() => Object.values(taskStore.state.tasksById))
const activeTasks = computed<TaskView[]>(() =>
  allTasks.value.filter((task) => task.state !== 'FINISHED'),
)
let unlistenTasks: UnlistenFn | null = null
const storageLabel = computed(() => {
  switch (state.storage.state) {
    case 'CONNECTED':
      return '网盘：已连接'
    case 'NEEDS_AUTH':
      return '网盘：需重新授权'
    case 'ERROR':
      return '网盘：连接异常'
    default:
      return '网盘：未连接'
  }
})

onMounted(async () => {
  // 先发起事件订阅，再拉取快照；taskStore 按 taskId + seq 合并，缺失序号会重新核对。
  const subscription = listen<TaskChangedEvent>('taskChanged', (event) => {
    void taskStore.applyEvent(event.payload)
  }).catch(() => null)
  await reloadLibrary()
  unlistenTasks = await subscription
})

onBeforeUnmount(() => {
  unlistenTasks?.()
})

async function reloadLibrary() {
  const boot = await store.load()
  if (boot) taskStore.applyBootstrap(boot.tasks)
  return boot
}

async function openAdd(): Promise<void> {
  store.setNotice(null)
  editor.value = { key: Date.now(), gameId: null, game: null }
}

async function openEdit(gameId: string): Promise<void> {
  store.setNotice(null)
  let game = state.detailsById[gameId]
  if (!game) {
    game = (await store.refreshGame(gameId)) ?? undefined
  }
  if (game) editor.value = { key: Date.now(), gameId, game }
}

async function onSaved(gameId: string): Promise<void> {
  editor.value = null
  await reloadLibrary()
  // 编辑已有游戏时 detailsById 里可能还是旧详情；保存后强制取一次，避免标题、海报、存档根停留在旧值。
  await store.refreshGame(gameId)
  await store.selectGame(gameId)
  store.setNotice('游戏已保存到本地库')
}

async function onLaunch(gameId: string): Promise<void> {
  try {
    const result = await ipc.launchGame({ gameId, requestId: ipc.createRequestId() })
    await store.refreshGame(gameId)
    store.setNotice(result.launched ? '游戏已启动' : '没有启动游戏，请查看当前状态')
  } catch (error) {
    store.setNotice(ipc.errorText(error))
  }
}

async function onOpenLocation(gameId: string): Promise<void> {
  try {
    await ipc.openLocation({ gameId })
  } catch (error) {
    store.setNotice(ipc.errorText(error))
  }
}

function askUnlink(gameId: string): void {
  const game = state.gamesById[gameId]
  if (game) unlinkTarget.value = { gameId, name: game.name }
}

async function confirmUnlink(): Promise<void> {
  const target = unlinkTarget.value
  if (!target) return
  unlinking.value = true
  try {
    await ipc.unlinkGame({ gameId: target.gameId, requestId: ipc.createRequestId() })
    store.forgetGame(target.gameId)
    unlinkTarget.value = null
    await reloadLibrary()
    store.setNotice(`已将“${target.name}”移出列表；游戏文件和存档没有被删除`)
  } catch (error) {
    store.setNotice(ipc.errorText(error))
    unlinkTarget.value = null
  } finally {
    unlinking.value = false
  }
}
</script>

<template>
  <div class="app-shell">
    <header class="topbar">
      <button class="brand" type="button" aria-label="GameHub 首页" @click="store.selectGame(state.gameOrder[0] ?? null)">
        <span class="brand-mark" aria-hidden="true">
          <svg viewBox="0 0 24 24" width="19" height="19" fill="none">
            <path d="M7.5 8.2h9a3.5 3.5 0 0 1 3.4 2.7l1 4.3a2.3 2.3 0 0 1-4 2l-2-1.7h-5.8l-2 1.7a2.3 2.3 0 0 1-4-2l1-4.3a3.5 3.5 0 0 1 3.4-2.7Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" />
            <path d="M8 11.5v3M6.5 13h3M15.5 12h.01M17.5 14h.01" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
          </svg>
        </span>
        <span>Game<span class="brand-accent">Hub</span></span>
      </button>

      <div class="top-actions">
        <button class="btn btn-quiet" type="button" data-testid="add-game" @click="openAdd">
          <span aria-hidden="true">＋</span> 添加游戏
        </button>
        <button class="btn btn-quiet" type="button" @click="storageOpen = true">
          <span aria-hidden="true">☁</span> 从网盘找回
        </button>
        <button
          class="storage-chip"
          :class="`is-${state.storage.state.toLowerCase()}`"
          type="button"
          :title="state.storage.message"
          @click="storageOpen = true"
        >
          <span class="status-dot" aria-hidden="true"></span>{{ storageLabel }}
        </button>
      </div>
    </header>

    <div v-if="state.loading && !state.gameOrder.length" class="center-state" role="status">
      <div class="loader" aria-hidden="true"></div>
      <p>正在读取本地游戏库…</p>
    </div>

    <main v-else-if="state.fatalError" class="center-state center-state-error" role="alert">
      <div class="error-badge" aria-hidden="true">!</div>
      <h1>无法读取本地游戏库</h1>
      <p>{{ state.fatalError }}</p>
      <p class="muted">为避免覆盖已有数据，GameHub 没有创建空库。请修复或恢复数据文件后重试。</p>
      <button class="btn btn-primary" type="button" @click="reloadLibrary()">重试读取</button>
    </main>

    <main v-else-if="!state.gameOrder.length" class="empty-library">
      <div class="empty-orbit orbit-one" aria-hidden="true"></div>
      <div class="empty-orbit orbit-two" aria-hidden="true"></div>
      <div class="empty-card">
        <div class="empty-art" aria-hidden="true">
          <svg viewBox="0 0 160 112" width="160" height="112" fill="none">
            <rect x="18" y="17" width="124" height="78" rx="18" fill="url(#gh-empty-fill)" stroke="#5B86C8" stroke-opacity=".42" />
            <path d="M54 56h20M64 46v20" stroke="#86F5B5" stroke-width="5" stroke-linecap="round" />
            <circle cx="103" cy="48" r="3.5" fill="#7BC0FF" />
            <circle cx="112" cy="62" r="3.5" fill="#F7C96A" />
            <circle cx="98" cy="67" r="3.5" fill="#B197FF" />
            <defs>
              <linearGradient id="gh-empty-fill" x1="20" y1="20" x2="140" y2="96" gradientUnits="userSpaceOnUse">
                <stop stop-color="#183665" /><stop offset="1" stop-color="#101F3A" />
              </linearGradient>
            </defs>
          </svg>
        </div>
        <p class="eyebrow">你的本地游戏库</p>
        <h1>把常玩的游戏，放在一个地方</h1>
        <p class="empty-copy">选择 Windows 游戏程序，登记存档位置。GameHub 只在本机管理，不接入任何游戏平台账号。</p>
        <button class="btn btn-primary btn-large" type="button" @click="openAdd">
          <span aria-hidden="true">＋</span> 添加游戏
        </button>
      </div>
    </main>

    <main v-else class="workspace">
      <GameList
        :games="state.gameOrder.map((id) => state.gamesById[id]).filter((game): game is GameSummary => Boolean(game))"
        :selected-id="state.selectedGameId"
        :tasks="activeTasks"
        @select="store.selectGame"
        @edit="openEdit"
        @change-icon="openEdit"
      />
      <section class="detail-pane" aria-live="polite">
        <TaskStrip v-if="allTasks.length" :tasks="allTasks" />
        <div v-if="state.detailLoadingId === state.selectedGameId && !selectedDetail" class="detail-loading">
          <div class="skeleton skeleton-hero"></div>
          <div class="skeleton skeleton-line wide"></div>
          <div class="skeleton skeleton-line"></div>
        </div>
        <GameDetail
          v-else-if="selectedDetail"
          :key="selectedDetail.gameId"
          :game="selectedDetail"
          :storage="state.storage"
          @launch="onLaunch"
          @edit="openEdit"
          @change-poster="openEdit"
          @open-location="onOpenLocation"
          @unlink="askUnlink"
        />
        <div v-else-if="selectedGame" class="detail-loading" role="status">
          <p class="muted">正在读取“{{ selectedGame.name }}”的详情…</p>
        </div>
      </section>
    </main>

    <Transition name="toast">
      <div v-if="state.notice" class="toast" role="status">
        <span>{{ state.notice }}</span>
        <button type="button" aria-label="关闭提示" @click="store.setNotice(null)">×</button>
      </div>
    </Transition>

    <GameEditor
      v-if="editor"
      :key="editor.key"
      :game="editor.game"
      @saved="onSaved"
      @cancel="editor = null"
    />

    <ActionDialog
      v-if="unlinkTarget"
      :open="true"
      title="移出游戏列表？"
      :description="`将“${unlinkTarget.name}”移出本机登记。不会删除游戏程序、存档或云端历史，已经保存的配图会保留。`"
      confirm-label="移出列表"
      :danger="true"
      :busy="unlinking"
      @confirm="confirmUnlink"
      @cancel="unlinkTarget = null"
    />
    <StorageDialog :open="storageOpen" :storage="state.storage" @close="storageOpen = false" />
  </div>
</template>
