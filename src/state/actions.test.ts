import { describe, expect, it } from 'vitest'
import { IpcBusinessError, IpcTransportError } from '../ipc/client'
import type { RestorePreviewItem, TaskView } from '../ipc/contracts'
import {
  actionErrorInfo,
  actionLabel,
  canAttemptCancelTask,
  canResumeTask,
  cancelErrorMessage,
  confirmationEntries,
  confirmationsMatch,
  needsLaunchRetry,
  restoreItemSizeText,
  shouldReplanAfterError,
  strategyText,
  submitLabel,
} from './actions'
import { formatDateTime } from '../utils/format'

function task(overrides: Partial<TaskView> = {}): TaskView {
  return {
    taskId: 'task-1',
    requestId: 'request-1',
    gameId: 'game-1',
    bindingId: null,
    snapshotId: null,
    action: 'RESTORE_AND_LAUNCH',
    state: 'CHECKING',
    seq: 2,
    progress: null,
    error: null,
    result: null,
    ...overrides,
  }
}

function businessError(code: string, next: string, message = '后端业务错误'): IpcBusinessError {
  return new IpcBusinessError({ code, message, next, taskId: null })
}

function restoreItem(overrides: Partial<RestorePreviewItem> = {}): RestorePreviewItem {
  return {
    index: 0,
    rootId: 'root-1',
    path: 'slot01.sav',
    archivePath: 'slot01.sav',
    action: 'REPLACE',
    target: 'D:\\Save\\slot01.sav',
    staged: null,
    snapshotSize: 2048,
    snapshotSha256: 'a'.repeat(64),
    currentSize: 1024,
    currentSha256: 'b'.repeat(64),
    ...overrides,
  }
}

describe('动作确认项纯函数', () => {
  it('requiredConfirmations 逐项转成 checkbox 文案，未知项不静默放行', () => {
    const entries = confirmationEntries(['CLEAR_LOCAL', 'UNKNOWN_FUTURE_GATE'])
    expect(entries.map((entry) => entry.key)).toEqual(['CLEAR_LOCAL', 'UNKNOWN_FUTURE_GATE'])
    expect(entries[0]!.label).toContain('清空本地存档')
    expect(entries[0]!.label).toContain('恢复副本')
    expect(entries[1]!.label).toBe('我确认：UNKNOWN_FUTURE_GATE')
    expect(confirmationEntries([])).toEqual([])
    expect(confirmationEntries(undefined)).toEqual([])
  })

  it('confirmations 必须与 requiredConfirmations 集合完全一致', () => {
    expect(confirmationsMatch([], [])).toBe(true)
    expect(confirmationsMatch(['REPLACE_LOCAL'], ['REPLACE_LOCAL'])).toBe(true)
    expect(confirmationsMatch(['CLEAR_LOCAL'], [])).toBe(false)
    expect(confirmationsMatch(['REPLACE_LOCAL'], ['CLEAR_LOCAL'])).toBe(false)
    expect(confirmationsMatch(['A', 'B'], ['A'])).toBe(false)
    expect(confirmationsMatch(['A', 'B'], ['A', 'A'])).toBe(false)
    expect(confirmationsMatch(['A', 'B'], ['A', 'B', 'C'])).toBe(false)
  })

  it('动作名与提交按钮名来自统一标签，未知动作原样回退', () => {
    expect(actionLabel('CLEAR_LOCAL')).toBe('清空本地进度')
    expect(submitLabel('BACKUP')).toBe('备份到本机')
    expect(submitLabel('RESTORE_AND_LAUNCH')).toBe('确认恢复并启动')
    expect(submitLabel('FUTURE_ACTION')).toBe('确认')
    expect(actionLabel('FUTURE_ACTION')).toBe('FUTURE_ACTION')
  })
})

describe('恢复预览展示纯函数', () => {
  it('替换项同时显示当前与快照大小，删除项显示将删除大小', () => {
    expect(restoreItemSizeText(restoreItem())).toContain('当前')
    expect(restoreItemSizeText(restoreItem())).toContain('快照')
    expect(
      restoreItemSizeText(
        restoreItem({ action: 'DELETE', snapshotSize: null, currentSize: 512, path: 'old.tmp' }),
      ),
    ).toBe('将删除 512 B')
    expect(
      restoreItemSizeText(restoreItem({ action: 'CREATE', currentSize: null, snapshotSize: 300 })),
    ).toBe('快照 300 B')
  })

  it('目录策略按后端 MERGE / REPLACE 展示', () => {
    expect(strategyText('MERGE')).toContain('保留快照外的文件')
    expect(strategyText('REPLACE')).toContain('整体替换')
    expect(strategyText(null)).toBe('以计划为准')
  })
})

