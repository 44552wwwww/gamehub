import { describe, expect, it, vi } from 'vitest'
import { IpcBusinessError } from '../ipc/client'
import type {
  Bootstrap,
  GameDetail,
  GameSummary,
  ListRecoveryItemsResult,
  ListSnapshotsResult,
  RecoveryItem,
  SnapshotInfo,
  StorageStatus,
} from '../ipc/contracts'
import { createLibraryStore } from './library'

const STORAGE: StorageStatus = {
  state: 'DISCONNECTED',
  provider: null,
  message: '未连接网盘',
  connectedAt: null,
}

function summary(gameId: string, name: string): GameSummary {
  return {
    gameId,
    revision: 1,
    name,
    iconId: null,
    iconUrl: null,
    installState: 'INSTALLED',
    processState: 'STOPPED',
    saveState: 'NOT_CONFIGURED',
    cloudState: 'DISCONNECTED',
    allowedActions: ['LAUNCH_ONLY', 'EDIT', 'UNLINK', 'CHANGE_POSTER', 'CHANGE_ICON', 'OPEN_LOCATION'],
    primaryAction: 'LAUNCH_ONLY',
    rulesVersion: 0,
  }
}

function detail(gameId: string, name: string): GameDetail {
  return {
    ...summary(gameId, name),
    programPath: `D:\\Games\\${name}\\Game.exe`,
    roots: [],
    posterId: null,
    posterUrl: null,
    posterFocus: { x: 0.5, y: 0.5 },
    createdAt: '2026-12-25T19:00:00+08:00',
    updatedAt: '2026-12-25T19:00:00+08:00',
  }
}

function bootstrap(games: GameSummary[]): Bootstrap {
  return { schemaVersion: '1.0', games, storage: STORAGE, tasks: [] }
}

