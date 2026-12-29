import { reactive } from 'vue'
import type { TaskChangedEvent, TaskView } from '../ipc/contracts'

/**
 * 任务展示状态以 taskId 为键，只接受比当前 seq 更新的事件或快照。
 * TaskChangedEvent 比 TaskView 多一个 recoverableErrorCode，保留为可选字段供展示层读取。
 */
export type TaskViewWithRecovery = TaskView & { recoverableErrorCode?: string | null }

/** 主代理接入 get_task 时，把后端解包后的 TaskView 或 { task } 包装适配到这里即可。 */
export interface TaskViewEnvelope {
  task: TaskView
}

export type TaskFetcher = (taskId: string) => Promise<TaskView | TaskViewEnvelope>

export interface TaskStoreDependencies {
  getTask: TaskFetcher
}

export interface TaskStoreState {
  tasksById: Record<string, TaskViewWithRecovery>
  /** 缺号后重新查询失败或仍未补齐时为 true；重新查询成功并补齐后删除该键。 */
  pendingRetryById: Record<string, boolean>
}

function isUsableTask(task: TaskView | null | undefined, allowZeroSeq: boolean): task is TaskView {
  if (!task || typeof task.taskId !== 'string' || task.taskId.length === 0) return false
  if (typeof task.seq !== 'number' || !Number.isSafeInteger(task.seq)) return false
  return allowZeroSeq ? task.seq >= 0 : task.seq >= 1
}

function cloneTask(task: TaskView | TaskChangedEvent): TaskViewWithRecovery {
  const copy: TaskViewWithRecovery = {
    ...task,
    progress: task.progress ? { ...task.progress } : null,
    error: task.error ? { ...task.error } : null,
    result: task.result
      ? {
          ...task.result,
          completedSteps: [...task.result.completedSteps],
          retainedItems: [...task.result.retainedItems],
          failedItems: [...task.result.failedItems],
        }
      : null,
  }
  const recoverable = (task as TaskViewWithRecovery).recoverableErrorCode
  if (recoverable !== undefined) copy.recoverableErrorCode = recoverable
  return copy
}

function unwrapTaskView(value: TaskView | TaskViewEnvelope): TaskView {
  if (!value || typeof value !== 'object') throw new Error('getTask 返回了无效任务')
  const candidate: unknown = 'task' in value ? value.task : value
  if (
    !candidate ||
    typeof candidate !== 'object' ||
    typeof (candidate as TaskView).taskId !== 'string' ||
    typeof (candidate as TaskView).seq !== 'number'
  ) {
    throw new Error('getTask 返回了无效任务')
  }
  return candidate as TaskView
}

/**
 * 独立的任务展示 store，不依赖当前选中的游戏或账号。
 * - 正常事件按 seq 顺序直接合并，重复/迟到事件忽略；
 * - 缺号事件先暂存，再通过注入的 getTask 重新查询；查询失败保留旧状态并标记待重试；
 * - 重新查询结果只有比当前状态更新时才合并，较旧结果不会覆盖新状态；
 * - bootstrap 是同 seq 合并而非整表替换，订阅期间先收到的新事件不会被旧快照冲掉。
 */
