// @vitest-environment jsdom
import { mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import TaskStrip from '../components/TaskStrip.vue'
import type {
  ApiErrorInfo,
  TaskChangedEvent,
  TaskProgress,
  TaskResult,
  TaskView,
} from '../ipc/contracts'
import { createTaskStore, type TaskFetcher, type TaskViewEnvelope } from './tasks'

function makeResult(overrides: Partial<TaskResult> = {}): TaskResult {
  return {
    completedSteps: [],
    retainedItems: [],
    failedItems: [],
    removedBytes: 0,
    restoredFiles: 0,
    launchState: '',
    ...overrides,
  }
}

function makeTask(overrides: Partial<TaskView> = {}): TaskView {
  return {
    taskId: 'task-1',
    requestId: 'request-1',
    gameId: 'game-1',
    bindingId: null,
    snapshotId: null,
    action: 'BACKUP',
    state: 'RUNNING',
    seq: 1,
    progress: { phase: 'READING', completedBytes: 0, totalBytes: 1024 },
    error: null,
    result: null,
    ...overrides,
  }
}

function makeEvent(seq: number, overrides: Partial<TaskChangedEvent> = {}): TaskChangedEvent {
  return { ...makeTask({ seq }), recoverableErrorCode: null, ...overrides }
}

function makeError(overrides: Partial<ApiErrorInfo> = {}): ApiErrorInfo {
  return {
    code: 'TASK_FAILED',
    message: '任务执行失败',
    next: 'RETRY_TASK',
    taskId: 'task-1',
    ...overrides,
  }
}

function progress(overrides: Partial<TaskProgress> = {}): TaskProgress {
  return { phase: 'UPLOADING', completedBytes: 512, totalBytes: 1024, ...overrides }
}

interface Deferred<T> {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (reason: unknown) => void
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (reason: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve()
  await Promise.resolve()
}

describe('createTaskStore 任务事件合并', () => {
  it('接受新任务首事件 seq=1，并按 1→2→3 正常更新', async () => {
    const getTask = vi.fn<TaskFetcher>(async () => makeTask())
    const store = createTaskStore({ getTask })

    await store.applyEvent(makeEvent(1, { state: 'ACCEPTED', progress: null }))
    expect(store.getTask('task-1')?.state).toBe('ACCEPTED')
    expect(store.getTask('task-1')?.seq).toBe(1)

    await store.applyEvent(makeEvent(2, { state: 'RUNNING', progress: progress() }))
    expect(store.getTask('task-1')?.seq).toBe(2)
    expect(store.getTask('task-1')?.progress).toEqual(progress())

    await store.applyEvent(
      makeEvent(3, { state: 'CHECKING', progress: progress({ phase: 'VERIFYING', completedBytes: 1024 }) }),
    )
    expect(store.getTask('task-1')).toMatchObject({
      seq: 3,
      state: 'CHECKING',
      progress: { phase: 'VERIFYING', completedBytes: 1024, totalBytes: 1024 },
    })
    expect(getTask).not.toHaveBeenCalled()
  })

  it('同一 seq 重复忽略，旧 seq 丢弃，不触发重新查询', async () => {
    const getTask = vi.fn<TaskFetcher>(async () => makeTask())
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1))
    await store.applyEvent(makeEvent(2, { state: 'RUNNING', progress: progress({ completedBytes: 100 }) }))

    // 重复 seq=2，即使携带终态/错误也不得覆盖已接受的 seq=2。
    await store.applyEvent(
      makeEvent(2, { state: 'FINISHED', error: makeError(), progress: progress({ completedBytes: 999 }) }),
    )
    expect(store.getTask('task-1')).toMatchObject({ seq: 2, state: 'RUNNING', error: null })
    expect(store.getTask('task-1')?.progress?.completedBytes).toBe(100)

    await store.applyEvent(makeEvent(1, { state: 'ACCEPTED' }))
    expect(store.getTask('task-1')?.seq).toBe(2)
    expect(store.getTask('task-1')?.state).toBe('RUNNING')
    expect(getTask).not.toHaveBeenCalled()
  })

  it('不同任务互不影响；切换游戏或账号不清任务，迟到事件只更新原任务', async () => {
    const getTask = vi.fn<TaskFetcher>(async () => makeTask())
    const store = createTaskStore({ getTask })
    await store.applyEvent(
      makeEvent(1, { taskId: 'task-a', gameId: 'game-a', bindingId: 'binding-a', progress: progress() }),
    )
    await store.applyEvent(
      makeEvent(1, {
        taskId: 'task-b',
        gameId: 'game-b',
        bindingId: 'binding-b',
        state: 'ACCEPTED',
        progress: null,
      }),
    )

    // 另一游戏/账号的任务事件只按 taskId 更新 task-a，task-b 与其绑定信息保持原样。
    await store.applyEvent(
      makeEvent(2, {
        taskId: 'task-a',
        gameId: 'game-a',
        bindingId: 'binding-a',
        progress: progress({ phase: 'VERIFYING', completedBytes: 1024 }),
      }),
    )
    expect(store.getTask('task-a')).toMatchObject({ seq: 2, gameId: 'game-a', bindingId: 'binding-a' })
    expect(store.getTask('task-b')).toMatchObject({
      seq: 1,
      gameId: 'game-b',
      bindingId: 'binding-b',
      state: 'ACCEPTED',
      progress: null,
    })
    expect(Object.keys(store.state.tasksById).sort()).toEqual(['task-a', 'task-b'])

    // task-a 的迟到旧事件既不能覆盖 task-a，也不能落到 task-b。
    await store.applyEvent(
      makeEvent(1, { taskId: 'task-a', gameId: 'game-b', bindingId: 'binding-b', state: 'FINISHED' }),
    )
    expect(store.getTask('task-a')?.seq).toBe(2)
    expect(store.getTask('task-b')?.seq).toBe(1)
    expect(store.getTask('task-b')?.state).toBe('ACCEPTED')
    expect(getTask).not.toHaveBeenCalled()
  })

  it('缺号触发一次重新查询，在途重复缺号不重复请求，并合并 TaskViewEnvelope', async () => {
    const fetch = deferred<TaskView | TaskViewEnvelope>()
    const getTask = vi.fn<TaskFetcher>(() => fetch.promise)
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { state: 'RUNNING', progress: progress({ completedBytes: 100 }) }))

    const pending = store.applyEvent(
      makeEvent(3, { state: 'RUNNING', progress: progress({ completedBytes: 800 }) }),
    )
    await flushMicrotasks()
    expect(getTask).toHaveBeenCalledTimes(1)
    expect(getTask).toHaveBeenCalledWith('task-1')
    // 查询返回前保留旧状态，不能把缺号事件直接当新状态。
    expect(store.getTask('task-1')).toMatchObject({ seq: 1, progress: { completedBytes: 100 } })

    // seq=3 在途时再次收到同一缺号事件，仍只允许一个在途查询。
    const duplicate = store.applyEvent(
      makeEvent(3, { state: 'RUNNING', progress: progress({ completedBytes: 800 }) }),
    )
    await flushMicrotasks()
    expect(getTask).toHaveBeenCalledTimes(1)

    const authoritative = makeTask({
      seq: 3,
      state: 'RUNNING',
      progress: progress({ completedBytes: 900, totalBytes: 1024 }),
    })
    fetch.resolve({ task: authoritative })
    await pending
    await duplicate

    expect(store.getTask('task-1')).toMatchObject({
      seq: 3,
      state: 'RUNNING',
      progress: { completedBytes: 900, totalBytes: 1024 },
    })
    expect(store.state.pendingRetryById['task-1']).toBeUndefined()
    expect(getTask).toHaveBeenCalledTimes(1)
  })

  it('查询结果仍较旧时保留新状态，较旧快照不覆盖已接受的进度', async () => {
    const fetch = deferred<TaskView>()
    const getTask = vi.fn<TaskFetcher>(() => fetch.promise)
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { state: 'RUNNING', progress: progress({ completedBytes: 100 }) }))

    const pending = store.applyEvent(
      makeEvent(3, { state: 'RUNNING', progress: progress({ completedBytes: 800 }) }),
    )
    await flushMicrotasks()
    expect(getTask).toHaveBeenCalledTimes(1)

    // 在查询返回前，seq=2 补齐了缺号；暂存的 seq=3 紧接其后被合并。
    await store.applyEvent(makeEvent(2, { state: 'RUNNING', progress: progress({ completedBytes: 500 }) }))
    await store.applyEvent(makeEvent(4, { state: 'CHECKING', progress: progress({ phase: 'VERIFYING' }) }))
    const newest = store.getTask('task-1')
    expect(newest).toMatchObject({ seq: 4, state: 'CHECKING' })

    // 迟到的 getTask 是 seq=2 的旧快照，即使写成成功终态也不能覆盖当前 RUNNING/CHECKING。
    fetch.resolve(
      makeTask({
        seq: 2,
        state: 'FINISHED',
        progress: progress({ completedBytes: 500 }),
        result: makeResult({ completedSteps: ['UPLOAD'] }),
      }),
    )
    await pending
    expect(store.getTask('task-1')).toEqual(newest)
    expect(store.getTask('task-1')?.seq).toBe(4)
    expect(store.state.pendingRetryById['task-1']).toBeUndefined()
  })

  it('查询失败保留旧状态并标记待重试，retryPending 成功后补齐并清除标记', async () => {
    const first = deferred<TaskView>()
    const second = deferred<TaskView>()
    const getTask = vi
      .fn<TaskFetcher>()
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise)
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { state: 'RUNNING', progress: progress({ completedBytes: 100 }) }))

    const pending = store.applyEvent(makeEvent(3))
    await flushMicrotasks()
    first.reject(new Error('get_task 暂时不可用'))
    await pending

    expect(getTask).toHaveBeenCalledTimes(1)
    expect(store.getTask('task-1')).toMatchObject({ seq: 1, state: 'RUNNING', progress: { completedBytes: 100 } })
    expect(store.state.pendingRetryById['task-1']).toBe(true)
    expect(store.state.tasksById['task-1']).toBeDefined()

    const retry = store.retryPending()
    await flushMicrotasks()
    expect(getTask).toHaveBeenCalledTimes(2)
    second.resolve(makeTask({ seq: 3, state: 'RUNNING', progress: progress({ completedBytes: 900 }) }))
    await retry

    expect(store.getTask('task-1')).toMatchObject({
      seq: 3,
      state: 'RUNNING',
      progress: { completedBytes: 900, totalBytes: 1024 },
    })
    expect(store.state.pendingRetryById['task-1']).toBeUndefined()
  })

  it('错误不覆盖成功：成功后缺号查询失败仍保留成功终态与结果', async () => {
    const getTask = vi
      .fn<TaskFetcher>()
      .mockRejectedValueOnce(new Error('读取任务失败'))
    const store = createTaskStore({ getTask })
    const successResult = makeResult({
      completedSteps: ['UPLOAD', 'VERIFY'],
      removedBytes: 3072,
      launchState: 'LAUNCHED',
    })
    await store.applyEvent(makeEvent(1, { state: 'RUNNING', progress: progress() }))
    await store.applyEvent(
      makeEvent(2, {
        state: 'FINISHED',
        progress: progress({ completedBytes: 1024 }),
        result: successResult,
      }),
    )
    const succeeded = store.getTask('task-1')

    await store.applyEvent(
      makeEvent(4, {
        state: 'FINISHED',
        progress: null,
        error: makeError({ code: 'TASK_FAILED', message: '读取任务失败' }),
        result: null,
      }),
    )

    expect(getTask).toHaveBeenCalledTimes(1)
    expect(store.getTask('task-1')).toEqual(succeeded)
    expect(store.getTask('task-1')).toMatchObject({
      seq: 2,
      state: 'FINISHED',
      error: null,
      result: successResult,
    })
    expect(store.state.pendingRetryById['task-1']).toBe(true)
  })

  it('bootstrap 按 taskId+seq 合并：保留更新的事件状态，不删除快照外的本地任务', async () => {
    const getTask = vi.fn<TaskFetcher>(async () => makeTask())
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { taskId: 'task-1', state: 'ACCEPTED', progress: null }))
    await store.applyEvent(
      makeEvent(2, { taskId: 'task-1', state: 'RUNNING', progress: progress({ completedBytes: 700 }) }),
    )
    await store.applyEvent(makeEvent(1, { taskId: 'task-local', gameId: 'game-local', state: 'ACCEPTED' }))

    // 旧 bootstrap 不应把 task-1 回退到 seq=1；同时应加入快照里的新任务。
    store.applyBootstrap([
      makeTask({ taskId: 'task-1', seq: 1, state: 'ACCEPTED', progress: null }),
      makeTask({ taskId: 'task-2', state: 'RUNNING', progress: progress({ completedBytes: 50 }) }),
    ])
    expect(store.getTask('task-1')).toMatchObject({ seq: 2, progress: { completedBytes: 700 } })
    expect(store.getTask('task-2')).toMatchObject({ gameId: 'game-1', seq: 1 })
    expect(store.getTask('task-local')).toMatchObject({ gameId: 'game-local', seq: 1 })
    expect(getTask).not.toHaveBeenCalled()

    // 较新的 bootstrap 快照可以推进状态并保留 FINISHED 结果。
    const finishedResult = makeResult({ completedSteps: ['UPLOAD'] })
    store.applyBootstrap([
      makeTask({ taskId: 'task-1', seq: 4, state: 'FINISHED', result: finishedResult }),
    ])
    expect(store.getTask('task-1')).toMatchObject({
      seq: 4,
      state: 'FINISHED',
      error: null,
      result: finishedResult,
    })
    expect(getTask).not.toHaveBeenCalled()
  })

  it('replaceTask 只接受更新的 seq，较旧/相同 seq 不覆盖新状态', async () => {
    const store = createTaskStore({ getTask: vi.fn<TaskFetcher>(async () => makeTask()) })
    expect(store.replaceTask(makeTask({ seq: 2, state: 'CHECKING', progress: progress({ completedBytes: 1024 }) }))).toBe(true)
    expect(
      store.replaceTask(
        makeTask({
          seq: 1,
          state: 'FINISHED',
          result: makeResult({ completedSteps: ['UPLOAD'] }),
        }),
      ),
    ).toBe(false)
    expect(
      store.replaceTask(makeTask({ seq: 2, state: 'FINISHED', result: makeResult({ completedSteps: ['UPLOAD'] }) })),
    ).toBe(false)
    expect(store.getTask('task-1')).toMatchObject({ seq: 2, state: 'CHECKING' })

    const finished = makeTask({
      seq: 3,
      state: 'FINISHED',
      result: makeResult({ completedSteps: ['UPLOAD'] }),
    })
    expect(store.replaceTask(finished)).toBe(true)
    expect(store.getTask('task-1')).toMatchObject({
      seq: 3,
      state: 'FINISHED',
      result: { completedSteps: ['UPLOAD'] },
    })
  })

  it('reset 清空任务、待重试标记，并忽略 reset 前在途查询的迟到结果', async () => {
    const fetch = deferred<TaskView>()
    const getTask = vi.fn<TaskFetcher>(() => fetch.promise)
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { state: 'RUNNING' }))
    const pending = store.applyEvent(makeEvent(3))
    await flushMicrotasks()
    expect(getTask).toHaveBeenCalledTimes(1)

    store.reset()
    expect(store.state.tasksById).toEqual({})
    expect(store.state.pendingRetryById).toEqual({})
    expect(store.getTask('task-1')).toBeUndefined()

    fetch.resolve(makeTask({ seq: 3, state: 'FINISHED', result: makeResult({ completedSteps: ['UPLOAD'] }) }))
    await pending
    expect(store.getTask('task-1')).toBeUndefined()
    expect(store.state.tasksById).toEqual({})
    expect(store.state.pendingRetryById).toEqual({})
  })
})