describe('错误按 code / next 决定后续动作', () => {
  it('业务错误保留 code / next；传输错误不臆造 code', () => {
    expect(actionErrorInfo(businessError('TASK_BUSY', 'WAIT_OR_VIEW_TASK', '有任务在跑'))).toEqual({
      message: '有任务在跑',
      code: 'TASK_BUSY',
      next: 'WAIT_OR_VIEW_TASK',
    })
    const transport = actionErrorInfo(new IpcTransportError('connection lost'))
    expect(transport.code).toBeNull()
    expect(transport.next).toBeNull()
    expect(transport.message).toContain('无法与 GameHub 本地后端通信')
    expect(actionErrorInfo('plain string')).toMatchObject({ message: 'plain string', code: null })
  })

  it('计划过期 / 目标变化 / 预览过期 / 确认项不符时可重新预检，TASK_BUSY 不重复提交', () => {
    expect(shouldReplanAfterError({ code: 'PLAN_EXPIRED', next: 'REPLAN' })).toBe(true)
    expect(shouldReplanAfterError({ code: 'ANY_FUTURE_CODE', next: 'REPLAN' })).toBe(true)
    expect(shouldReplanAfterError({ code: 'RESTORE_PLAN_STALE', next: 'RETRY_OR_REPLAN' })).toBe(true)
    expect(shouldReplanAfterError({ code: 'RESTORE_PREVIEW_CHANGED', next: null })).toBe(true)
    expect(shouldReplanAfterError({ code: 'CONFIRMATIONS_MISMATCH', next: null })).toBe(true)
    expect(shouldReplanAfterError({ code: 'TASK_BUSY', next: 'WAIT_OR_VIEW_TASK' })).toBe(false)
    expect(shouldReplanAfterError({ code: null, next: null })).toBe(false)
  })

  it('TASK_CANNOT_CANCEL 明确引导先继续核对，其他错误保留原消息', () => {
    const cannot = cancelErrorMessage(businessError('TASK_CANNOT_CANCEL', 'WAIT_OR_VIEW_TASK', '任务有在途意图'))
    expect(cannot).toContain('不能安全取消')
    expect(cannot).toContain('任务有在途意图')
    expect(cancelErrorMessage(businessError('TASK_STATE_CONFLICT', 'REFRESH', '任务已结束'))).toBe('任务已结束')
    expect(cancelErrorMessage(new Error('boom'))).toBe('boom')
  })
})

describe('任务后续动作纯函数', () => {
  it('只有 CHECKING / WAITING_USER 才提供继续核对与尝试取消', () => {
    for (const state of ['CHECKING', 'WAITING_USER'] as const) {
      expect(canResumeTask(task({ state }))).toBe(true)
      expect(canAttemptCancelTask(task({ state }))).toBe(true)
    }
    for (const state of ['ACCEPTED', 'RUNNING', 'ROLLING_BACK', 'FINISHED'] as const) {
      expect(canResumeTask(task({ state }))).toBe(false)
      expect(canAttemptCancelTask(task({ state }))).toBe(false)
    }
  })

  it('仅依据终态 error.next=RETRY_LAUNCH_ONLY 提供仅重试启动', () => {
    const error = { code: 'LAUNCH_FAILED', message: '存档已恢复但游戏未启动', next: 'RETRY_LAUNCH_ONLY', taskId: 'task-1' }
    expect(needsLaunchRetry(task({ state: 'FINISHED', error }))).toBe(true)
    expect(needsLaunchRetry(task({ state: 'RUNNING', error }))).toBe(false)
    expect(needsLaunchRetry(task({ state: 'FINISHED', error: { ...error, next: 'RETRY_TASK' } }))).toBe(false)
    expect(needsLaunchRetry(task({ state: 'FINISHED', error: null }))).toBe(false)
  })
})

describe('时间展示', () => {
  it('带时区的 ISO 时间按系统时区展示到分钟；无法解析时原样返回', () => {
    // 测试环境 / CI 的时区可能不同；用本地时间构造一个肯定能解析回相同本地时刻的值。
    const local = new Date(2026, 11, 25, 19, 30, 0)
    const withOffset = local.toISOString().replace('Z', '+00:00')
    expect(formatDateTime(withOffset)).toBe('2026-12-25 19:30')
    expect(formatDateTime('not-a-date')).toBe('not-a-date')
  })
})
