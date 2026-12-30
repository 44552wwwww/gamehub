import { invoke } from '@tauri-apps/api/core'
import {
  COMMAND_NAMES,
  type ApiResponse,
  type AdoptCloudGameInput,
  type ArtworkPreview,
  type BeginEditInput,
  type BeginEditResult,
  type Bootstrap,
  type CancelEditInput,
  type CancelEditResult,
  type CheckStorageInput,
  type CommandInputMap,
  type CommandResultMap,
  type ConnectStorageInput,
  type DisconnectStorageInput,
  type DisconnectStorageResult,
  type EmbeddedOpenListInfo,
  type GameDetail,
  type GetGameInput,
  type GetGameResult,
  type GetRequestInput,
  type GetTaskInput,
  type LaunchGameResult,
  type TerminateGameResult,
  type ListCloudGamesInput,
  type ListCloudGamesResult,
  type ListCloudGameCandidatesResult,
  type ListCloudSnapshotsInput,
  type ListCloudSnapshotsResult,
  type GameRuleLookup,
  type SuggestedRoot,
  type GameMediaView,
  type ProcessStatusResult,
  type AutoBackupSettingView,
  type AutoBackupState,
  type AutoBackupExitResult,
  type AutoBackupQueueView,
  type DeleteCloudSnapshotResult,
  type LocalSelection,
  type RootKind,
  type ListRecoveryItemsInput,
  type ListRecoveryItemsResult,
  type ListGamesResult,
  type ListSnapshotsInput,
  type ListSnapshotsResult,
  type SnapshotMark,
  type LogicalCommand,
  type OpenLocationInput,
  type OpenLocationResult,
  type PickLocalInput,
  type PickLocalResult,
  type RegisterProgramPathInput,
  type DiscoverSaveCandidatesInput,
  type PlanActionInput,
  type PlanActionResult,
  type PreviewArtworkInput,
  type PickDeleteTargetInput,
  type PickDeleteTargetResult,
  type RequestInput,
  type RequestView,
  type SaveGameInput,
  type SaveGameResult,
  type StartActionInput,
  type StartActionResult,
  type StorageBindingView,
  type TaskView,
  type TaskIdInput,
  type UnlinkGameInput,
  type UnlinkGameResult,
} from './contracts'

/** 业务失败：后端已给出可判定的 code，不代表传输失败。 */
export class IpcBusinessError extends Error {
  readonly code: string
  readonly next: string
  readonly taskId: string | null

  constructor(error: { code: string; message: string; next: string; taskId: string | null }) {
    super(error.message)
    this.name = 'IpcBusinessError'
    this.code = error.code
    this.next = error.next
    this.taskId = error.taskId
  }
}

/** 传输异常：没有拿到结构化响应，不能推断请求未被受理。 */
export class IpcTransportError extends Error {
  readonly cause: unknown

  constructor(cause: unknown) {
    const detail = cause instanceof Error ? cause.message : String(cause ?? '')
    super(detail ? `无法与 GameHub 本地后端通信：${detail}` : '无法与 GameHub 本地后端通信')
    this.name = 'IpcTransportError'
    this.cause = cause
  }
}

export function isApiResponse(value: unknown): value is ApiResponse<unknown> {
  if (typeof value !== 'object' || value === null) return false
  const candidate = value as Record<string, unknown>
  if (candidate.ok === true) return 'data' in candidate
  if (candidate.ok !== false) return false
  const error = candidate.error
  if (typeof error !== 'object' || error === null) return false
  const e = error as Record<string, unknown>
  return (
    typeof e.code === 'string' &&
    typeof e.message === 'string' &&
    typeof e.next === 'string' &&
    (e.taskId === null || typeof e.taskId === 'string')
  )
}

/** 把后端两分支响应解包为 data，业务失败抛 IpcBusinessError。 */
export function unwrapResponse<T>(raw: unknown): T {
  if (!isApiResponse(raw)) {
    throw new IpcTransportError('后端响应不符合 GameHub IPC 契约')
  }
  if (!raw.ok) {
    throw new IpcBusinessError(raw.error)
  }
  return raw.data as T
}

type InvokeFn = (command: string, args?: Record<string, unknown>) => Promise<unknown>

/**
 * 唯一 IPC 出口。组件只能调用下面的业务函数，不能直接 invoke。
 * 此函数导出仅用于单元测试注入；业务代码不要使用。
 */
export async function invokeLogical<K extends LogicalCommand>(
  command: K,
  input: CommandInputMap[K],
  invokeFn: InvokeFn = invoke,
): Promise<CommandResultMap[K]> {
  const backendCommand: (typeof COMMAND_NAMES)[K] = COMMAND_NAMES[command]
  let raw: unknown
  try {
    raw = await invokeFn(backendCommand, { input })
  } catch (cause) {
    if (cause instanceof IpcBusinessError || cause instanceof IpcTransportError) throw cause
    throw new IpcTransportError(cause)
  }
  return unwrapResponse<CommandResultMap[K]>(raw)
}

