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
export type ArtworkSlot = 'POSTER' | 'ICON' | 'BACKDROP' | 'COVER' | 'LOGO'
export type PickPurpose = 'PROGRAM' | 'SAVE_DIRECTORY' | 'SAVE_FILE' | 'POSTER' | 'ICON' | 'BACKDROP' | 'COVER' | 'LOGO'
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
  | 'CLOUD_BACKUP'
  | 'RESTORE'
  | 'CLEAR_LOCAL'
  | 'UNDO_CLEAR'
  | 'DELETE_GAME'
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
  cloudLatestBackupAt?: string | null
  playtimeSeconds?: number
  lastPlayedAt?: string | null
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
  /** 可读的 provider 名称（例如 `本机 OpenList / WebDAV`），未配置时为 null。 */
  provider: string | null
  message: string
  connectedAt: string | null
}

/** 脱敏的存储绑定视图：不含 username、password 或密文。 */
export interface StorageBindingView {
  bindingId: string
  label: string
  baseUrl: string
  testPrefix: string
  /** 可读名称，例如 `本机 OpenList / WebDAV`。 */
  provider: string
  /** 稳定标识 `webdav-loopback`。 */
  providerId: string
  /** 仅当实时只读检查（或该绑定最近一次检查）成功时为 true。 */
  connected: boolean
  verifiedAt: string | null
  message: string
}

export interface ConnectStorageInput {
  /** 回环 base URL，可含规范挂载路径，例如 `http://127.0.0.1:5244/dav`。 */
  baseUrl: string
  testPrefix: string
  username: string
  /** 仅本次命令使用；绝不回显、不进入日志或持久化结构。 */
  password: string
  label?: string | null
}
export interface CheckStorageInput {
  bindingId?: string | null
}
export interface DisconnectStorageInput {
  bindingId?: string | null
}
export interface DisconnectStorageResult {
  bindingId: string | null
  disconnected: boolean
  message: string
}

export type CloudSnapshotSource = 'CLOUD'
/** 结构完整的云端快照摘要；列表不会下载整个 save.zip。 */
export interface CloudSnapshotInfo {
  snapshotId: string
  gameId: string
  gameName: string
  parentId: string | null
  createdAt: string
  fileCount: number
  totalBytes: number
  archiveSize: number
  manifestSha256: string
  archiveSha256: string
  bindingId: string
  source: CloudSnapshotSource
}
export interface CloudWarning {
  code: string
  message: string
  gameId: string | null
  snapshotId: string | null
}
export interface ListCloudSnapshotsInput {
  gameId: string
  bindingId?: string | null
}
export interface ListCloudSnapshotsResult {
  bindingId: string
  /** 该游戏的 snapshots 目录是否存在；缺失与空目录都不是错误但含义不同。 */
  directoryPresent: boolean
  snapshots: CloudSnapshotInfo[]
  warnings: CloudWarning[]
  listedAt: string
}
export interface ListCloudGamesInput {
  bindingId?: string | null
}
/** 来自最新完整快照 manifest.roots 的展示标签，不是本机可执行/可写路径。 */
export interface CloudRootInfo {
  rootId: string
  path: string
  kind: 'directory' | 'file'
}
export interface CloudGameInfo {
  gameId: string
  gameName: string
  bindingId: string
  snapshotCount: number
  latestSnapshotId: string
  latestCreatedAt: string
  latestTotalBytes: number
  latestArchiveSize: number
  /** 所有完整快照的 save.zip 字节数之和。 */
  totalBytes: number
  roots: CloudRootInfo[]
  snapshots: CloudSnapshotInfo[]
}
export interface ListCloudGamesResult {
  bindingId: string
  /** `GameHub/v1/games` 是否存在；缺失时为空列表 + warning，权限错误是业务错误。 */
  rootPresent: boolean
  games: CloudGameInfo[]
  warnings: CloudWarning[]
  listedAt: string
}

/** 只从顶层目录名得到的找回候选；此时还没有读取 manifest 或 snapshots。 */
export interface CloudGameCandidate {
  gameId: string
  gameName: string
  bindingId: string
}

export interface ListCloudGameCandidatesResult {
  bindingId: string
  rootPresent: boolean
  candidates: CloudGameCandidate[]
  warnings: CloudWarning[]
  listedAt: string
}

export interface CloudRootSelectionInput {
  rootId: string
  selectionId: string
}

/** Register a locally installed program + user-chosen destinations for a cloud game. */
export interface AdoptCloudGameInput {
  editId: string
  bindingId?: string | null
  gameId: string
  snapshotId: string
  programSelectionId: string
  rootSelections: CloudRootSelectionInput[]
}

/** State returned by the bundled, localhost-only OpenList connector. */
export interface EmbeddedOpenListInfo {
  phase: 'RUNNING' | 'CONNECTED' | string
  port: number
  baseUrl: string
  uiUrl: string
  adminUsername: string
  /** Generated local OpenList admin password; kept only in this dialog's memory. */
  adminPassword: string
  bindingId: string | null
  message: string
}

