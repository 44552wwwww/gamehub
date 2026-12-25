/**
 * 前后端共用契约的 TypeScript 镜像。
 * Rust 侧字段统一 camelCase；时间带偏移；空值用 null；空列表用 []。
 */

export interface ApiErrorInfo {
  code: string
  message: string
  next: string
  taskId: string | null
}

export type ApiResponse<T> =
  | { ok: true; data: T }
  | { ok: false; error: ApiErrorInfo }

export type RootKind = 'DIRECTORY' | 'FILE'
export type ArtworkSlot = 'POSTER' | 'ICON'
export type PickPurpose = 'PROGRAM' | 'SAVE_DIRECTORY' | 'SAVE_FILE' | 'POSTER' | 'ICON'
export type ArtworkMode = 'KEEP' | 'RESET' | 'REPLACE'

export type InstallState = 'INSTALLED' | 'MISSING'
export type ProcessState = 'STOPPED' | 'RUNNING' | 'UNKNOWN'
export type SaveState =
  | 'LOCAL'
  | 'NEW_GAME'
  | 'OFFLOADED'
  | 'MISSING'
  | 'UNKNOWN'
  | 'NOT_CONFIGURED'
export type CloudState = 'DISCONNECTED' | 'NO_BACKUP' | 'AVAILABLE' | 'UNKNOWN'

export type PrimaryAction =
  | 'LAUNCH'
  | 'LAUNCH_ONLY'
  | 'START_NEW'
  | 'RESTORE_AND_LAUNCH'
  | 'RELINK'
  | 'RUNNING'
  | 'CHOOSE_PROGRESS'
  | 'CHECK_PATH'
  | 'CONNECT_STORAGE'

export type GameAction =
  | PrimaryAction
  | 'EDIT'
  | 'UNLINK'
  | 'CHANGE_POSTER'
  | 'CHANGE_ICON'
  | 'OPEN_LOCATION'
  | 'BACKUP'
  | 'OFFLOAD'
  | 'RESTORE'
  | 'CLEAR_LOCAL'
  | 'UNDO_CLEAR'
  | 'UNINSTALL'
  | 'FIND_BACKUP'

export interface PosterFocus {
  /** 0..1，0.5 表示居中。 */
  x: number
  y: number
}

export interface SaveRoot {
  rootId: string
  kind: RootKind
  path: string
}

export interface GameSummary {
  gameId: string
  revision: number
  name: string
  iconId: string | null
  iconUrl: string | null
  installState: InstallState
  processState: ProcessState
  saveState: SaveState
  cloudState: CloudState
  allowedActions: GameAction[]
  primaryAction: PrimaryAction
  rulesVersion: number
}

export interface GameDetail extends GameSummary {
  programPath: string
  roots: SaveRoot[]
  posterId: string | null
  posterUrl: string | null
  posterFocus: PosterFocus
  createdAt: string
  updatedAt: string
}

export interface StorageStatus {
  state: 'DISCONNECTED' | 'NEEDS_AUTH' | 'CONNECTED' | 'ERROR'
  provider: 'QUARK_LOCAL_WEBDAV' | null
  message: string
  connectedAt: string | null
}

export type TaskState =
  | 'ACCEPTED'
  | 'RUNNING'
  | 'CHECKING'
  | 'WAITING_USER'
  | 'ROLLING_BACK'
  | 'FINISHED'

export interface TaskProgress {
  phase: string
  completedBytes: number
  totalBytes: number
}

export interface TaskResult {
  completedSteps: string[]
  retainedItems: string[]
  failedItems: string[]
  removedBytes: number
  restoredFiles: number
  launchState: string
}

export interface TaskView {
  taskId: string
  requestId: string
  gameId: string
  bindingId: string | null
  snapshotId: string | null
  action: string
  state: TaskState
  seq: number
  progress: TaskProgress | null
  error: ApiErrorInfo | null
  result: TaskResult | null
}

export interface TaskChangedEvent extends TaskView {
  recoverableErrorCode: string | null
}

export interface Bootstrap {
  schemaVersion: string
  games: GameSummary[]
  storage: StorageStatus
  tasks: TaskView[]
}

export interface GetBootstrapInput {}
export interface ListGamesInput {}
export interface ListGamesResult {
  games: GameSummary[]
}
export interface GetGameInput {
  gameId: string
}
export interface GetGameResult {
  game: GameDetail
}

export interface BeginEditInput {
  gameId: string | null
}
export interface BeginEditResult {
  editId: string
}
export interface CancelEditInput {
  editId: string
}
export interface CancelEditResult {
  cancelled: boolean
}