describe('TaskStrip 任务展示', () => {
  it('中断后等待核对时不再把上次上传进度显示为正在上传', () => {
    const wrapper = mount(TaskStrip, { props: { tasks: [makeTask({ state: 'CHECKING', action: 'CLOUD_BACKUP',
      progress: { phase: 'UPLOADING', completedBytes: 250, totalBytes: 500 } })] } })
    expect(wrapper.get('.task-status').text()).toBe('待核对')
    expect(wrapper.find('.task-spinner').exists()).toBe(false)
    expect(wrapper.find('.task-percent').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('上传中')
    expect(wrapper.text()).toContain('继续核对')
  })

  it('打包完成但上传失败时不宣称已通过云端校验', () => {
    const wrapper = mount(TaskStrip, { props: { tasks: [makeTask({ action: 'CLOUD_BACKUP', state: 'FINISHED',
      result: makeResult({ completedSteps: ['cloud-backup-package-1'], failedItems: ['CLOUD_BACKUP_UPLOAD'] }) })] } })
    expect(wrapper.text()).not.toContain('完成完整性校验')
    expect(wrapper.text()).not.toContain('CLOUD_BACKUP_UPLOAD')
    expect(wrapper.text()).toContain('未完成：上传')
  })

  it('已知总量展示阶段、状态文字/图标、已完成/总量与百分比', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            action: 'CLOUD_BACKUP',
            state: 'RUNNING',
            progress: { phase: 'UPLOADING', completedBytes: 512, totalBytes: 1024 },
          }),
        ],
      },
    })

    expect(wrapper.find('.task-title').text()).toBe('云备份')
    expect(wrapper.find('.task-status').text()).toBe('上传中')
    expect(wrapper.find('.task-icon').classes()).toContain('task-spinner')
    expect(wrapper.find('.task-percent').text()).toBe('50%')
    expect(wrapper.find('.task-bytes').text()).toBe('512 B / 1.00 KiB')
  })

  it('未知总量（totalBytes=0 或 progress 为 null）只显示状态，不显示字节与百分比', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            taskId: 'task-zero',
            action: 'BACKUP',
            state: 'RUNNING',
            progress: { phase: 'PACKING', completedBytes: 512, totalBytes: 0 },
          }),
          makeTask({
            taskId: 'task-null',
            action: 'RESTORE',
            state: 'ACCEPTED',
            progress: null,
          }),
        ],
      },
    })

    const rows = wrapper.findAll('.task-strip-row')
    expect(rows).toHaveLength(2)
    expect(rows[0]?.find('.task-status').text()).toBe('打包中')
    expect(rows[1]?.find('.task-status').text()).toBe('等待开始')
    expect(rows[1]?.find('.task-icon').text()).toBe('◷')
    expect(wrapper.find('.task-percent').exists()).toBe(false)
    expect(wrapper.find('.task-bytes').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('512')
    expect(wrapper.text()).not.toContain('总量待确认')
  })

  it('FINISHED 且有完成步骤和清白结果时显示成功与步骤结果', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            action: 'CLOUD_BACKUP',
            state: 'FINISHED',
            progress: { phase: 'VERIFYING', completedBytes: 1024, totalBytes: 1024 },
            result: makeResult({
              completedSteps: ['UPLOAD', 'VERIFY'],
              removedBytes: 3072,
              restoredFiles: 2,
              retainedItems: ['manifest'],
              launchState: 'LAUNCHED',
            }),
          }),
        ],
      },
    })

    const row = wrapper.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('success')
    expect(row.find('.task-status').text()).toBe('成功')
    expect(row.find('.task-icon').text()).toBe('✓')
    expect(row.find('.task-icon').classes()).not.toContain('task-spinner')
    expect(row.find('.task-percent').exists()).toBe(false)
    expect(row.text()).not.toContain('UPLOAD')
    const details = row.findAll('.task-detail').map((detail) => detail.text())
    expect(details).toEqual(
      expect.arrayContaining([
        '已移除 3.00 KiB',
        '已恢复 2 个文件',
        '保留 1 项',
        '游戏已启动',
      ]),
    )
  })

  it('FINISHED 但 result.failedItems 非空仍显示部分完成，即使 completedSteps 为空', () => {
    const withSteps = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            state: 'FINISHED',
            result: makeResult({ completedSteps: ['UPLOAD'], failedItems: ['CLEAN_LOCAL'] }),
          }),
        ],
      },
    })
    const row = withSteps.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('partial')
    expect(row.find('.task-status').text()).toBe('部分完成')
    expect(row.find('.task-icon').text()).toBe('◐')
    expect(row.text()).not.toContain('成功')
    expect(row.findAll('.task-detail').map((detail) => detail.text())).toContain('未完成：清理本地存档')

    const onlyFailed = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            state: 'FINISHED',
            result: makeResult({ completedSteps: [], failedItems: ['VERIFY'] }),
          }),
        ],
      },
    })
    expect(onlyFailed.find('.task-strip-row').attributes('data-outcome')).toBe('partial')
    expect(onlyFailed.find('.task-status').text()).toBe('部分完成')
  })

  it('FINISHED 且 error 非空、没有完成证据时显示失败与错误信息', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            state: 'FINISHED',
            error: makeError({ message: '磁盘空间不足，未能写入', code: 'DISK_FULL' }),
            result: null,
          }),
        ],
      },
    })

    const row = wrapper.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('failed')
    expect(row.find('.task-status').text()).toBe('失败')
    expect(row.find('.task-icon').text()).toBe('✕')
    expect(row.find('.task-error').text()).toContain('磁盘空间不足')
    expect(row.text()).not.toContain('成功')
  })

  it('error 与已完成步骤并存时显示部分完成（例如恢复成功但启动失败）', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            action: 'RESTORE_AND_LAUNCH',
            state: 'FINISHED',
            error: makeError({ code: 'LAUNCH_FAILED', message: '存档已恢复，但游戏未能启动' }),
            result: makeResult({
              completedSteps: ['RESTORE'],
              failedItems: ['LAUNCH'],
              restoredFiles: 12,
              launchState: 'FAILED',
            }),
          }),
        ],
      },
    })

    const row = wrapper.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('partial')
    expect(row.find('.task-status').text()).toBe('部分完成')
    expect(row.find('.task-icon').text()).toBe('◐')
    expect(row.find('.task-error').text()).toContain('存档已恢复，但游戏未能启动')
    expect(row.text()).toContain('已恢复 12 个文件')
    expect(row.text()).toContain('未完成：启动游戏')
  })

  it('FINISHED 但没有 result 或没有完成证据时不冒充成功', () => {
    const withoutResult = mount(TaskStrip, {
      props: { tasks: [makeTask({ state: 'FINISHED', error: null, result: null })] },
    })
    const row = withoutResult.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('unknown')
    expect(row.find('.task-status').text()).toBe('结果待核对')
    expect(row.find('.task-icon').text()).toBe('?')
    expect(row.text()).not.toContain('成功')

    const emptyResult = mount(TaskStrip, {
      props: { tasks: [makeTask({ state: 'FINISHED', error: null, result: makeResult() })] },
    })
    expect(emptyResult.find('.task-strip-row').attributes('data-outcome')).toBe('unknown')
    expect(emptyResult.find('.task-status').text()).toBe('结果待核对')
  })

  it('按可选扩展字段展示 recoverableErrorCode，不修改共享 TaskView 契约', () => {
    const taskWithRecovery = {
      ...makeTask({
        state: 'WAITING_USER',
        error: makeError({ code: 'AUTH_EXPIRED', message: '网盘授权已过期' }),
        progress: progress({ completedBytes: 0 }),
      }),
      recoverableErrorCode: 'REAUTH_THEN_RETRY',
    }
    const wrapper = mount(TaskStrip, { props: { tasks: [taskWithRecovery] } })

    expect(wrapper.find('.task-status').text()).toBe('待核对')
    expect(wrapper.find('.task-icon').text()).toBe('Ⅱ')
    expect(wrapper.find('.task-error').text()).toContain('网盘授权已过期')
    expect(wrapper.get('.task-status').attributes('title')).toBe('REAUTH_THEN_RETRY')
    expect(wrapper.text()).not.toContain('REAUTH_THEN_RETRY')
    expect(taskWithRecovery.recoverableErrorCode).toBe('REAUTH_THEN_RETRY')
  })

  it('未知 action/phase 使用后端标识本身作为回退文本', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            action: 'FUTURE_ACTION',
            state: 'RUNNING',
            progress: { phase: 'FUTURE_PHASE', completedBytes: 0, totalBytes: 100 },
          }),
        ],
      },
    })

    expect(wrapper.find('.task-title').text()).toBe('FUTURE_ACTION')
    expect(wrapper.find('.task-status').text()).toBe('FUTURE_PHASE')
    expect(wrapper.find('.task-percent').text()).toBe('0%')
  })

  it('TASK_CANCELLED 是明确的“已取消”，不冒充失败或成功', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({
            action: 'CLEAR_LOCAL',
            state: 'FINISHED',
            error: makeError({ code: 'TASK_CANCELLED', message: '任务已取消', next: 'REVIEW_RESULT' }),
            result: null,
          }),
        ],
      },
    })
    const row = wrapper.find('.task-strip-row')
    expect(row.attributes('data-outcome')).toBe('cancelled')
    expect(row.find('.task-status').text()).toBe('已取消')
    expect(row.find('.task-icon').text()).toBe('—')
    expect(row.classes()).toContain('is-cancelled')
    expect(row.attributes('data-outcome')).not.toBe('failed')
    expect(row.text()).not.toContain('成功')
  })

  it('仅 CHECKING 提供尝试取消，两种状态都可继续核对，操作绑定对应任务', async () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [
          makeTask({ taskId: 'task-checking', action: 'BACKUP', state: 'CHECKING', seq: 4 }),
          makeTask({ taskId: 'task-waiting', action: 'RESTORE', state: 'WAITING_USER', seq: 3 }),
        ],
      },
    })
    const rows = wrapper.findAll('.task-strip-row')
    expect(rows).toHaveLength(2)
    expect(rows.map(row => row.findAll('.task-strip-actions button').map(button => button.text())))
      .toEqual([['继续核对', '尝试取消'], ['继续核对']])
    const resume = rows[1]!.findAll('.task-strip-actions button')[0]!
    const cancel = rows[0]!.findAll('.task-strip-actions button')[1]!
    await resume.trigger('click')
    await cancel.trigger('click')
    expect(wrapper.emitted('resume')).toEqual([['task-waiting']])
    expect(wrapper.emitted('cancel')).toEqual([['task-checking']])
    expect(wrapper.emitted('retryLaunch')).toBeUndefined()
  })

  it('任务操作进行中禁用按钮，并可在行内显示后端错误（如 TASK_CANNOT_CANCEL）', () => {
    const wrapper = mount(TaskStrip, {
      props: {
        tasks: [makeTask({ taskId: 'task-waiting', state: 'CHECKING' })],
        actionBusyTaskId: 'task-waiting',
        actionErrors: { 'task-waiting': '不能安全取消：任务有待回滚内容，请先继续核对' },
      },
    })
    const buttons = wrapper.findAll('.task-strip-actions button')
    expect(buttons).toHaveLength(2)
    for (const button of buttons) expect(button.attributes('disabled')).toBeDefined()
    expect(wrapper.find('.task-action-error').text()).toContain('不能安全取消')
    expect(wrapper.find('.task-action-error').attributes('role')).toBe('alert')
  })

  it('error.next=RETRY_LAUNCH_ONLY 时显示“存档已恢复、游戏未启动”和“仅重试启动”', async () => {
    const task = makeTask({
      taskId: 'task-launch',
      gameId: 'game-7',
      action: 'RESTORE_AND_LAUNCH',
      state: 'FINISHED',
      error: makeError({
        code: 'LAUNCH_FAILED',
        message: '存档已恢复，游戏未启动：程序不存在',
        next: 'RETRY_LAUNCH_ONLY',
        taskId: 'task-launch',
      }),
      result: makeResult({ completedSteps: ['RESTORE'], failedItems: ['LAUNCH'], launchState: 'NOT_LAUNCHED' }),
    })
    const wrapper = mount(TaskStrip, { props: { tasks: [task] } })
    expect(wrapper.find('.task-status').text()).toBe('部分完成')
    expect(wrapper.get('.task-error').text()).toBe('存档已恢复，游戏未启动：程序不存在')
    expect(wrapper.find('[data-testid="launch-retry-note"]').exists()).toBe(false)
    const retry = wrapper.get('.task-strip-actions button')
    expect(retry.text()).toBe('仅重试启动')
    await retry.trigger('click')
    expect(wrapper.emitted('retryLaunch')).toEqual([['task-launch', 'game-7']])
    // 不能仅凭“部分完成”推断：next 不是 RETRY_LAUNCH_ONLY 时没有这个按钮。
    const other = makeTask({
      taskId: 'task-other',
      state: 'FINISHED',
      error: makeError({ code: 'LAUNCH_FAILED', next: 'RETRY_TASK' }),
      result: makeResult({ completedSteps: ['RESTORE'], failedItems: ['LAUNCH'] }),
    })
    expect(mount(TaskStrip, { props: { tasks: [other] } }).find('.task-strip-actions').exists()).toBe(false)

    await wrapper.setProps({ retryLaunchBusyId: 'task-launch' })
    expect(wrapper.get('.task-strip-actions button').attributes('disabled')).toBeDefined()
    expect(wrapper.get('.task-strip-actions button').text()).toBe('正在重试启动…')
    await wrapper.setProps({ retryLaunchBusyId: null, launchRetriedIds: ['task-launch'] })
    expect(wrapper.find('[data-testid="launch-retry-note"]').text()).toBe('已重新启动游戏')
    expect(wrapper.find('.task-error').exists()).toBe(false)
    expect(wrapper.find('.task-strip-actions button').exists()).toBe(false)
  })

})