export interface EmbeddedOpenListInput {}

export type DeleteGameMode = 'OFFICIAL' | 'PORTABLE'
export interface DeleteCandidate {
  path: string
  size: number
  scope: 'INSTALL' | 'SAVE'
  modifiedAt: string | number | null
  rootId?: string | null
}
export interface DeleteWarning {
  code: string
  message: string
}
export interface DeletePreview {
  mode: DeleteGameMode
  installDirectory: string | null
  uninstallerPath: string | null
  programPath: string
  installCandidates: DeleteCandidate[]
  saveCandidates: DeleteCandidate[]
  totalFiles: number
  totalBytes: number
  hasCloudBackup: boolean
  cloudBackupSnapshotCount: number
  requiredConfirmations: string[]
  blockers: DeleteWarning[]
  warnings: DeleteWarning[]
  candidateDigest: string
  rootsDigest: string
  installHandledBy: 'GAMEHUB' | 'OFFICIAL_UNINSTALLER'
}
export interface PickDeleteTargetInput {
  kind: 'UNINSTALLER' | 'INSTALL_DIRECTORY'
}
export interface PickDeleteTargetResult {
  path: string | null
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

export interface GameProcessStatus {
  gameId: string
  processState: ProcessState
  playtimeSeconds: number
  lastPlayedAt: string | null
}

export type PlayHistory = Record<string, { startedAt: string; endedAt: string }[]>

export interface ProcessStatusResult {
  games: GameProcessStatus[]
}

export interface AutoBackupSettingView {
  enabled: boolean
  lastSuccessAt: string | null
}

export interface AutoBackupState {
  enabled: boolean
  lastSuccessAt: string | null
  changed: boolean
  fingerprint: string | null
}

export interface PendingAutoUpload {
  gameId: string
  snapshotId: string
  bindingId: string
  requestId: string
  taskId: string | null
}

export interface AutoBackupQueueView {
  currentBindingId: string | null
  pending: PendingAutoUpload[]
}

export interface AutoBackupExitResult {
  enabled: boolean
  changed: boolean
  snapshotId: string | null
  pending: PendingAutoUpload | null
}

export interface DeleteCloudSnapshotResult {
  gameId: string
  snapshotId: string
  deleted: boolean
  remaining: number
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

export interface RegisterProgramPathInput {
  editId: string
  path: string
}

export interface DiscoverSaveCandidatesInput {
  programPath: string
  gameName: string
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
  backdrop?: ArtworkChoice
  cover?: ArtworkChoice
  logo?: ArtworkChoice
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

export interface SuggestedRoot {
  path: string
  kind: RootKind
}

export interface GameRuleMatch {
  name: string
  steamId: number | null
  score: number
  installDirs: string[]
  executables: string[]
  saveRoots: SuggestedRoot[]
}

export interface GameRuleLookup {
  selected: GameRuleMatch | null
  candidates: GameRuleMatch[]
}

export interface GameMediaView {
  steamId: number | null
  fetchedAt: string | null
  backdropUrl: string | null
  coverUrl: string | null
  logoUrl: string | null
  posterUrl: string | null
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

export interface TerminateGameResult {
  gameId: string
  stopped: boolean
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
  | 'CLOUD_BACKUP'
  | 'RESTORE'
  | 'RESTORE_AND_LAUNCH'
  | 'CLEAR_LOCAL'
  | 'UNDO_CLEAR'
  | 'DELETE_GAME'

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

export interface SnapshotMark {
  gameId: string
  snapshotId: string
  bindingId: string | null
  note: string
  keep: boolean
  updatedAt: string
}

export interface SetSnapshotMarkInput {
  gameId: string
  snapshotId: string
  bindingId?: string | null
  note: string
  keep: boolean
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
  deletePreview?: DeletePreview | null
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
  terminateGame: 'terminate_game',
  openLocation: 'open_location',
  getTask: 'get_task',
  getRequest: 'get_request',
  planAction: 'plan_action',
  startAction: 'start_action',
  resumeTask: 'resume_task',
  cancelTask: 'cancel_task',
  listRecoveryItems: 'list_recovery_items',
  listSnapshots: 'list_snapshots',
  connectStorage: 'connect_storage',
  checkStorage: 'check_storage',
  disconnectStorage: 'disconnect_storage',
  listCloudSnapshots: 'list_cloud_snapshots',
  listCloudGames: 'list_cloud_games',
  listCloudGameCandidates: 'list_cloud_game_candidates',
  inspectCloudGame: 'inspect_cloud_game',
  adoptCloudGame: 'adopt_cloud_game',
  startEmbeddedOpenList: 'start_embedded_openlist',
  finishEmbeddedOpenList: 'finish_embedded_openlist',
  openEmbeddedOpenList: 'open_embedded_openlist',
  pickDeleteTarget: 'pick_delete_target',
  openExternalUrl: 'open_external_url',
  fetchLatestRelease: 'fetch_latest_release',
  lookupGameRule: 'lookup_game_rule',
  registerSuggestedRoot: 'register_suggested_root',
  registerProgramPath: 'register_program_path',
  discoverSaveCandidates: 'discover_save_candidates',
  currentGamepad: 'current_gamepad',
  getGameMedia: 'get_game_media',
  fetchGameMedia: 'fetch_game_media',
  getProcessStatuses: 'get_process_statuses',
  getPlayHistory: 'get_play_history',
  getAutoBackup: 'get_auto_backup',
  setAutoBackup: 'set_auto_backup',
  prepareAutoBackup: 'prepare_auto_backup',
  listSnapshotMarks: 'list_snapshot_marks',
  setSnapshotMark: 'set_snapshot_mark',
  createAutoBackupAfterExit: 'create_auto_backup_after_exit',
  listAutoBackupQueue: 'list_auto_backup_queue',
  attachAutoBackupTask: 'attach_auto_backup_task',
  deleteCloudSnapshot: 'delete_cloud_snapshot',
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
  terminateGame: RequestInput
  openLocation: OpenLocationInput
  getTask: GetTaskInput
  getRequest: GetRequestInput
  planAction: PlanActionInput
  startAction: StartActionInput
  resumeTask: TaskIdInput
  cancelTask: TaskIdInput
  listRecoveryItems: ListRecoveryItemsInput
  listSnapshots: ListSnapshotsInput
  connectStorage: ConnectStorageInput
  checkStorage: CheckStorageInput
  disconnectStorage: DisconnectStorageInput
  listCloudSnapshots: ListCloudSnapshotsInput
  listCloudGames: ListCloudGamesInput
  listCloudGameCandidates: ListCloudGamesInput
  inspectCloudGame: ListCloudSnapshotsInput
  adoptCloudGame: AdoptCloudGameInput
  startEmbeddedOpenList: EmbeddedOpenListInput
  finishEmbeddedOpenList: EmbeddedOpenListInput
  openEmbeddedOpenList: EmbeddedOpenListInput
  pickDeleteTarget: PickDeleteTargetInput
  openExternalUrl: { url: string }
  fetchLatestRelease: Record<string, never>
  lookupGameRule: { programPath: string }
  registerSuggestedRoot: { editId: string; path: string; kind: RootKind }
  registerProgramPath: RegisterProgramPathInput
  discoverSaveCandidates: DiscoverSaveCandidatesInput
  currentGamepad: Record<string, never>
  getGameMedia: { gameId: string }
  fetchGameMedia: { gameId: string; steamId: number }
  getProcessStatuses: Record<string, never>
  getPlayHistory: Record<string, never>
  getAutoBackup: { gameId: string }
  setAutoBackup: { gameId: string; enabled: boolean }
  prepareAutoBackup: { gameId: string }
  listSnapshotMarks: { gameId: string }
  setSnapshotMark: SetSnapshotMarkInput
  createAutoBackupAfterExit: { gameId: string }
  listAutoBackupQueue: Record<string, never>
  attachAutoBackupTask: { gameId: string; snapshotId: string; requestId: string; taskId: string }
  deleteCloudSnapshot: { bindingId?: string | null; gameId: string; snapshotId: string }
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
  terminateGame: TerminateGameResult
  openLocation: OpenLocationResult
  getTask: TaskView
  getRequest: RequestView
  planAction: PlanActionResult
  startAction: StartActionResult
  resumeTask: TaskView
  cancelTask: TaskView
  listRecoveryItems: ListRecoveryItemsResult
  listSnapshots: ListSnapshotsResult
  connectStorage: StorageBindingView
  checkStorage: StorageBindingView
  disconnectStorage: DisconnectStorageResult
  listCloudSnapshots: ListCloudSnapshotsResult
  listCloudGames: ListCloudGamesResult
  listCloudGameCandidates: ListCloudGameCandidatesResult
  inspectCloudGame: CloudGameInfo
  adoptCloudGame: GameDetail
  startEmbeddedOpenList: EmbeddedOpenListInfo
  finishEmbeddedOpenList: EmbeddedOpenListInfo
  openEmbeddedOpenList: EmbeddedOpenListInfo
  pickDeleteTarget: PickDeleteTargetResult
  openExternalUrl: boolean
  fetchLatestRelease: unknown
  lookupGameRule: GameRuleLookup
  registerSuggestedRoot: LocalSelection
  registerProgramPath: LocalSelection
  discoverSaveCandidates: SuggestedRoot[]
  currentGamepad: string
  getGameMedia: GameMediaView
  fetchGameMedia: GameMediaView
  getProcessStatuses: ProcessStatusResult
  getPlayHistory: PlayHistory
  getAutoBackup: AutoBackupSettingView
  setAutoBackup: AutoBackupSettingView
  prepareAutoBackup: AutoBackupState
  listSnapshotMarks: SnapshotMark[]
  setSnapshotMark: SnapshotMark
  createAutoBackupAfterExit: AutoBackupExitResult
  listAutoBackupQueue: AutoBackupQueueView
  attachAutoBackupTask: null
  deleteCloudSnapshot: DeleteCloudSnapshotResult
}
