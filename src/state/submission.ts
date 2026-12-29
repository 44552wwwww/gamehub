import { reactive } from 'vue'
import * as ipc from '../ipc/client'
import type { TaskView } from '../ipc/contracts'

interface Receipt {
  gameId: string
  requestId: string
  planId: string
}

const storageKey = 'gamehub.pendingReceipts'
const receipts = reactive(new Map<string, Receipt>())
const checking = new Map<string, Promise<TaskView>>()
const submitting = new Set<string>()

export function pendingReceipts(): Receipt[] {
  return [...receipts.values()]
}

export function loadReceipts(): void {
  const saved: unknown = JSON.parse(localStorage.getItem(storageKey) ?? '[]')
  if (!Array.isArray(saved)) return
  for (const receipt of saved) {
    if (receipt && ['gameId', 'planId', 'requestId'].every(key => typeof receipt[key] === 'string')) {
      receipts.set(receipt.gameId, receipt)
    }
  }
}

function persist(): void {
  localStorage.setItem(storageKey, JSON.stringify(pendingReceipts()))
}

async function lookup(receipt: Receipt): Promise<TaskView> {
  const { gameId, planId, requestId } = receipt
  const request = await ipc.getRequest({ requestId }).catch(error => {
    if (error instanceof ipc.IpcBusinessError && error.code === 'REQUEST_NOT_FOUND') {
      receipts.delete(gameId)
      persist()
      throw new Error('后端未找到受理记录，请核对当前状态后重新操作')
    }
    throw error
  })
  if (request.gameId !== gameId || request.planId !== planId || request.requestId !== requestId) {
    throw new Error('受理记录与原请求不一致')
  }
  const task = await ipc.getTask({ taskId: request.taskId })
  if (task.taskId !== request.taskId || task.gameId !== gameId || task.action !== request.action ||
    task.requestId !== request.originalRequestId) {
    throw new Error('任务与受理记录不一致')
  }
  receipts.delete(gameId)
  persist()
  return task
}

export function checkReceipt(gameId: string): Promise<TaskView> {
  const pending = checking.get(gameId)
  if (pending) return pending
  const receipt = receipts.get(gameId)
  if (!receipt) return Promise.reject(new Error('没有待核对的请求'))
  const result = lookup(receipt).finally(() => checking.delete(gameId))
  checking.set(gameId, result)
  return result
}

export async function submitPlan(
  gameId: string,
  planId: string,
  confirmations: string[],
  requestId: string = ipc.createRequestId(),
): Promise<TaskView> {
  if (receipts.has(gameId) || submitting.has(gameId)) throw new Error('请先核对上一笔任务的受理结果')
  submitting.add(gameId)
  try {
    return (await ipc.startAction({ planId, requestId, confirmations })).task
  } catch (error) {
    if (!(error instanceof ipc.IpcTransportError)) throw error
    receipts.set(gameId, { gameId, planId, requestId })
    persist()
    return checkReceipt(gameId)
  } finally {
    submitting.delete(gameId)
  }
}