export async function getBootstrap(): Promise<Bootstrap> {
  return invokeLogical('getBootstrap', {})
}

export async function listGames(): Promise<ListGamesResult> {
  return invokeLogical('listGames', {})
}

export async function getGame(input: GetGameInput): Promise<GetGameResult> {
  return invokeLogical('getGame', input)
}

export async function beginEdit(input: BeginEditInput): Promise<BeginEditResult> {
  return invokeLogical('beginEdit', input)
}

export async function cancelEdit(input: CancelEditInput): Promise<CancelEditResult> {
  return invokeLogical('cancelEdit', input)
}

export async function pickLocal(input: PickLocalInput): Promise<PickLocalResult> {
  return invokeLogical('pickLocal', input)
}

export async function previewArtwork(input: PreviewArtworkInput): Promise<ArtworkPreview> {
  return invokeLogical('previewArtwork', input)
}

export async function saveGame(input: SaveGameInput): Promise<SaveGameResult> {
  return invokeLogical('saveGame', input)
}

export async function unlinkGame(input: UnlinkGameInput): Promise<UnlinkGameResult> {
  return invokeLogical('unlinkGame', input)
}

export async function launchGame(input: RequestInput): Promise<LaunchGameResult> {
  return invokeLogical('launchGame', input)
}

export async function terminateGame(input: RequestInput): Promise<TerminateGameResult> {
  return invokeLogical('terminateGame', input)
}

export async function openLocation(input: OpenLocationInput): Promise<OpenLocationResult> {
  return invokeLogical('openLocation', input)
}

export async function getTask(input: GetTaskInput): Promise<TaskView> {
  return invokeLogical('getTask', input)
}

export async function getRequest(input: GetRequestInput): Promise<RequestView> {
  return invokeLogical('getRequest', input)
}

export async function planAction(input: PlanActionInput): Promise<PlanActionResult> {
  return invokeLogical('planAction', input)
}

/** 受理并后台执行。返回时任务已持久化；进度/终态通过 `taskChanged` 事件（或 getTask）观察。 */
export async function startAction(input: StartActionInput): Promise<StartActionResult> {
  return invokeLogical('startAction', input)
}

/**
 * 只恢复核对 / 必要的剩余安全步骤，不会重放删除、上传或恢复。
 * 返回的是进入后台核对前的任务视图；后续变化通过 `taskChanged` 事件观察。
 */
export async function resumeTask(input: TaskIdInput): Promise<TaskView> {
  return invokeLogical('resumeTask', input)
}

/** 只有可以安全取消的保守任务才会结束为 TASK_CANCELLED；否则抛 `TASK_CANNOT_CANCEL`。 */
export async function cancelTask(input: TaskIdInput): Promise<TaskView> {
  return invokeLogical('cancelTask', input)
}

export async function listRecoveryItems(input: ListRecoveryItemsInput): Promise<ListRecoveryItemsResult> {
  return invokeLogical('listRecoveryItems', input)
}

export async function listSnapshots(input: ListSnapshotsInput): Promise<ListSnapshotsResult> {
  return invokeLogical('listSnapshots', input)
}

export async function listSnapshotMarks(input: { gameId: string }): Promise<SnapshotMark[]> {
  return invokeLogical('listSnapshotMarks', input)
}

export async function setSnapshotMark(input: {
  gameId: string
  snapshotId: string
  bindingId?: string | null
  note: string
  keep: boolean
}): Promise<SnapshotMark> {
  return invokeLogical('setSnapshotMark', input)
}

export async function createAutoBackupAfterExit(input: { gameId: string }): Promise<AutoBackupExitResult> {
  return invokeLogical('createAutoBackupAfterExit', input)
}

export async function listAutoBackupQueue(): Promise<AutoBackupQueueView> {
  return invokeLogical('listAutoBackupQueue', {})
}

export async function attachAutoBackupTask(input: {
  gameId: string
  snapshotId: string
  requestId: string
  taskId: string
}): Promise<null> {
  return invokeLogical('attachAutoBackupTask', input)
}

/**
 * 连接本机 WebDAV（OpenList）：输入密码只用于本次命令，后端会 DPAPI 加密保存并做
 * 只读 PROPFIND 探针；返回脱敏视图，失败抛 IpcBusinessError。
 */
export async function connectStorage(input: ConnectStorageInput): Promise<StorageBindingView> {
  return invokeLogical('connectStorage', input)
}

/** 实时只读检查（无 MKCOL/PUT）；只有本次检查成功才返回 connected=true。 */
export async function checkStorage(input: CheckStorageInput = {}): Promise<StorageBindingView> {
  return invokeLogical('checkStorage', input)
}

/** 移除绑定与密文；不删除云端快照或本地存档。 */
export async function disconnectStorage(
  input: DisconnectStorageInput = {},
): Promise<DisconnectStorageResult> {
  return invokeLogical('disconnectStorage', input)
}

