import { describe, expect, it, vi } from 'vitest'
import { IpcBusinessError } from '../ipc/client'
import type { Bootstrap, GameDetail, GameSummary, StorageStatus } from '../ipc/contracts'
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
