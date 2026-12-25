import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { TaskChangedEvent } from './contracts'

const mocks = vi.hoisted(() => ({
  listen: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: mocks.listen }))

import { listenTaskChanged } from './events'

const EVENT: TaskChangedEvent = {
  taskId: 'task-1',
  requestId: 'request-1',
  gameId: 'game-1',
  bindingId: null,
  snapshotId: null,
  action: 'BACKUP',
  state: 'RUNNING',
  seq: 2,
  progress: null,
  error: null,
  result: null,
  recoverableErrorCode: null,
}

describe('listenTaskChanged（唯一事件出口）', () => {
  beforeEach(() => {
    mocks.listen.mockReset()
  })

  it('只订阅 taskChanged，并把 Tauri 事件信封的 payload 交给调用方', async () => {
    let registered: ((event: { payload: TaskChangedEvent }) => void) | null = null
    const unlisten = vi.fn()
    mocks.listen.mockImplementation(async (event: string, handler: (event: { payload: TaskChangedEvent }) => void) => {
      expect(event).toBe('taskChanged')
      registered = handler
      return unlisten
    })
    const handler = vi.fn()

    const result = await listenTaskChanged(handler)
    expect(mocks.listen).toHaveBeenCalledTimes(1)
    expect(mocks.listen.mock.calls[0]?.[0]).toBe('taskChanged')
    expect(registered).not.toBeNull()
    registered!({ payload: EVENT })
    expect(handler).toHaveBeenCalledWith(EVENT)
    expect(result).toBe(unlisten)
  })

  it('订阅失败时把 rejection 原样交给调用方（由 App 决定降级，不吞成成功）', async () => {
    mocks.listen.mockRejectedValue(new Error('event plugin unavailable'))
    await expect(listenTaskChanged(vi.fn())).rejects.toThrow('event plugin unavailable')
  })
})
