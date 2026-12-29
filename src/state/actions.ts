import { IpcBusinessError, errorText } from '../ipc/client'
import type {
  DirectoryStrategy,
  JobAction,
  RestoreAction,
  RestorePreviewItem,
  TaskView,
} from '../ipc/contracts'
import { formatBytes } from '../utils/format'

export const ACTION_LABELS: Record<JobAction, string> = {
  BACKUP: '本地备份',
  CLOUD_BACKUP: '云备份',
  RESTORE: '恢复存档',
  RESTORE_AND_LAUNCH: '恢复并启动',
  CLEAR_LOCAL: '清空本地存档',
  UNDO_CLEAR: '撤销清空',
  DELETE_GAME: '删除游戏',
}

export function actionLabel(action: string): string {
  return (ACTION_LABELS as Record<string, string>)[action] ?? action
}

export function taskLabel(task: TaskView): string {
  if (task.action === 'OFFLOAD') return '旧版上传任务（已停用）'
  if (task.action === 'CLOUD_BACKUP' && task.snapshotId?.startsWith('snap-auto-')) return '自动云备份'
  return actionLabel(task.action)
}

/** 只有真正会删除本地内容的动作才使用危险色。 */
export function isDangerAction(action: string): boolean {
  return action === 'CLEAR_LOCAL' || action === 'DELETE_GAME'
}

export function submitLabel(action: string): string {
  switch (action) {
    case 'BACKUP':
      return '备份到本机'
    case 'RESTORE':
      return '确认恢复'
    case 'RESTORE_AND_LAUNCH':
      return '确认恢复并启动'
    case 'CLEAR_LOCAL':
      return '清空本地存档'
    case 'UNDO_CLEAR':
      return '确认撤销清空'
    case 'CLOUD_BACKUP':
      return '确认上传'
    case 'DELETE_GAME':
      return '确认删除游戏'
    default:
      return '确认'
  }
}

export interface ConfirmationEntry {
  key: string
  label: string
}

const CONFIRMATION_COPY: Record<string, string> = {
  REPLACE_LOCAL: '我已核对差异，同意改写本地存档',
  CLEAR_LOCAL: '我确认清空已登记的本地存档',
  DELETE_GAME: '我确认删除游戏和本地存档，此操作不可撤销',
  DELETE_WITHOUT_CLOUD_BACKUP: '我了解尚未确认云备份，仍要删除',
}

/**
 * 把后端返回的 `requiredConfirmations` 逐项变成 checkbox；顺序与后端一致。
 * 未知确认项也必须逐项勾选，不能静默放行。
 */
export function confirmationEntries(required: readonly string[] | null | undefined): ConfirmationEntry[] {
  return (required ?? []).map(key => ({ key, label: CONFIRMATION_COPY[key] ?? `我确认：${key}` }))
}

/** 提交给 `startAction` 的 confirmations 必须与计划集合完全一致，按后端顺序提交。 */
export function confirmationsMatch(required: readonly string[], checked: readonly string[]): boolean {
  if (required.length !== checked.length) return false
  const selected = new Set(checked)
  if (selected.size !== required.length) return false
  return required.every((key) => selected.has(key))
}

export function restoreActionText(action: RestoreAction): string {
  switch (action) {
    case 'CREATE':
      return '新建'
    case 'REPLACE':
      return '替换'
    case 'DELETE':
      return '删除'
    default:
      return action
  }
}

/** 差异项的行内大小：新内容看 snapshotSize，仅删除项看即将移除的 currentSize。 */
export function restoreItemSizeText(item: RestorePreviewItem): string {
  if (item.action === 'DELETE') {
    return item.currentSize === null ? '将删除' : `将删除 ${formatBytes(item.currentSize)}`
  }
  const snapshot = item.snapshotSize === null ? '' : formatBytes(item.snapshotSize)
  if (item.action === 'REPLACE' && item.currentSize !== null) {
    return `当前 ${formatBytes(item.currentSize)} → 快照 ${snapshot}`
  }
  return snapshot ? `快照 ${snapshot}` : ''
}

export function strategyText(strategy: DirectoryStrategy | null | undefined): string {
  if (strategy === 'MERGE') return '合并目录，保留快照外的文件'
  if (strategy === 'REPLACE') return '整体替换存档目录'
  return '请核对文件变化'
}

export interface ActionErrorInfo {
  message: string
  code: string | null
  next: string | null
}

export function actionErrorInfo(error: unknown): ActionErrorInfo {
  if (error instanceof IpcBusinessError) {
    return { message: error.message, code: error.code, next: error.next }
  }
  return { message: errorText(error), code: null, next: null }
}

const REPLAN_CODES: ReadonlySet<string> = new Set([
  'PLAN_NOT_FOUND',
  'PLAN_EXPIRED',
  'PLAN_TARGET_CHANGED',
  'CONFIRMATIONS_MISMATCH',
  'RESTORE_PLAN_STALE',
  'RESTORE_PREVIEW_CHANGED',
  'RESTORE_PREVIEW_MISSING',
  'REQUEST_CONFLICT',
])

/**
 * 由后端 error.code / next 决定是否给用户“重新预检”入口：
 * 计划过期、目标变化、预览过期或确认项不一致都不能盲目重发同一个 planId。
 */
export function shouldReplanAfterError(info: Pick<ActionErrorInfo, 'code' | 'next'>): boolean {
  if (info.next === 'REPLAN') return true
  return typeof info.code === 'string' && REPLAN_CODES.has(info.code)
}

/** `cancelTask` 只有保守任务允许；`TASK_CANNOT_CANCEL` 时引导先核对，而不是谎报已取消。 */
export function cancelErrorMessage(error: unknown): string {
  const info = actionErrorInfo(error)
  if (info.code === 'TASK_CANNOT_CANCEL') {
    return `不能安全取消：${info.message}`
  }
  return info.message
}

/** 只有重启后保守停留的 CHECKING / WAITING_USER 才可显式继续核对。 */
export function canResumeTask(task: TaskView): boolean {
  return task.state === 'CHECKING' || task.state === 'WAITING_USER'
}

/** 后端仍会严格判定，不能安全取消时返回 TASK_CANNOT_CANCEL。 */
export function canAttemptCancelTask(task: TaskView): boolean {
  return task.state === 'CHECKING'
}

/**
 * RESTORE_AND_LAUNCH 恢复成功但启动失败：只能仅重试启动，不能重放恢复。
 * 依据后端 `error.next === 'RETRY_LAUNCH_ONLY'`，不通过 action 名称猜测。
 */
export function needsLaunchRetry(task: TaskView): boolean {
  return task.state === 'FINISHED' && task.error?.next === 'RETRY_LAUNCH_ONLY'
}
