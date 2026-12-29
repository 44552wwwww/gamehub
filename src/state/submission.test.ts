import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as ipc from '../ipc/client'
import type { RequestView, TaskView } from '../ipc/contracts'
import { checkReceipt, loadReceipts, pendingReceipts, submitPlan } from './submission'

const receipt = { gameId: 'game', requestId: 'request', planId: 'plan' }
const request: RequestView = {
  ...receipt, taskId: 'task', originalRequestId: 'original', action: 'RESTORE', bindingId: 'cloud',
  snapshotId: 'version', fingerprint: 'digest', options: {}, acceptedAt: '2026-12-28T12:00:00Z',
}
const task: TaskView = {
  ...request, requestId: request.originalRequestId, state: 'RUNNING', seq: 3, progress: null, error: null, result: null,
}
const lost = new ipc.IpcTransportError('回执丢失')

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: vi.fn(), setItem: vi.fn() })
  vi.spyOn(ipc, 'createRequestId').mockReturnValue(receipt.requestId)
  vi.spyOn(ipc, 'startAction').mockRejectedValue(lost)
  vi.spyOn(ipc, 'getRequest').mockResolvedValue(request)
  vi.spyOn(ipc, 'getTask').mockResolvedValue(task)
})
afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('任务提交与回执核对', () => {
  it('并发确认仅受理一次，明确成功时不另查任务', async () => {
    vi.mocked(ipc.startAction).mockResolvedValue({ ...request, task, created: false })
    const first = submitPlan('game', 'plan', ['REPLACE_LOCAL'])
    await expect(submitPlan('game', 'plan', [])).rejects.toThrow('请先核对')
    expect(await first).toEqual(task)
    expect(ipc.startAction).toHaveBeenCalledExactlyOnceWith({ planId: 'plan', requestId: 'request', confirmations: ['REPLACE_LOCAL'] })
    expect(ipc.getRequest).not.toHaveBeenCalled()
  })

  it('丢失回执时查询原请求，接受同计划的原任务，不重发', async () => {
    expect(await submitPlan('game', 'plan', [])).toEqual(task)
    expect(ipc.getRequest).toHaveBeenCalledExactlyOnceWith({ requestId: 'request' })
    expect(ipc.getTask).toHaveBeenCalledExactlyOnceWith({ taskId: 'task' })
    expect(ipc.startAction).toHaveBeenCalledTimes(1)
    expect(pendingReceipts()).toEqual([])
  })

  it('请求未知时阻止改用新计划，重复核对合并为一次', async () => {
    vi.mocked(ipc.getRequest).mockRejectedValueOnce(lost)
    await expect(submitPlan('game', 'plan', [])).rejects.toBe(lost)
    expect(pendingReceipts()).toEqual([receipt])
    await expect(submitPlan('game', 'another', [])).rejects.toThrow('请先核对')
    const check = checkReceipt('game')
    expect(checkReceipt('game')).toBe(check)
    expect(await check).toEqual(task)
    expect(ipc.startAction).toHaveBeenCalledTimes(1)
    expect(ipc.getRequest).toHaveBeenCalledTimes(2)
    expect(localStorage.setItem).toHaveBeenLastCalledWith('gamehub.pendingReceipts', '[]')
  })

  it('重启后拒绝其他计划、其他请求的任务，只清理核对成功的记录', async () => {
    vi.mocked(localStorage.getItem).mockReturnValue(JSON.stringify([receipt, null]))
    loadReceipts()
    vi.mocked(ipc.getRequest).mockResolvedValueOnce({ ...request, planId: 'other' })
    await expect(checkReceipt('game')).rejects.toThrow('原请求不一致')
    expect(ipc.getTask).not.toHaveBeenCalled()
    vi.mocked(ipc.getTask).mockResolvedValueOnce({ ...task, requestId: 'other' })
    await expect(checkReceipt('game')).rejects.toThrow('受理记录不一致')
    expect(pendingReceipts()).toEqual([receipt])
    expect(await checkReceipt('game')).toEqual(task)
    expect(ipc.startAction).not.toHaveBeenCalled()
  })

  it('明确未受理后结束核对，但不自动再次提交', async () => {
    vi.mocked(ipc.getRequest).mockRejectedValue(new ipc.IpcBusinessError({
      code: 'REQUEST_NOT_FOUND', message: '未找到', next: 'REFRESH', taskId: null,
    }))
    await expect(submitPlan('game', 'plan', [])).rejects.toThrow('未找到受理记录')
    await expect(checkReceipt('game')).rejects.toThrow('没有待核对')
    expect(ipc.startAction).toHaveBeenCalledTimes(1)
    expect(ipc.getTask).not.toHaveBeenCalled()
  })
})