describe('library 状态容器', () => {
  it.each(['移出列表', '新详情已返回'])('迟到的旧详情不能覆盖当前状态：%s', async scenario => {
    let finish!: (value: { game: GameDetail }) => void
    const first = new Promise<{ game: GameDetail }>(resolve => { finish = resolve })
    const getGame = vi.fn(async () => ({ game: detail('g1', '新版') })).mockReturnValueOnce(first)
    const store = createLibraryStore({ getBootstrap: async () => bootstrap([summary('g1', '旧版')]), getGame })
    await store.load()
    const reading = store.ensureDetail('g1')
    if (scenario === '移出列表') store.forgetGame('g1')
    else await store.refreshGame('g1')
    finish({ game: detail('g1', '旧版') })
    await reading
    expect(store.state.detailsById.g1?.name).toBe(scenario === '移出列表' ? undefined : '新版')
    expect(store.state.gameOrder).toEqual(scenario === '移出列表' ? [] : ['g1'])
  })

  it('加载后默认选中登记顺序第一条，且按 gameId 保持详情', async () => {
    const g1 = summary('g1', '雾谷纪行')
    const g2 = summary('g2', '旧港来信')
    const getGame = vi.fn(async ({ gameId }: { gameId: string }) => ({
      game: gameId === 'g1' ? detail('g1', '雾谷纪行') : detail('g2', '旧港来信'),
    }))
    const store = createLibraryStore({ getBootstrap: async () => bootstrap([g1, g2]), getGame })
    await store.load()
    expect(store.state.gameOrder).toEqual(['g1', 'g2'])
    expect(store.state.selectedGameId).toBe('g1')
    expect(store.state.storage.state).toBe('DISCONNECTED')
    await vi.waitFor(() => expect(store.state.detailsById.g1?.gameId).toBe('g1'))

    await store.selectGame('g2')
    expect(store.state.selectedGameId).toBe('g2')
    expect(store.state.detailsById.g2?.gameId).toBe('g2')
    expect(store.state.detailsById.g1?.gameId).toBe('g1')
    expect(getGame).toHaveBeenCalledTimes(2)
  })

  it('重复选择已缓存游戏不重复请求', async () => {
    const getGame = vi.fn(async () => ({ game: detail('g1', '雾谷纪行') }))
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame,
    })
    await store.load()
    await store.selectGame('g1')
    await store.selectGame('g1')
    expect(getGame).toHaveBeenCalledTimes(1)
  })

  it('空库没有选中项', async () => {
    const store = createLibraryStore({ getBootstrap: async () => bootstrap([]) })
    await store.load()
    expect(store.state.selectedGameId).toBeNull()
    expect(store.state.gameOrder).toEqual([])
    expect(store.state.fatalError).toBeNull()
  })

  it('切换游戏时，迟到详情只写入原 gameId，不覆盖当前详情', async () => {
    let resolveFirst!: (value: { game: GameDetail }) => void
    const first = new Promise<{ game: GameDetail }>((resolve) => {
      resolveFirst = resolve
    })
    const getGame = vi.fn(({ gameId }: { gameId: string }) => {
      if (gameId === 'g1') return first
      return Promise.resolve({ game: detail('g2', '旧港来信') })
    })
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行'), summary('g2', '旧港来信')]),
      getGame,
    })
    await store.load()
    await store.selectGame('g2')
    resolveFirst({ game: detail('g1', '雾谷纪行') })
    await vi.waitFor(() => expect(store.state.detailsById.g1).toBeDefined())
    expect(store.state.selectedGameId).toBe('g2')
    expect(store.state.detailsById.g2?.name).toBe('旧港来信')
    expect(store.state.detailsById.g1?.name).toBe('雾谷纪行')
  })

  it('加载失败进入错误态，不伪装成空库成功', async () => {
    const store = createLibraryStore({
      getBootstrap: async () => {
        throw new IpcBusinessError({
          code: 'LIBRARY_CORRUPT',
          message: 'library.json 与备份均无法读取',
          next: 'RESTORE_LIBRARY',
          taskId: null,
        })
      },
    })
    await store.load()
    expect(store.state.fatalCode).toBe('LIBRARY_CORRUPT')
    expect(store.state.fatalError).toContain('备份均无法读取')
    expect(store.state.gameOrder).toEqual([])
    expect(store.state.loading).toBe(false)
  })

  it('移除当前游戏后选择下一条登记记录', async () => {
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行'), summary('g2', '旧港来信')]),
      getGame: async ({ gameId }) => ({ game: detail(gameId, gameId === 'g1' ? '雾谷纪行' : '旧港来信') }),
    })
    await store.load()
    await vi.waitFor(() => expect(store.state.detailsById.g1).toBeDefined())
    store.forgetGame('g1')
    expect(store.state.selectedGameId).toBe('g2')
    expect(store.state.gamesById.g1).toBeUndefined()
    expect(store.state.detailsById.g1).toBeUndefined()
    expect(store.state.gameOrder).toEqual(['g2'])
  })

  it('刷新详情同时更新摘要和详情缓存', async () => {
    let revision = 1
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame: vi.fn(async () => ({ game: { ...detail('g1', '雾谷纪行'), revision, name: '新名字' } })),
    })
    await store.load()
    await vi.waitFor(() => expect(store.state.detailsById.g1).toBeDefined())
    revision = 2
    await store.refreshGame('g1')
    expect(store.state.detailsById.g1?.name).toBe('新名字')
    expect(store.state.gamesById.g1?.name).toBe('新名字')
    expect(store.state.gamesById.g1?.revision).toBe(2)
  })

  it('重新加载时摘要版本前进会淘汰旧详情，并重新拉取保存后的内容', async () => {
    let revision = 1
    const getBootstrap = vi.fn(async () =>
      bootstrap([
        {
          ...summary('g1', revision === 1 ? '旧名字' : '新名字'),
          revision,
        },
      ]),
    )
    const getGame = vi.fn(async () => ({
      game: {
        ...detail('g1', revision === 1 ? '旧名字' : '新名字'),
        revision,
      },
    }))
    const store = createLibraryStore({ getBootstrap, getGame })
    await store.load()
    await vi.waitFor(() => expect(store.state.detailsById.g1?.revision).toBe(1))
    expect(store.state.detailsById.g1?.name).toBe('旧名字')
    expect(getGame).toHaveBeenCalledTimes(1)

    // 模拟编辑器保存成功：后端 revision/摘要已变化，组件随后执行 store.load()。
    revision = 2
    await store.load()
    await vi.waitFor(() => expect(store.state.detailsById.g1?.revision).toBe(2))
    expect(store.state.detailsById.g1?.name).toBe('新名字')
    expect(store.state.gamesById.g1?.revision).toBe(2)
    expect(store.state.gamesById.g1?.name).toBe('新名字')
    expect(getGame).toHaveBeenCalledTimes(2)
  })
})