describe('刷新进行中的任务', () => {
  it('只刷新未完成任务，已完成任务不再查询', async () => {
    const getTask = vi.fn(async (taskId: string) => makeTask({ taskId, seq: 2, state: taskId === 'task-run' ? 'RUNNING' : 'FINISHED' }))
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { taskId: 'task-run', state: 'RUNNING' }))
    await store.applyEvent(makeEvent(1, { taskId: 'task-done', state: 'FINISHED' }))

    await store.refreshActive()
    expect(getTask).toHaveBeenCalledWith('task-run')
    expect(getTask).not.toHaveBeenCalledWith('task-done')
    expect(store.getTask('task-run')?.seq).toBe(2)
    expect(store.getTask('task-done')?.seq).toBe(1)
  })

  it('未完成任务查询失败时保持待重试，供下一轮刷新补查', async () => {
    const getTask = vi.fn(async (_taskId: string): Promise<TaskView> => {
      throw new Error('任务服务暂时不可用')
    })
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { taskId: 'task-run', state: 'RUNNING' }))

    await store.refreshTask('task-run')
    expect(store.state.pendingRetryById['task-run']).toBe(true)
    expect(store.getTask('task-run')?.state).toBe('RUNNING')

    getTask.mockResolvedValue(makeTask({ taskId: 'task-run', seq: 2, state: 'RUNNING' }))
    await store.refreshActive()
    expect(store.getTask('task-run')?.seq).toBe(2)
    expect(store.state.pendingRetryById['task-run']).toBeUndefined()
  })

  it('同一任务的并发刷新共用一个在途请求', async () => {
    const getTask = vi.fn(async () => makeTask({ taskId: 'task-run', seq: 2, state: 'RUNNING' }))
    const store = createTaskStore({ getTask })
    await store.applyEvent(makeEvent(1, { taskId: 'task-run', state: 'RUNNING' }))

    await Promise.all([store.refreshTask('task-run'), store.refreshActive(), store.refreshTask('task-run')])
    expect(getTask).toHaveBeenCalledTimes(1)
    expect(store.getTask('task-run')?.seq).toBe(2)
  })

  it('未完成任务行提供“刷新状态”按钮并回传任务号', () => {
    const wrapper = mount(TaskStrip, { props: { tasks: [makeTask({ taskId: 'task-run', state: 'RUNNING' })] } })
    const refresh = wrapper.findAll('.task-strip-actions button').filter((button) => button.text() === '刷新状态')
    expect(refresh).toHaveLength(1)
    void refresh[0]?.trigger('click')
    expect(wrapper.emitted('refresh')).toEqual([['task-run']])
    wrapper.unmount()
  })
})
