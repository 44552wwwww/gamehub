import { beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import {
  IpcBusinessError,
  IpcTransportError,
  beginEdit,
  cancelEdit,
  createRequestId,
  errorText,
  getBootstrap,
  getGame,
  getRequest,
  getTask,
  invokeLogical,
  isApiResponse,
  launchGame,
  listGames,
  openLocation,
  pickLocal,
  previewArtwork,
  saveGame,
  unlinkGame,
  unwrapResponse,
} from './client'
import { COMMAND_NAMES, type Bootstrap, type CommandInputMap, type LogicalCommand } from './contracts'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

const mockedInvoke = vi.mocked(invoke)

const EMPTY_BOOTSTRAP: Bootstrap = {
  schemaVersion: '1.0',
  games: [],
  storage: {
    state: 'DISCONNECTED',
    provider: null,
    message: '未连接网盘',
    connectedAt: null,
  },
  tasks: [],
}

beforeEach(() => {
  mockedInvoke.mockReset()
})

describe('IPC 命令映射与入参', () => {
  it('getBootstrap 映射为 get_bootstrap，且只有一个 input 对象', async () => {
    mockedInvoke.mockResolvedValue({ ok: true, data: EMPTY_BOOTSTRAP })
    const result = await getBootstrap()
    expect(mockedInvoke).toHaveBeenCalledTimes(1)
    expect(mockedInvoke).toHaveBeenCalledWith('get_bootstrap', { input: {} })
    expect(result).toEqual(EMPTY_BOOTSTRAP)
  })

  it('所有逻辑命令都映射到唯一蛇形名称并保持 input 包装', async () => {
    const cases: { [K in LogicalCommand]: [K, CommandInputMap[K], unknown] }[LogicalCommand][] = [
      ['getBootstrap', {}, EMPTY_BOOTSTRAP],
      ['listGames', {}, { games: [] }],
      ['getGame', { gameId: 'g1' }, { game: { gameId: 'g1' } }],
      ['beginEdit', { gameId: null }, { editId: 'e1' }],
      ['cancelEdit', { editId: 'e1' }, { cancelled: true }],
      ['pickLocal', { editId: 'e1', purpose: 'PROGRAM' }, { selection: null }],
      ['previewArtwork', { editId: 'e1', selectionId: 's1' }, { previewId: 'p1' }],
      [
        'saveGame',
        {
          editId: 'e1',
          gameId: null,
          expectedRevision: 0,
          name: '测试游戏',
          programSelectionId: 's-program',
          roots: [],
          appearance: {
            expectedRevision: 0,
            poster: { mode: 'KEEP', previewId: null },
            icon: { mode: 'KEEP', previewId: null },
            posterFocus: { x: 0.5, y: 0.5 },
          },
        },
        { game: { gameId: 'g1' } },
      ],
      ['unlinkGame', { gameId: 'g1', requestId: 'r1' }, { gameId: 'g1', unlinked: true }],
      ['launchGame', { gameId: 'g1', requestId: 'r2' }, { gameId: 'g1', launched: true }],
      ['openLocation', { gameId: 'g1' }, { opened: true }],
      ['getTask', { taskId: 't1' }, { taskId: 't1' }],
      ['getRequest', { requestId: 'r1' }, { requestId: 'r1' }],
    ]
    const fakeInvoke = vi.fn(async () => ({ ok: true, data: { throughFake: true } }))
    for (const [logical, input] of cases) {
      await invokeLogical(logical, input as never, fakeInvoke)
    }
    expect(fakeInvoke).toHaveBeenCalledTimes(cases.length)
    expect(cases.map(([logical]) => COMMAND_NAMES[logical])).toEqual([
      'get_bootstrap',
      'list_games',
      'get_game',
      'begin_edit',
      'cancel_edit',
      'pick_local',
      'preview_artwork',
      'save_game',
      'unlink_game',
      'launch_game',
      'open_location',
      'get_task',
      'get_request',
    ])
    for (const [index, [logical, input]] of cases.entries()) {
      expect(fakeInvoke.mock.calls[index]).toEqual([COMMAND_NAMES[logical], { input }])
    }
  })

  it('命令参数只包含一个 input 字段', async () => {
    mockedInvoke.mockResolvedValue({ ok: true, data: { game: { gameId: 'g1' } } })
    await getGame({ gameId: 'g1' })
    expect(Object.keys((mockedInvoke.mock.calls[0]?.[1] ?? {}) as object)).toEqual(['input'])
    expect(mockedInvoke.mock.calls[0]?.[1]).toEqual({ input: { gameId: 'g1' } })
  })

  it('所有业务封装函数都使用唯一出口并解包 data', async () => {
    mockedInvoke.mockResolvedValue({ ok: true, data: { accepted: true } })
    await listGames()
    await beginEdit({ gameId: null })
    await cancelEdit({ editId: 'draft-1' })
    await pickLocal({ editId: 'draft-1', purpose: 'PROGRAM' })
    await previewArtwork({ editId: 'draft-1', selectionId: 'selection-1' })
    await saveGame({
      editId: 'draft-1',
      gameId: null,
      expectedRevision: 0,
      name: '游戏',
      programSelectionId: 'selection-program',
      roots: [],
      appearance: {
        expectedRevision: 0,
        poster: { mode: 'KEEP', previewId: null },
        icon: { mode: 'KEEP', previewId: null },
        posterFocus: { x: 0.5, y: 0.5 },
      },
    })
    await unlinkGame({ gameId: 'g1', requestId: 'request-1' })
    await launchGame({ gameId: 'g1', requestId: 'request-2' })
    await openLocation({ gameId: 'g1' })
    await getTask({ taskId: 'task-1' })
    await getRequest({ requestId: 'request-1' })
    expect(mockedInvoke.mock.calls.map(([command]) => command)).toEqual([
      'list_games',
      'begin_edit',
      'cancel_edit',
      'pick_local',
      'preview_artwork',
      'save_game',
      'unlink_game',
      'launch_game',
      'open_location',
      'get_task',
      'get_request',
    ])
    expect(mockedInvoke.mock.calls.every(([, args]) => Object.keys(args ?? {}).join() === 'input')).toBe(true)
  })
})

describe('统一响应两分支', () => {
  it('成功响应解包 data', () => {
    expect(unwrapResponse<number>({ ok: true, data: 7 })).toBe(7)
    expect(unwrapResponse<null>({ ok: true, data: null })).toBeNull()
    expect(isApiResponse({ ok: true, data: null })).toBe(true)
  })

  it('业务失败保留 code、message、next、taskId', async () => {
    const error = { code: 'ROOT_FORBIDDEN', message: '不能登记此目录', next: 'CHOOSE_ANOTHER', taskId: null }
    mockedInvoke.mockResolvedValue({ ok: false, error })
    await expect(getGame({ gameId: 'g1' })).rejects.toMatchObject(error)
    try {
      await getGame({ gameId: 'g1' })
      throw new Error('应抛出业务错误')
    } catch (cause) {
      expect(cause).toBeInstanceOf(IpcBusinessError)
      if (cause instanceof IpcBusinessError) {
        expect(cause.code).toBe('ROOT_FORBIDDEN')
        expect(cause.next).toBe('CHOOSE_ANOTHER')
        expect(cause.taskId).toBeNull()
      }
    }
  })

  it('传输异常与业务错误分开', async () => {
    mockedInvoke.mockRejectedValue(new Error('broken pipe'))
    await expect(getBootstrap()).rejects.toBeInstanceOf(IpcTransportError)
    try {
      await getBootstrap()
      throw new Error('应抛出传输错误')
    } catch (cause) {
      expect(cause).not.toBeInstanceOf(IpcBusinessError)
      expect(cause).toBeInstanceOf(IpcTransportError)
      expect((cause as Error).message).toContain('broken pipe')
    }
  })

  it('畸形响应按传输异常处理，不误判为业务失败或未受理', () => {
    expect(isApiResponse(null)).toBe(false)
    expect(isApiResponse({ ok: true })).toBe(false)
    expect(isApiResponse({ ok: false, error: { code: 'X' } })).toBe(false)
    expect(() => unwrapResponse({ ok: false, error: { code: 'X' } })).toThrow(IpcTransportError)
    expect(() => unwrapResponse({ ok: 'yes', data: 1 })).toThrow(IpcTransportError)
  })

  it('调用方伪造的业务异常对象不会被误分类', async () => {
    mockedInvoke.mockRejectedValue(new IpcBusinessError({ code: 'X', message: 'x', next: 'Y', taskId: null }))
    await expect(getBootstrap()).rejects.toBeInstanceOf(IpcBusinessError)
  })

  it('requestId 带 request- 前缀且不重复', () => {
    const ids = new Set(Array.from({ length: 100 }, () => createRequestId()))
    expect(ids.size).toBe(100)
    for (const id of ids) expect(id.startsWith('request-')).toBe(true)
  })

  it('errorText 只提取错误信息，不把普通对象当成功', () => {
    expect(errorText(new Error('普通错误'))).toBe('普通错误')
    expect(errorText('文本错误')).toBe('文本错误')
    expect(errorText(null)).toBe('发生未知错误')
    expect(
      errorText(new IpcBusinessError({ code: 'X', message: '业务错误', next: 'EDIT', taskId: null })),
    ).toBe('业务错误')
    expect(errorText(new IpcTransportError('断线'))).toContain('断线')
  })
})
