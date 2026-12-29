import { reactive } from 'vue'
import * as ipc from '../ipc/client'
import type {
  Bootstrap,
  CloudSnapshotInfo,
  GameDetail,
  GameSummary,
  GetGameInput,
  GetGameResult,
  ListRecoveryItemsResult,
  ListCloudSnapshotsResult,
  ListSnapshotsResult,
  GameProcessStatus,
  RecoveryItem,
  SnapshotInfo,
  StorageStatus,
} from '../ipc/contracts'

/**
 * 前端状态只保留一份：
 * - selectedGameId 控制右侧详情；
 * - gamesById 存后端摘要，gameOrder 保持登记顺序；
 * - detailsById 按 gameId 缓存详情；
 * - snapshotsByScope 键为 bindingId + gameId（第二份实现云端后使用）；
 * - 本地受管快照与可撤销恢复项按 gameId 单独缓存（只来自本地，不代表网盘）；
 * - 任务展示状态单独由 state/tasks.ts 管理，避免两份状态分叉。
 * 编辑草稿由编辑组件独立持有，不写入这里。
 */
export interface LibraryState {
  selectedGameId: string | null
  gameOrder: string[]
  gamesById: Record<string, GameSummary>
  detailsById: Record<string, GameDetail>
  detailErrorByGame: Record<string, string>
  snapshotsByScope: Record<string, unknown[]>
  snapshotsByGame: Record<string, SnapshotInfo[]>
  recoveryByGame: Record<string, RecoveryItem[]>
  localSavesLoadingByGame: Record<string, boolean>
  localSavesLoadedByGame: Record<string, boolean>
  localSavesErrorByGame: Record<string, string | null>
  cloudSnapshotsByGame: Record<string, CloudSnapshotInfo[]>
  cloudSnapshotsLoadingByGame: Record<string, boolean>
  cloudSnapshotsLoadedByGame: Record<string, boolean>
  cloudSnapshotsErrorByGame: Record<string, string | null>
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
  listSnapshots: (input: { gameId: string }) => Promise<ListSnapshotsResult>
  listRecoveryItems: (input: { gameId: string; includeUndone?: boolean }) => Promise<ListRecoveryItemsResult>
  listCloudSnapshots: (input: { gameId: string; bindingId?: string | null }) => Promise<ListCloudSnapshotsResult>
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
    detailErrorByGame: {},
    snapshotsByScope: {},
    snapshotsByGame: {},
    recoveryByGame: {},
    localSavesLoadingByGame: {},
    localSavesLoadedByGame: {},
    localSavesErrorByGame: {},
    cloudSnapshotsByGame: {},
    cloudSnapshotsLoadingByGame: {},
    cloudSnapshotsLoadedByGame: {},
    cloudSnapshotsErrorByGame: {},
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
    listSnapshots: overrides.listSnapshots ?? ipc.listSnapshots,
    listRecoveryItems: overrides.listRecoveryItems ?? ipc.listRecoveryItems,
    listCloudSnapshots: overrides.listCloudSnapshots ?? ipc.listCloudSnapshots,
  }
  const state = reactive<LibraryState>(emptyState())
  const detailRequests = new Map<string, Promise<GameDetail | null>>()
  /** 每个 gameId 最新的本地存档读取令牌；迟到响应只有令牌仍最新时才写回。 */
  const localSavesTokens = new Map<string, number>()
  const localSavesRequests = new Map<string, Promise<void>>()
  const cloudFetchedAt = new Map<string, number>()
  const cloudSnapshotsTokens = new Map<string, number>()
  const cloudSnapshotsRequests = new Map<string, Promise<void>>()
  const pendingDeletes = new Map<string, CloudSnapshotInfo>()
  let libraryRequest = 0

  function storeDetail(game: GameDetail): void {
    delete state.detailErrorByGame[game.gameId]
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

  async function readInitialDetail(gameId: string): Promise<GetGameResult> {
    let timer: ReturnType<typeof setTimeout> | undefined
    try {
      return await Promise.race([
        deps.getGame({ gameId }),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error('读取游戏详情超时')), 15_000)
        }),
      ])
    } finally {
      clearTimeout(timer)
    }
  }

  async function loadDetail(gameId: string, force = false): Promise<GameDetail | null> {
    if (!state.gamesById[gameId]) return null
    const cached = state.detailsById[gameId]
    if (!force && cached) return cached
    if (!cached && state.selectedGameId === gameId) state.detailLoadingId = gameId
    const pending = detailRequests.get(gameId)
    if (!force && pending) return pending

    delete state.detailErrorByGame[gameId]
    const reading = cached ? deps.getGame({ gameId }) : readInitialDetail(gameId)
    const request: Promise<GameDetail | null> = reading.then(({ game }) => {
      const summary = state.gamesById[gameId]
      if (detailRequests.get(gameId) !== request || !summary) return null
      if (game.gameId !== gameId || game.revision < summary.revision) {
        state.detailErrorByGame[gameId] = '游戏详情已变更，请重新读取'
        return null
      }
      storeDetail(game)
      return game
    }).catch(error => {
      if (detailRequests.get(gameId) === request) {
        const message = `读取“${state.gamesById[gameId]?.name ?? '游戏'}”详情失败：${failure(error).message}`
        if (cached) state.notice = message
        else state.detailErrorByGame[gameId] = message
      }
      return null
    }).finally(() => {
      if (detailRequests.get(gameId) !== request) return
      if (state.detailLoadingId === gameId) state.detailLoadingId = null
      detailRequests.delete(gameId)
    })
    detailRequests.set(gameId, request)
    return request
  }

  async function load(): Promise<Bootstrap | null> {
    const request = ++libraryRequest
    state.loading = true
    state.fatalError = null
    state.fatalCode = null
    let loaded: Bootstrap | null = null
    try {
      const boot = await deps.getBootstrap()
      if (request !== libraryRequest) return null
      loaded = boot
      const nextOrder = boot.games.map((game) => game.gameId)
      const nextGames: Record<string, GameSummary> = {}
      for (const game of boot.games) {
        nextGames[game.gameId] = game
        if (game.revision !== state.gamesById[game.gameId]?.revision) detailRequests.delete(game.gameId)
      }

      state.gameOrder = nextOrder
      state.gamesById = nextGames
      if (state.storage.state !== boot.storage.state || state.storage.connectedAt !== boot.storage.connectedAt || state.storage.provider !== boot.storage.provider) clearCloudSnapshots()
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
      if (request !== libraryRequest) return null
      const info = failure(error)
      state.fatalError = info.message
      state.fatalCode = info.code
    } finally {
      if (request === libraryRequest) state.loading = false
    }
    return loaded
  }

  async function selectGame(gameId: string | null): Promise<void> {
    if (gameId !== null && !state.gamesById[gameId]) return
    state.selectedGameId = gameId
    if (gameId) await loadDetail(gameId)
  }

  function refreshGame(gameId: string): Promise<GameDetail | null> {
    return loadDetail(gameId, true)
  }

  /** Apply lightweight poll results without re-reading images or full game details. */
  function applyProcessStatuses(statuses: GameProcessStatus[]): void {
    for (const status of statuses) {
      const summary = state.gamesById[status.gameId]
      if (summary) {
        summary.processState = status.processState
        summary.playtimeSeconds = status.playtimeSeconds
        summary.lastPlayedAt = status.lastPlayedAt
      }
      const detail = state.detailsById[status.gameId]
      if (detail) {
        detail.processState = status.processState
        detail.playtimeSeconds = status.playtimeSeconds
        detail.lastPlayedAt = status.lastPlayedAt
      }
    }
  }

  /**
   * 读取某款游戏的本地快照与可撤销恢复项。两路并行、按 gameId 分开缓存；
   * 失败时保留已有数据并给出错误，由界面提供显式重试。
   * `force=false` 时已加载或正在加载就不重复请求；终态刷新传 `force=true`。
   */
  async function loadLocalSaves(gameId: string, force = false): Promise<void> {
    if (!state.gamesById[gameId]) return
    if (!force) {
      const pending = localSavesRequests.get(gameId)
      if (pending) return pending
      if (state.localSavesLoadedByGame[gameId] && !state.localSavesErrorByGame[gameId]) return
    }

    const token = (localSavesTokens.get(gameId) ?? 0) + 1
    localSavesTokens.set(gameId, token)
    state.localSavesLoadingByGame[gameId] = true
    state.localSavesErrorByGame[gameId] = null

    const request = (async () => {
      const [snapshotResult, recoveryResult] = await Promise.allSettled([
        deps.listSnapshots({ gameId }),
        deps.listRecoveryItems({ gameId }),
      ])
      // 同一游戏更晚的请求已经发出：这份响应已经过时，不能覆盖更新的状态。
      if (localSavesTokens.get(gameId) !== token) return

      const errors: string[] = []
      if (snapshotResult.status === 'fulfilled') {
        state.snapshotsByGame[gameId] = snapshotResult.value.snapshots
        state.snapshotsByScope[`local:${gameId}`] = snapshotResult.value.snapshots
      } else {
        errors.push(`本地快照读取失败：${ipc.errorText(snapshotResult.reason)}`)
      }
      if (recoveryResult.status === 'fulfilled') {
        state.recoveryByGame[gameId] = recoveryResult.value.items
      } else {
        errors.push(`可撤销恢复项读取失败：${ipc.errorText(recoveryResult.reason)}`)
      }
      state.localSavesErrorByGame[gameId] = errors.length ? errors.join('；') : null
      // 两路都成功才算完整加载；部分失败时保留旧列表并显示错误与重试。
      if (errors.length === 0) state.localSavesLoadedByGame[gameId] = true
      state.localSavesLoadingByGame[gameId] = false
    })()
    localSavesRequests.set(gameId, request)
    try {
      await request
    } finally {
      if (localSavesRequests.get(gameId) === request) localSavesRequests.delete(gameId)
      if (localSavesTokens.get(gameId) === token) state.localSavesLoadingByGame[gameId] = false
    }
  }

  /** 云端快照只在已连接时读取；按 gameId 隔离，失败保留旧列表并显示错误与重试。 */
  function markDeleteUnknown(snapshot: CloudSnapshotInfo): void {
    pendingDeletes.set(JSON.stringify([snapshot.bindingId, snapshot.gameId, snapshot.snapshotId]), snapshot)
    invalidateCloudSnapshots(snapshot.gameId)
    state.cloudSnapshotsErrorByGame[snapshot.gameId] = '删除结果待核对，请稍后刷新云端列表。'
  }

  async function loadCloudSnapshots(gameId: string, force = false): Promise<void> {
    if (!state.gamesById[gameId]) return
    if (state.storage.state !== 'CONNECTED') {
      clearCloudSnapshots()
      return
    }
    const pending = cloudSnapshotsRequests.get(gameId)
    if (pending) return pending
    const at = cloudFetchedAt.get(gameId)
    if (!force && at !== undefined && Date.now() >= at && Date.now() - at < 300_000) return
    const token = (cloudSnapshotsTokens.get(gameId) ?? 0) + 1
    cloudSnapshotsTokens.set(gameId, token)
    state.cloudSnapshotsLoadingByGame[gameId] = true
    state.cloudSnapshotsErrorByGame[gameId] = null
    const request = (async () => {
      try {
        const result = await deps.listCloudSnapshots({ gameId })
        if (cloudSnapshotsTokens.get(gameId) !== token) return
        const messages: string[] = []
        const incomplete = Boolean(result.warnings?.length)
        if (incomplete) messages.push('部分云端版本不完整或无法读取，仅显示可用版本。')
        const excluded = new Set<string>()
        for (const [key, original] of pendingDeletes) {
          if (original.bindingId !== result.bindingId || original.gameId !== gameId) continue
          const found = result.snapshots.find(item => item.snapshotId === original.snapshotId &&
            item.gameId === gameId && item.bindingId === original.bindingId)
          if ((!found && !incomplete) || (found && found.manifestSha256 !== original.manifestSha256)) {
            pendingDeletes.delete(key)
          } else if (found && !incomplete && force) {
            pendingDeletes.delete(key)
            setNotice(`${original.gameName} · 刷新后该云端版本仍存在，未重复删除`)
          } else {
            excluded.add(original.snapshotId)
          }
        }
        if (excluded.size) messages.push('删除结果待核对，已暂停该版本操作，请稍后刷新。')
        const available = result.snapshots.filter(item => item.gameId === gameId && item.bindingId === result.bindingId && !excluded.has(item.snapshotId))
        state.cloudSnapshotsErrorByGame[gameId] = messages.join(' ') || null
        cloudFetchedAt.set(gameId, Date.now())
        state.cloudSnapshotsByGame[gameId] = available
        state.snapshotsByScope[`cloud:${result.bindingId}:${gameId}`] = available
        state.cloudSnapshotsLoadedByGame[gameId] = true
      } catch (error) {
        if (cloudSnapshotsTokens.get(gameId) !== token) return
        cloudFetchedAt.delete(gameId)
        state.cloudSnapshotsErrorByGame[gameId] = `云端快照读取失败：${ipc.errorText(error)}`
      } finally {
        if (cloudSnapshotsTokens.get(gameId) === token) {
          state.cloudSnapshotsLoadingByGame[gameId] = false
        }
      }
    })()
    cloudSnapshotsRequests.set(gameId, request)
    try {
      await request
    } finally {
      if (cloudSnapshotsRequests.get(gameId) === request) cloudSnapshotsRequests.delete(gameId)
    }
  }

  function invalidateCloudSnapshots(gameId: string): void {
    cloudSnapshotsTokens.set(gameId, (cloudSnapshotsTokens.get(gameId) ?? 0) + 1)
    cloudSnapshotsRequests.delete(gameId)
    cloudFetchedAt.delete(gameId)
    delete state.cloudSnapshotsByGame[gameId]
    delete state.cloudSnapshotsLoadingByGame[gameId]
    delete state.cloudSnapshotsLoadedByGame[gameId]
    delete state.cloudSnapshotsErrorByGame[gameId]
    for (const key of Object.keys(state.snapshotsByScope)) {
      if (key.startsWith('cloud:') && key.endsWith(`:${gameId}`)) delete state.snapshotsByScope[key]
    }
  }

  function clearCloudSnapshots(): void {
    for (const gameId of cloudSnapshotsTokens.keys()) invalidateCloudSnapshots(gameId)
  }

  async function ensureDetail(gameId: string | null): Promise<void> {
    if (gameId) await loadDetail(gameId)
  }

  function forgetGame(gameId: string): void {
    detailRequests.delete(gameId)
    delete state.detailErrorByGame[gameId]
    if (state.detailLoadingId === gameId) state.detailLoadingId = null
    delete state.gamesById[gameId]
    delete state.detailsById[gameId]
    state.gameOrder = state.gameOrder.filter((id) => id !== gameId)
    localSavesTokens.set(gameId, (localSavesTokens.get(gameId) ?? 0) + 1)
    localSavesRequests.delete(gameId)
    delete state.snapshotsByGame[gameId]
    delete state.recoveryByGame[gameId]
    delete state.localSavesLoadingByGame[gameId]
    delete state.localSavesLoadedByGame[gameId]
    delete state.localSavesErrorByGame[gameId]
    invalidateCloudSnapshots(gameId)
    delete state.snapshotsByScope[`local:${gameId}`]
    if (state.selectedGameId === gameId) {
      state.selectedGameId = state.gameOrder[0] ?? null
    }
  }

  return {
    state,
    load,
    selectGame,
    refreshGame,
    applyProcessStatuses,
    ensureDetail,
    forgetGame,
    setNotice,
    storeDetail,
    loadDetail,
    loadLocalSaves,
    loadCloudSnapshots,
    markDeleteUnknown,
    invalidateCloudSnapshots,
    clearCloudSnapshots,
  }
}

export type LibraryStore = ReturnType<typeof createLibraryStore>