export interface PickLocalInput {
  editId: string
  purpose: PickPurpose
}
export interface LocalSelection {
  selectionId: string
  path: string
  fileName: string
  purpose: PickPurpose
}
export interface PickLocalResult {
  /** 用户取消时 selection = null，不视为业务错误。 */
  selection: LocalSelection | null
}

export interface PreviewArtworkInput {
  editId: string
  selectionId: string
}
export interface ArtworkPreview {
  previewId: string
  slot: ArtworkSlot
  dataUrl: string
  width: number
  height: number
  fileName: string
  byteLength: number
}

export interface ArtworkChoice {
  mode: ArtworkMode
  previewId: string | null
}

export interface AppearanceInput {
  expectedRevision: number
  poster: ArtworkChoice
  icon: ArtworkChoice
  posterFocus: PosterFocus
}

export interface RootInput {
  /** 已登记根保留时传原 rootId；新根传 null。 */
  rootId: string | null
  kind: RootKind
  /** 新根必须引用 pickLocal 返回的本次草稿凭据；保留原根时为 null。 */
  selectionId: string | null
}

export interface SaveGameInput {
  editId: string
  gameId: string | null
  expectedRevision: number
  name: string
  /** null 仅在编辑已有游戏且不更换程序时允许。 */
  programSelectionId: string | null
  roots: RootInput[]
  appearance: AppearanceInput
}
export interface SaveGameResult {
  game: GameDetail
}

export interface RequestInput {
  gameId: string
  requestId: string
}
export interface UnlinkGameInput extends RequestInput {}
export interface UnlinkGameResult {
  gameId: string
  unlinked: boolean
}
export interface LaunchGameResult {
  gameId: string
  launched: boolean
  pid: number | null
  processState: ProcessState
}

export interface OpenLocationInput {
  gameId: string
}
export interface OpenLocationResult {
  opened: boolean
}

export interface GetTaskInput {
  taskId: string
}
export interface GetRequestInput {
  requestId: string
}

export interface RequestView {
  requestId: string
  planId: string
  taskId: string
  originalRequestId: string
  fingerprint: string
  gameId: string
  action: string
  bindingId: string | null
  snapshotId: string | null
  options: Record<string, unknown>
  acceptedAt: string
}

/** 可进入任务层的业务动作（与 Rust `JobAction` 一致）。 */
export type JobAction =
  | 'BACKUP'
  | 'OFFLOAD'
  | 'RESTORE'
  | 'RESTORE_AND_LAUNCH'
  | 'CLEAR_LOCAL'
  | 'UNDO_CLEAR'
  | 'UNINSTALL'

export type SnapshotSource = 'LOCAL'
export type RestoreAction = 'CREATE' | 'REPLACE' | 'DELETE'
export type DirectoryStrategy = 'REPLACE' | 'MERGE'
export type RecoveryStatus = 'AVAILABLE' | 'UNDONE'

/** 本地受管快照（`snapshots/{gameId}/{snapshotId}/save.zip + manifest.json`），不是云端快照。 */
export interface SnapshotInfo {
  snapshotId: string
  gameId: string
  gameName: string
  createdAt: string
  parentId: string | null
  fileCount: number
  totalBytes: number
  manifestSha256: string
  archiveSha256: string
  source: SnapshotSource
}

export interface RestorePreviewTarget {
  rootId: string
  path: string
  directoryStrategy?: DirectoryStrategy
}

export interface RestorePreviewItem {
  index: number
  rootId: string
  path: string
  archivePath: string
  action: RestoreAction
  target: string
  staged: string | null
  snapshotSize: number | null
  snapshotSha256: string | null
  currentSize: number | null
  currentSha256: string | null
}

/** planAction 返回的只读差异预览（与 Rust `saves::restore::RestorePlan` 同形）。 */
export interface RestorePreview {
  snapshotId: string
  manifestSha256: string
  defaultStrategy: DirectoryStrategy
  targets: RestorePreviewTarget[]
  items: RestorePreviewItem[]
  unchangedFiles: number
  unchangedBytes: number
  createFiles: number
  replaceFiles: number
  deleteFiles: number
  restoreBytes: number
  deleteBytes: number
}

/** 可撤销清空的恢复项；`recoveryId` 即 `UNDO_CLEAR` 的 `options.recoveryId`。 */
export interface RecoveryItem {
  recoveryId: string
  gameId: string
  taskId: string | null
  createdAt: string
  totalBytes: number
  fileCount: number
  status: RecoveryStatus
}