export function createTaskStore(dependencies: TaskStoreDependencies) {
  if (!dependencies || typeof dependencies.getTask !== 'function') {
    throw new TypeError('createTaskStore 需要注入 getTask(taskId)')
  }
  const deps = dependencies
  const state = reactive<TaskStoreState>({ tasksById: {}, pendingRetryById: {} })

  /** 暂存的乱序事件：taskId -> (seq -> event)。 */
  const buffered = new Map<string, Map<number, TaskChangedEvent>>()
  /** 每个任务至多一个在途重新查询。 */
  const inFlight = new Map<string, Promise<void>>()
  /** 重新查询在途时又遇到缺号，当前查询结束后再补查一次。 */
  const followUp = new Set<string>()
  /** reset 后使旧的在途查询结果失效。 */
  let epoch = 0

  function markPending(taskId: string): void {
    state.pendingRetryById[taskId] = true
  }

  function clearPending(taskId: string): void {
    delete state.pendingRetryById[taskId]
  }

  /** 只接受严格更新的 seq；相同 seq 视为重复，较旧 seq 丢弃。 */
  function accept(task: TaskView | TaskChangedEvent): boolean {
    const current = state.tasksById[task.taskId]
    if (current && task.seq <= current.seq) return false
    state.tasksById[task.taskId] = cloneTask(task)
    return true
  }

  function bufferEvent(event: TaskChangedEvent): void {
    let events = buffered.get(event.taskId)
    if (!events) {
      events = new Map<number, TaskChangedEvent>()
      buffered.set(event.taskId, events)
    }
    if (!events.has(event.seq)) events.set(event.seq, event)
  }

  /** 是否仍有高于当前 seq 且尚未补齐的缓存事件；顺带清理已经成为重复/迟到的缓存。 */
  function hasUnresolvedGap(taskId: string): boolean {
    const events = buffered.get(taskId)
    if (!events) return false
    const current = state.tasksById[taskId]
    for (const seq of [...events.keys()]) {
      if (current && seq <= current.seq) events.delete(seq)
    }
    if (events.size === 0) {
      buffered.delete(taskId)
      return false
    }
    return true
  }

  /** 从当前 seq 往后连续应用缓存事件；仍有缺号则继续标记待重试。 */
  function drainBuffered(taskId: string): void {
    const events = buffered.get(taskId)
    if (!events) return
    let current = state.tasksById[taskId]
    for (const seq of [...events.keys()]) {
      if (current && seq <= current.seq) events.delete(seq)
    }
    for (;;) {
      current = state.tasksById[taskId]
      const nextSeq = current ? current.seq + 1 : 1
      const next = events.get(nextSeq)
      if (!next) break
      events.delete(nextSeq)
      accept(next)
    }
    if (events.size === 0) {
      buffered.delete(taskId)
      clearPending(taskId)
      return
    }
    markPending(taskId)
  }

  /** 合并一份权威快照（bootstrap / replaceTask / getTask 查询结果）。 */
  function mergeSnapshot(task: TaskView | TaskChangedEvent): boolean {
    if (!accept(task)) {
      // 快照不比当前新：保留新状态。若缓存已补齐则顺带清除待重试标记。
      if (!hasUnresolvedGap(task.taskId)) clearPending(task.taskId)
      return false
    }
    drainBuffered(task.taskId)
    if (!hasUnresolvedGap(task.taskId)) clearPending(task.taskId)
    return true
  }

  function handleFetchFailure(taskId: string): boolean {
    const wantsFollowUp = followUp.delete(taskId)
    const unresolved = hasUnresolvedGap(taskId)
    if (unresolved || state.tasksById[taskId]?.state !== 'FINISHED') markPending(taskId)
    else clearPending(taskId)
    return wantsFollowUp && unresolved
  }

  function ensureResync(taskId: string): Promise<void> {
    const running = inFlight.get(taskId)
    if (running) {
      followUp.add(taskId)
      return running
    }

    const run = Promise.resolve().then(async () => {
      try {
        for (;;) {
          const requestEpoch = epoch
          let fetched: TaskView
          try {
            fetched = unwrapTaskView(await deps.getTask(taskId))
          } catch {
            if (epoch !== requestEpoch) return
            if (handleFetchFailure(taskId)) continue
            return
          }
          if (epoch !== requestEpoch) return
          if (!isUsableTask(fetched, true) || fetched.taskId !== taskId) {
            if (handleFetchFailure(taskId)) continue
            return
          }

          mergeSnapshot(fetched)
          if (!hasUnresolvedGap(taskId)) {
            clearPending(taskId)
            followUp.delete(taskId)
            return
          }
          if (followUp.delete(taskId)) continue
          markPending(taskId)
          return
        }
      } finally {
        if (inFlight.get(taskId) === run) inFlight.delete(taskId)
      }
    })

    inFlight.set(taskId, run)
    return run
  }

  /**
   * 订阅先于 bootstrap 时使用：按 taskId + seq 合并。
   * 不删除快照中不存在的任务，因为订阅期间可能已有新任务事件先到达。
   */
  function applyBootstrap(tasks: readonly TaskView[]): void {
    for (const task of tasks) {
      if (!isUsableTask(task, true)) continue
      mergeSnapshot(task)
    }
  }

  /**
   * 合并一条 taskChanged 事件。
   * 正常事件同步生效；缺号时会等待 getTask 核对，失败不会抛出，只标记待重试。
   */
  async function applyEvent(event: TaskChangedEvent): Promise<void> {
    if (!isUsableTask(event, false)) return
    const taskId = event.taskId
    const current = state.tasksById[taskId]

    if (current && event.seq <= current.seq) return

    if (!current) {
      if (event.seq === 1) {
        accept(event)
        drainBuffered(taskId)
        if (!hasUnresolvedGap(taskId)) clearPending(taskId)
        return
      }
      bufferEvent(event)
      await ensureResync(taskId)
      return
    }

    if (event.seq === current.seq + 1) {
      accept(event)
      drainBuffered(taskId)
      if (!hasUnresolvedGap(taskId)) clearPending(taskId)
      return
    }

    // 缺号：不把跳跃事件直接当成当前状态，先暂存并向后端核对。
    bufferEvent(event)
    await ensureResync(taskId)
  }

  /**
   * 合并一份权威 TaskView（例如主代理手动刷新结果）。
   * 返回值表示是否比旧状态更新而被接受；相同/较旧 seq 一律不覆盖。
   */
  function replaceTask(task: TaskView): boolean {
    if (!isUsableTask(task, true)) return false
    return mergeSnapshot(task)
  }

  function getTask(taskId: string): TaskViewWithRecovery | undefined {
    return state.tasksById[taskId]
  }

  /** 对所有待重试任务立即再核对一次。 */
  async function retryPending(): Promise<void> {
    const taskIds = Object.keys(state.pendingRetryById).filter((taskId) => state.pendingRetryById[taskId])
    await Promise.all(taskIds.map((taskId) => ensureResync(taskId)))
  }

  function refreshTask(taskId: string): Promise<void> {
    return inFlight.get(taskId) ?? ensureResync(taskId)
  }

  async function refreshActive(): Promise<void> {
    const ids = new Set(Object.keys(state.pendingRetryById))
    for (const task of Object.values(state.tasksById)) {
      if (task.state !== 'FINISHED') ids.add(task.taskId)
    }
    await Promise.all([...ids].map(refreshTask))
  }

  /** 清空所有任务与待重试标记；旧的在途查询即使迟到也不会写回。 */
  function reset(): void {
    epoch += 1
    state.tasksById = {}
    state.pendingRetryById = {}
    buffered.clear()
    inFlight.clear()
    followUp.clear()
  }

  return {
    state,
    applyBootstrap,
    applyEvent,
    replaceTask,
    getTask,
    retryPending,
    refreshTask,
    refreshActive,
    reset,
  }
}

export type TaskStore = ReturnType<typeof createTaskStore>