function snapshot(gameId: string, snapshotId: string): SnapshotInfo {
  return {
    snapshotId,
    gameId,
    gameName: '雾谷纪行',
    createdAt: '2026-12-25T19:00:00+08:00',
    parentId: null,
    fileCount: 4,
    totalBytes: 8192,
    manifestSha256: 'a'.repeat(64),
    archiveSha256: 'b'.repeat(64),
    source: 'LOCAL',
  }
}

function recoveryItem(gameId: string, recoveryId: string): RecoveryItem {
  return {
    recoveryId,
    gameId,
    taskId: 'task-clear',
    createdAt: '2026-12-25T19:05:00+08:00',
    totalBytes: 4096,
    fileCount: 3,
    status: 'AVAILABLE',
  }
}

describe('本地快照与恢复项缓存（按 gameId）', () => {
  it('同时读取 listSnapshots 与 listRecoveryItems，成功后写入缓存并标记已加载', async () => {
    const listSnapshots = vi.fn(async (): Promise<ListSnapshotsResult> => ({ snapshots: [snapshot('g1', 'snap-1')] }))
    const listRecoveryItems = vi.fn(async (): Promise<ListRecoveryItemsResult> => ({
      items: [recoveryItem('g1', 'ghrec-1')],
    }))
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame: async () => ({ game: detail('g1', '雾谷纪行') }),
      listSnapshots,
      listRecoveryItems,
    })
    await store.load()
    await store.loadLocalSaves('g1')

    expect(listSnapshots).toHaveBeenCalledWith({ gameId: 'g1' })
    expect(listRecoveryItems).toHaveBeenCalledWith({ gameId: 'g1' })
    expect(store.state.snapshotsByGame.g1?.map((item) => item.snapshotId)).toEqual(['snap-1'])
    expect(store.state.snapshotsByGame.g1?.[0]?.source).toBe('LOCAL')
    expect(store.state.recoveryByGame.g1?.[0]?.recoveryId).toBe('ghrec-1')
    expect(store.state.snapshotsByScope['local:g1']).toHaveLength(1)
    expect(store.state.localSavesLoadedByGame.g1).toBe(true)
    expect(store.state.localSavesLoadingByGame.g1).toBe(false)
    expect(store.state.localSavesErrorByGame.g1).toBeNull()

    // 非强制刷新不重复请求；强制刷新才重新取（终态刷新使用）。
    await store.loadLocalSaves('g1')
    expect(listSnapshots).toHaveBeenCalledTimes(1)
    await store.loadLocalSaves('g1', true)
    expect(listSnapshots).toHaveBeenCalledTimes(2)
    expect(listRecoveryItems).toHaveBeenCalledTimes(2)
  })

  it('读取失败保留错误与重试入口，不伪装成空列表；重试成功后才标记已加载', async () => {
    const listSnapshots = vi
      .fn()
      .mockRejectedValueOnce(
        new IpcBusinessError({
          code: 'SNAPSHOT_IO',
          message: '无法读取本地快照目录',
          next: 'RETRY_OR_CHECK_DISK',
          taskId: null,
        }),
      )
      .mockResolvedValue({ snapshots: [snapshot('g1', 'snap-1')] })
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame: async () => ({ game: detail('g1', '雾谷纪行') }),
      listSnapshots,
      listRecoveryItems: async () => ({ items: [] }),
    })
    await store.load()
    await store.loadLocalSaves('g1')

    expect(store.state.localSavesErrorByGame.g1).toContain('本地快照读取失败')
    expect(store.state.localSavesErrorByGame.g1).toContain('无法读取本地快照目录')
    expect(store.state.localSavesLoadedByGame.g1).toBeFalsy()
    expect(store.state.localSavesLoadingByGame.g1).toBe(false)
    expect(store.state.snapshotsByGame.g1).toBeUndefined()

    await store.loadLocalSaves('g1', true)
    expect(store.state.localSavesErrorByGame.g1).toBeNull()
    expect(store.state.localSavesLoadedByGame.g1).toBe(true)
    expect(store.state.snapshotsByGame.g1?.[0]?.snapshotId).toBe('snap-1')
  })

  it('同一游戏较早的慢响应迟到时，不能覆盖更新的快照列表', async () => {
    let resolveFirst!: (value: ListSnapshotsResult) => void
    const first = new Promise<ListSnapshotsResult>((resolve) => {
      resolveFirst = resolve
    })
    const listSnapshots = vi
      .fn()
      .mockImplementationOnce(() => first)
      .mockResolvedValue({ snapshots: [snapshot('g1', 'snap-new')] })
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame: async () => ({ game: detail('g1', '雾谷纪行') }),
      listSnapshots,
      listRecoveryItems: async () => ({ items: [] }),
    })
    await store.load()

    const older = store.loadLocalSaves('g1', true)
    const newer = store.loadLocalSaves('g1', true)
    await newer
    expect(store.state.snapshotsByGame.g1?.map((item) => item.snapshotId)).toEqual(['snap-new'])

    resolveFirst({ snapshots: [snapshot('g1', 'snap-old')] })
    await older
    expect(store.state.snapshotsByGame.g1?.map((item) => item.snapshotId)).toEqual(['snap-new'])
    expect(store.state.localSavesLoadingByGame.g1).toBe(false)
  })

  it('切换游戏时迟到的列表只写回原 gameId，不改当前选中游戏或其快照', async () => {
    let resolveG1!: (value: ListSnapshotsResult) => void
    const g1Snapshots = new Promise<ListSnapshotsResult>((resolve) => {
      resolveG1 = resolve
    })
    const listSnapshots = vi.fn(({ gameId }: { gameId: string }) => {
      if (gameId === 'g1') return g1Snapshots
      return Promise.resolve({ snapshots: [snapshot('g2', 'snap-g2')] })
    })
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行'), summary('g2', '旧港来信')]),
      getGame: async ({ gameId }) => ({ game: detail(gameId, gameId === 'g1' ? '雾谷纪行' : '旧港来信') }),
      listSnapshots,
      listRecoveryItems: async () => ({ items: [] }),
    })
    await store.load()

    const loadingG1 = store.loadLocalSaves('g1')
    await store.selectGame('g2')
    await store.loadLocalSaves('g2')
    expect(store.state.selectedGameId).toBe('g2')
    expect(store.state.snapshotsByGame.g2?.map((item) => item.snapshotId)).toEqual(['snap-g2'])

    resolveG1({ snapshots: [snapshot('g1', 'snap-g1')] })
    await loadingG1
    expect(store.state.selectedGameId).toBe('g2')
    expect(store.state.snapshotsByGame.g1?.map((item) => item.snapshotId)).toEqual(['snap-g1'])
    expect(store.state.snapshotsByGame.g2?.map((item) => item.snapshotId)).toEqual(['snap-g2'])
  })

  it('forgetGame 清理该游戏的本地存档缓存，并忽略之后迟到的响应', async () => {
    let resolveSnapshots!: (value: ListSnapshotsResult) => void
    const pending = new Promise<ListSnapshotsResult>((resolve) => {
      resolveSnapshots = resolve
    })
    const store = createLibraryStore({
      getBootstrap: async () => bootstrap([summary('g1', '雾谷纪行')]),
      getGame: async () => ({ game: detail('g1', '雾谷纪行') }),
      listSnapshots: () => pending,
      listRecoveryItems: async () => ({ items: [recoveryItem('g1', 'ghrec-1')] }),
    })
    await store.load()
    const loading = store.loadLocalSaves('g1')
    store.forgetGame('g1')
    expect(store.state.snapshotsByGame.g1).toBeUndefined()
    expect(store.state.recoveryByGame.g1).toBeUndefined()
    resolveSnapshots({ snapshots: [snapshot('g1', 'snap-late')] })
    await loading
    expect(store.state.snapshotsByGame.g1).toBeUndefined()
    expect(store.state.recoveryByGame.g1).toBeUndefined()
  })

  it('并发 load 只让最后一次请求落地，先发后到的旧结果被丢弃', async () => {
    let resolveFirst!: (value: Bootstrap) => void
    const first = new Promise<Bootstrap>((resolve) => {
      resolveFirst = resolve
    })
    const getBootstrap = vi.fn()
      .mockReturnValueOnce(first)
      .mockResolvedValueOnce(bootstrap([summary('g2', '新版')]))
    const store = createLibraryStore({ getBootstrap, getGame: async () => ({ game: detail('g2', '新版') }) })

    const slow = store.load()
    const fast = store.load()
    await fast
    expect(Object.keys(store.state.gamesById)).toEqual(['g2'])
    expect(store.state.loading).toBe(false)

    resolveFirst(bootstrap([summary('g1', '旧版')]))
    expect(await slow).toBeNull()
    expect(Object.keys(store.state.gamesById)).toEqual(['g2'])
    expect(store.state.loading).toBe(false)
  })
})