/** 列出某游戏在云端结构完整的快照（只读 manifest 摘要，不下载整包）。 */
export async function listCloudSnapshots(
  input: ListCloudSnapshotsInput,
): Promise<ListCloudSnapshotsResult> {
  return invokeLogical('listCloudSnapshots', input)
}

/** 列出云端至少有一个结构完整快照的游戏；半包/无 manifest 的目录不会出现。 */
export async function listCloudGames(input: ListCloudGamesInput = {}): Promise<ListCloudGamesResult> {
  return invokeLogical('listCloudGames', input)
}

export async function listCloudGameCandidates(
  input: ListCloudGamesInput = {},
): Promise<ListCloudGameCandidatesResult> {
  return invokeLogical('listCloudGameCandidates', input)
}

export async function inspectCloudGame(
  input: ListCloudSnapshotsInput,
): Promise<import('./contracts').CloudGameInfo> {
  return invokeLogical('inspectCloudGame', input)
}

export async function openExternalUrl(input: { url: string }): Promise<boolean> {
  return invokeLogical('openExternalUrl', input)
}

export async function fetchLatestRelease(): Promise<unknown> {
  return invokeLogical('fetchLatestRelease', {})
}

export async function lookupGameRule(input: { programPath: string }): Promise<GameRuleLookup> {
  return invokeLogical('lookupGameRule', input)
}

export async function registerSuggestedRoot(input: {
  editId: string
  path: string
  kind: RootKind
}): Promise<LocalSelection> {
  return invokeLogical('registerSuggestedRoot', input)
}

export async function registerProgramPath(input: RegisterProgramPathInput): Promise<LocalSelection> {
  return invokeLogical('registerProgramPath', input)
}

export async function discoverSaveCandidates(input: DiscoverSaveCandidatesInput): Promise<SuggestedRoot[]> {
  return invokeLogical('discoverSaveCandidates', input)
}

export function currentGamepad() { return invokeLogical('currentGamepad', {}) }

export async function getGameMedia(input: { gameId: string }): Promise<GameMediaView> {
  return invokeLogical('getGameMedia', input)
}

const downloads = new Map<string, Promise<GameMediaView>>()
export function fetchGameMedia(input: { gameId: string; steamId: number }): Promise<GameMediaView> {
  const key = `${input.gameId}:${input.steamId}`
  const pending = downloads.get(key)
  if (pending) return pending
  const request = invokeLogical('fetchGameMedia', input).finally(() => downloads.delete(key))
  downloads.set(key, request)
  return request
}

export function getPlayHistory() {
  return invokeLogical('getPlayHistory', {})
}

export async function getProcessStatuses(): Promise<ProcessStatusResult> {
  return invokeLogical('getProcessStatuses', {})
}

export async function getAutoBackup(input: { gameId: string }): Promise<AutoBackupSettingView> {
  return invokeLogical('getAutoBackup', input)
}

export async function setAutoBackup(input: {
  gameId: string
  enabled: boolean
}): Promise<AutoBackupSettingView> {
  return invokeLogical('setAutoBackup', input)
}

export async function prepareAutoBackup(input: { gameId: string }): Promise<AutoBackupState> {
  return invokeLogical('prepareAutoBackup', input)
}

export async function deleteCloudSnapshot(input: {
  bindingId?: string | null
  gameId: string
  snapshotId: string
}): Promise<DeleteCloudSnapshotResult> {
  return invokeLogical('deleteCloudSnapshot', input)
}

/** Register user-picked local program + root destinations for a cloud-discovered game. */
export async function adoptCloudGame(input: AdoptCloudGameInput): Promise<GameDetail> {
  return invokeLogical('adoptCloudGame', input)
}

/** Start/reuse the bundled localhost OpenList and initialize its generated admin. */
export async function startEmbeddedOpenList(): Promise<EmbeddedOpenListInfo> {
  return invokeLogical('startEmbeddedOpenList', {})
}

/** Open the bundled OpenList web UI in the user's browser. */
export async function openEmbeddedOpenList(): Promise<EmbeddedOpenListInfo> {
  return invokeLogical('openEmbeddedOpenList', {})
}

/** After the user adds a working Quark storage in OpenList, auto-create + verify binding. */
export async function finishEmbeddedOpenList(): Promise<EmbeddedOpenListInfo> {
  return invokeLogical('finishEmbeddedOpenList', {})
}

/** Native file/folder picker for DELETE_GAME official uninstaller or dedicated install dir. */
export async function pickDeleteTarget(input: PickDeleteTargetInput): Promise<PickDeleteTargetResult> {
  return invokeLogical('pickDeleteTarget', input)
}

export function createRequestId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `request-${crypto.randomUUID()}`
  }
  return `request-${Date.now()}-${Math.random().toString(36).slice(2)}`
}

/** 仅 UI 辅助。按钮是否可用始终以后端 allowedActions 为准。 */
export function errorText(error: unknown): string {
  if (error instanceof IpcBusinessError) return error.message
  if (error instanceof IpcTransportError) return error.message
  if (error instanceof Error) return error.message
  if (typeof error === 'string' && error.trim()) return error
  return '发生未知错误'
}