export interface ActionPlan {
  planId: string
  gameId: string
  action: JobAction
  bindingId: string | null
  snapshotId: string | null
  options: Record<string, unknown>
  optionsDigest: string
  requestFingerprint: string
  targetFingerprint: string | null
  requiredConfirmations: string[]
  allowedCleanup: string[]
  createdAt: string
  expiresAt: string
}

export interface PlanActionInput {
  gameId: string
  action: JobAction
  bindingId?: string | null
  snapshotId?: string | null
  /** 本地动作只接受空对象；UNDO_CLEAR 只接受 `{ recoveryId }`。 */
  options?: Record<string, unknown>
}

/**
 * planAction 的返回：不可变 `ActionPlan` 字段 + 预检事实。
 * `restorePreview` / `snapshot` / `recovery` 只在对应动作有值，否则为 null。
 */
export interface PlanActionResult extends ActionPlan {
  message: string
  restorePreview: RestorePreview | null
  snapshot: SnapshotInfo | null
  recovery: RecoveryItem | null
}

export interface StartActionInput {
  planId: string
  requestId: string
  /** 必须与计划 `requiredConfirmations` 集合完全一致；按当前预检重新确认。 */
  confirmations?: string[]
}

export interface StartActionResult {
  task: TaskView
  requestId: string
  originalRequestId: string
  created: boolean
}

export interface TaskIdInput {
  taskId: string
}

export interface ListSnapshotsInput {
  gameId: string
  /** 预留的网盘绑定标识；当前未接入网盘，被忽略，只返回本地受管快照。 */
  bindingId?: string | null
}
export interface ListSnapshotsResult {
  snapshots: SnapshotInfo[]
}

export interface ListRecoveryItemsInput {
  gameId: string
  includeUndone?: boolean
}
export interface ListRecoveryItemsResult {
  items: RecoveryItem[]
}

/** 逻辑命令 → 后端蛇形命令名。只能由 ipc/client.ts 使用。 */
export const COMMAND_NAMES = {
  getBootstrap: 'get_bootstrap',
  listGames: 'list_games',
  getGame: 'get_game',
  beginEdit: 'begin_edit',
  cancelEdit: 'cancel_edit',
  pickLocal: 'pick_local',
  previewArtwork: 'preview_artwork',
  saveGame: 'save_game',
  unlinkGame: 'unlink_game',
  launchGame: 'launch_game',
  openLocation: 'open_location',
  getTask: 'get_task',
  getRequest: 'get_request',
  planAction: 'plan_action',
  startAction: 'start_action',
  resumeTask: 'resume_task',
  cancelTask: 'cancel_task',
  listRecoveryItems: 'list_recovery_items',
  listSnapshots: 'list_snapshots',
} as const

export type LogicalCommand = keyof typeof COMMAND_NAMES

/** 每个逻辑命令的入参类型。所有命令都只有唯一 input 对象。 */
export interface CommandInputMap {
  getBootstrap: GetBootstrapInput
  listGames: ListGamesInput
  getGame: GetGameInput
  beginEdit: BeginEditInput
  cancelEdit: CancelEditInput
  pickLocal: PickLocalInput
  previewArtwork: PreviewArtworkInput
  saveGame: SaveGameInput
  unlinkGame: UnlinkGameInput
  launchGame: RequestInput
  openLocation: OpenLocationInput
  getTask: GetTaskInput
  getRequest: GetRequestInput
  planAction: PlanActionInput
  startAction: StartActionInput
  resumeTask: TaskIdInput
  cancelTask: TaskIdInput
  listRecoveryItems: ListRecoveryItemsInput
  listSnapshots: ListSnapshotsInput
}

/** 命令返回值（已解包 data）。 */
export interface CommandResultMap {
  getBootstrap: Bootstrap
  listGames: ListGamesResult
  getGame: GetGameResult
  beginEdit: BeginEditResult
  cancelEdit: CancelEditResult
  pickLocal: PickLocalResult
  previewArtwork: ArtworkPreview
  saveGame: SaveGameResult
  unlinkGame: UnlinkGameResult
  launchGame: LaunchGameResult
  openLocation: OpenLocationResult
  getTask: TaskView
  getRequest: RequestView
  planAction: PlanActionResult
  startAction: StartActionResult
  resumeTask: TaskView
  cancelTask: TaskView
  listRecoveryItems: ListRecoveryItemsResult
  listSnapshots: ListSnapshotsResult
}
