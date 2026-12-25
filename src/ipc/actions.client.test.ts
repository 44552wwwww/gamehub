import { beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import {
  IpcBusinessError,
  cancelTask,
  listRecoveryItems,
  listSnapshots,
  planAction,
  resumeTask,
  startAction,
} from './client'
import { COMMAND_NAMES, type PlanActionResult, type TaskView } from './contracts'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

const mockedInvoke = vi.mocked(invoke)

const TASK: TaskView = {
  taskId: 'task-1',
  requestId: 'request-1',
  gameId: 'game-1',
  bindingId: null,
  snapshotId: 'snap-1',
  action: 'BACKUP',
  state: 'ACCEPTED',
  seq: 1,
  progress: null,
  error: null,
  result: null,
}

function samplePlan(): PlanActionResult {
  return {
    planId: 'plan-1',
    gameId: 'game-1',
    action: 'RESTORE',
    bindingId: null,
    snapshotId: 'snap-1',
    options: { previewId: 'preview-1', previewDigest: 'digest-1' },
    optionsDigest: 'options-digest',
    requestFingerprint: 'fingerprint',
    targetFingerprint: 'target-fingerprint',
    requiredConfirmations: ['REPLACE_LOCAL'],
    allowedCleanup: [],
    createdAt: '2026-12-25T12:00:00Z',
    expiresAt: '2026-12-25T12:05:00Z',
    message: '差异预览已生成',
    restorePreview: {
      snapshotId: 'snap-1',
      manifestSha256: 'manifest-sha',
      defaultStrategy: 'MERGE',
      targets: [{ rootId: 'root-1', path: 'C:\\fixture\\saves', directoryStrategy: 'MERGE' }],
      items: [
        {
          index: 0,
          rootId: 'root-1',
          path: 'a.dat',
          archivePath: 'root-1/a.dat',
          action: 'REPLACE',
          target: 'C:\\fixture\\saves\\a.dat',
          staged: 'C:\\fixture\\data\\staging\\preview-1\\root-1\\a.dat',
          snapshotSize: 3,
          snapshotSha256: 'sha',
          currentSize: 4,
          currentSha256: 'other',
        },
      ],
      unchangedFiles: 0,
      unchangedBytes: 0,
      createFiles: 0,
      replaceFiles: 1,
      deleteFiles: 0,
      restoreBytes: 3,
      deleteBytes: 0,
    },
    snapshot: {
      snapshotId: 'snap-1',
      gameId: 'game-1',
      gameName: '游戏',
      createdAt: '2026-12-25T11:00:00+08:00',
      parentId: null,
      fileCount: 1,
      totalBytes: 3,
      manifestSha256: 'manifest-sha',
      archiveSha256: 'archive-sha',
      source: 'LOCAL',
    },
    recovery: null,
  }
}

beforeEach(() => {
  mockedInvoke.mockReset()
})

describe('动作编排逻辑命令映射', () => {
  it('新逻辑命令都映射到唯一蛇形名称', () => {
    expect(COMMAND_NAMES.planAction).toBe('plan_action')
    expect(COMMAND_NAMES.startAction).toBe('start_action')
    expect(COMMAND_NAMES.resumeTask).toBe('resume_task')
    expect(COMMAND_NAMES.cancelTask).toBe('cancel_task')
    expect(COMMAND_NAMES.listRecoveryItems).toBe('list_recovery_items')
    expect(COMMAND_NAMES.listSnapshots).toBe('list_snapshots')
    const names = Object.values(COMMAND_NAMES)
    expect(new Set(names).size).toBe(names.length)
  })

  it('planAction 只传一个 input，并解包差异预览', async () => {
    mockedInvoke.mockResolvedValue({ ok: true, data: samplePlan() })
    const result = await planAction({ gameId: 'game-1', action: 'RESTORE', snapshotId: 'snap-1' })
    expect(mockedInvoke).toHaveBeenCalledTimes(1)
    expect(mockedInvoke).toHaveBeenCalledWith('plan_action', {
      input: { gameId: 'game-1', action: 'RESTORE', snapshotId: 'snap-1' },
    })
    expect(result.planId).toBe('plan-1')
    expect(result.requiredConfirmations).toEqual(['REPLACE_LOCAL'])
    expect(result.restorePreview?.replaceFiles).toBe(1)
    expect(result.snapshot?.source).toBe('LOCAL')
  })

  it('startAction 传 requestId/planId/confirmations，并解包受理结果', async () => {
    const accepted = {
      task: TASK,
      requestId: 'request-1',
      originalRequestId: 'request-1',
      created: true,
    }
    mockedInvoke.mockResolvedValue({ ok: true, data: accepted })
    const result = await startAction({
      requestId: 'request-1',
      planId: 'plan-1',
      confirmations: ['REPLACE_LOCAL'],
    })
    expect(mockedInvoke).toHaveBeenCalledWith('start_action', {
      input: { requestId: 'request-1', planId: 'plan-1', confirmations: ['REPLACE_LOCAL'] },
    })
    expect(result.created).toBe(true)
    expect(result.task.taskId).toBe('task-1')
    expect(result.task.state).toBe('ACCEPTED')
  })

  it('resumeTask / cancelTask 只传 taskId 并返回 TaskView', async () => {
    mockedInvoke.mockResolvedValue({ ok: true, data: TASK })
    await resumeTask({ taskId: 'task-1' })
    await cancelTask({ taskId: 'task-2' })
    expect(mockedInvoke.mock.calls).toEqual([
      ['resume_task', { input: { taskId: 'task-1' } }],
      ['cancel_task', { input: { taskId: 'task-2' } }],
    ])
  })

  it('listRecoveryItems / listSnapshots 传 gameId 并解包列表', async () => {
    mockedInvoke.mockResolvedValueOnce({
      ok: true,
      data: {
        items: [
          {
            recoveryId: 'ghrec-00000000-0000-0000-0000-000000000000',
            gameId: 'game-1',
            taskId: 'task-1',
            createdAt: '2026-12-25T12:00:00+08:00',
            totalBytes: 8,
            fileCount: 2,
            status: 'AVAILABLE',
          },
        ],
      },
    })
    mockedInvoke.mockResolvedValueOnce({
      ok: true,
      data: {
        snapshots: [
          {
            snapshotId: 'snap-1',
            gameId: 'game-1',
            gameName: '游戏',
            createdAt: '2026-12-25T11:00:00+08:00',
            parentId: null,
            fileCount: 1,
            totalBytes: 3,
            manifestSha256: 'm',
            archiveSha256: 'a',
            source: 'LOCAL',
          },
        ],
      },
    })
    const items = await listRecoveryItems({ gameId: 'game-1' })
    const snapshots = await listSnapshots({ gameId: 'game-1', bindingId: null })
    expect(mockedInvoke.mock.calls).toEqual([
      ['list_recovery_items', { input: { gameId: 'game-1' } }],
      ['list_snapshots', { input: { gameId: 'game-1', bindingId: null } }],
    ])
    const recovery = items.items[0]
    expect(recovery?.recoveryId.startsWith('ghrec-')).toBe(true)
    expect(recovery?.status).toBe('AVAILABLE')
    expect(snapshots.snapshots[0]?.source).toBe('LOCAL')
  })

  it('OFFLOAD 的能力未连接业务错误按 IpcBusinessError 抛出，不误判为成功', async () => {
    mockedInvoke.mockResolvedValue({
      ok: false,
      error: {
        code: 'CLOUD_NOT_CONNECTED',
        message: 'OFFLOAD 需要真实网盘连接并完成独立回读校验',
        next: 'CONNECT_STORAGE',
        taskId: null,
      },
    })
    let caught: unknown
    try {
      await planAction({ gameId: 'game-1', action: 'CLOUD_BACKUP' })
    } catch (error) {
      caught = error
    }
    expect(caught).toBeInstanceOf(IpcBusinessError)
    const business = caught as IpcBusinessError
    expect(business.code).toBe('CLOUD_NOT_CONNECTED')
    expect(business.next).toBe('CONNECT_STORAGE')
    expect(business.taskId).toBeNull()
  })

  it('cancelTask 的 TASK_CANNOT_CANCEL 带 taskId 原样透出', async () => {
    mockedInvoke.mockResolvedValue({
      ok: false,
      error: {
        code: 'TASK_CANNOT_CANCEL',
        message: '任务正在执行，不能安全取消',
        next: 'WAIT_OR_VIEW_TASK',
        taskId: 'task-1',
      },
    })
    await expect(cancelTask({ taskId: 'task-1' })).rejects.toMatchObject({
      code: 'TASK_CANNOT_CANCEL',
      taskId: 'task-1',
    })
  })
})
