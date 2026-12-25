import { reactive } from 'vue'
import * as ipc from '../ipc/client'
import type {
  Bootstrap,
  GameDetail,
  GameSummary,
  GetGameInput,
  GetGameResult,
  StorageStatus,
} from '../ipc/contracts'

/**
 * 前端状态只保留一份：
 * - selectedGameId 控制右侧详情；
 * - gamesById 存后端摘要，gameOrder 保持登记顺序；
 * - detailsById 按 gameId 缓存详情；
 * - snapshotsByScope 键为 bindingId + gameId（第二份实现云端后使用）；
 * - 任务展示状态单独由 state/tasks.ts 管理，避免两份状态分叉。
 * 编辑草稿由编辑组件独立持有，不写入这里。
 */
export interface LibraryState {
  selectedGameId: string | null
  gameOrder: string[]
  gamesById: Record<string, GameSummary>
  detailsById: Record<string, GameDetail>
  snapshotsByScope: Record<string, unknown[]>
  storage: StorageStatus
  loading: boolean
  fatalError: string | null
  fatalCode: string | null
  notice: string | null
  detailLoadingId: string | null
}

export interface LibraryDependencies {
  getBootstrap: () => Promise<Bootstrap>
  getGame: (input: GetGameInput) => Promise<GetGameResult>
}

const DISCONNECTED_STORAGE: StorageStatus = {
  state: 'DISCONNECTED',
  provider: null,
  message: '未连接网盘',
  connectedAt: null,
}

function emptyState(): LibraryState {
  return {
    selectedGameId: null,
    gameOrder: [],
    gamesById: {},
    detailsById: {},
    snapshotsByScope: {},
    storage: { ...DISCONNECTED_STORAGE },
    loading: false,
    fatalError: null,
    fatalCode: null,
    notice: null,
    detailLoadingId: null,
  }
}

export function createLibraryStore(overrides: Partial<LibraryDependencies> = {}) {
  const deps: LibraryDependencies = {
    getBootstrap: overrides.getBootstrap ?? ipc.getBootstrap,
    getGame: overrides.getGame ?? ipc.getGame,
  }
  const state = reactive<LibraryState>(emptyState())
  const detailRequests = new Map<string, Promise<void>>()

  function storeDetail(game: GameDetail): void {
    state.gamesById[game.gameId] = game
    state.detailsById[game.gameId] = game
    if (!state.gameOrder.includes(game.gameId)) state.gameOrder.push(game.gameId)
  }

  function setNotice(message: string | null): void {
    state.notice = message
  }

  function failure(error: unknown): { message: string; code: string | null } {
    return {
      message: ipc.errorText(error),
      code: error instanceof ipc.IpcBusinessError ? error.code : null,
    }
  }

  async function loadDetail(gameId: string, force = false): Promise<void> {
    if (!state.gamesById[gameId]) return
    if (!force && state.detailsById[gameId]) return
    const pending = detailRequests.get(gameId)
    if (pending) return pending

    state.detailLoadingId = gameId
    const request = (async () => {
      try {
        const result = await deps.getGame({ gameId })
        // 当前选择可能已经变化；详情仍按 gameId 缓存，不串到其他游戏。
        storeDetail(result.game)
      } catch (error) {
        const info = failure(error)
        state.notice = `读取“${state.gamesById[gameId]?.name ?? '游戏'}”详情失败：${info.message}`
      } finally {
        if (state.detailLoadingId === gameId) state.detailLoadingId = null
        detailRequests.delete(gameId)
      }
    })()
    detailRequests.set(gameId, request)
    return request
  }

  async function load(): Promise<Bootstrap | null> {
    state.loading = true
    state.fatalError = null
    state.fatalCode = null
    let loaded: Bootstrap | null = null
    try {
      const boot = await deps.getBootstrap()
      loaded = boot
      const nextOrder = boot.games.map((game) => game.gameId)
      const nextGames: Record<string, GameSummary> = {}
      for (const game of boot.games) nextGames[game.gameId] = game

      state.gameOrder = nextOrder
      state.gamesById = nextGames
      state.storage = boot.storage

      for (const gameId of Object.keys(state.detailsById)) {
        const summary = nextGames[gameId]
        const cachedDetail = state.detailsById[gameId]
        // 保存会递增 revision：旧详情即使还存在于内存，也已经被后端的新版本取代。
        if (!summary || !cachedDetail || cachedDetail.revision !== summary.revision) {
          delete state.detailsById[gameId]
        }
      }
      if (!state.selectedGameId || !nextGames[state.selectedGameId]) {
        state.selectedGameId = nextOrder[0] ?? null
      }
      if (state.selectedGameId) void loadDetail(state.selectedGameId)
    } catch (error) {
      const info = failure(error)
      state.fatalError = info.message
      state.fatalCode = info.code
    } finally {
      state.loading = false
    }
    return loaded
  }

  async function selectGame(gameId: string | null): Promise<void> {
    if (gameId !== null && !state.gamesById[gameId]) return
    state.selectedGameId = gameId
    if (gameId) await loadDetail(gameId)
  }

  async function refreshGame(gameId: string): Promise<GameDetail | null> {
    try {
      const result = await deps.getGame({ gameId })
      storeDetail(result.game)
      return result.game
    } catch (error) {
      state.notice = failure(error).message
      return null
    }
  }

  async function ensureDetail(gameId: string | null): Promise<void> {
    if (gameId) await loadDetail(gameId)
  }

  function forgetGame(gameId: string): void {
    delete state.gamesById[gameId]
    delete state.detailsById[gameId]
    state.gameOrder = state.gameOrder.filter((id) => id !== gameId)
    if (state.selectedGameId === gameId) {
      state.selectedGameId = state.gameOrder[0] ?? null
    }
  }

  return {
    state,
    load,
    selectGame,
    refreshGame,
    ensureDetail,
    forgetGame,
    setNotice,
    storeDetail,
    loadDetail,
  }
}

export type LibraryStore = ReturnType<typeof createLibraryStore>
