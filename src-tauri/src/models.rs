use crate::error::ApiError;
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: &str = "1.0";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RootKind {
    Directory,
    File,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtworkSlot {
    Poster,
    Backdrop,
    Cover,
    Logo,
    Icon,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PickPurpose {
    Program,
    SaveDirectory,
    SaveFile,
    Poster,
    Backdrop,
    Cover,
    Logo,
    Icon,
}

impl PickPurpose {
    pub fn artwork_slot(self) -> Option<ArtworkSlot> {
        match self {
            Self::Backdrop => Some(ArtworkSlot::Backdrop),
            Self::Cover => Some(ArtworkSlot::Cover),
            Self::Logo => Some(ArtworkSlot::Logo),
            Self::Poster => Some(ArtworkSlot::Poster),
            Self::Icon => Some(ArtworkSlot::Icon),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtworkMode {
    Keep,
    Reset,
    Replace,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InstallState {
    Installed,
    Missing,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProcessState {
    Stopped,
    Running,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaveState {
    Local,
    NewGame,
    Offloaded,
    Missing,
    Unknown,
    NotConfigured,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CloudState {
    Disconnected,
    NoBackup,
    Available,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrimaryAction {
    Launch,
    LaunchOnly,
    StartNew,
    RestoreAndLaunch,
    Relink,
    Running,
    ChooseProgress,
    CheckPath,
    ConnectStorage,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GameAction {
    Launch,
    LaunchOnly,
    StartNew,
    RestoreAndLaunch,
    Relink,
    Running,
    ChooseProgress,
    CheckPath,
    ConnectStorage,
    Edit,
    Unlink,
    ChangePoster,
    ChangeIcon,
    OpenLocation,
    Backup,
    CloudBackup,
    /// Legacy action retained only so old plans/tasks remain readable. It is never planned
    /// or accepted again; see `actions::ERR_OFFLOAD_REMOVED`.
    Offload,
    Restore,
    ClearLocal,
    UndoClear,
    Uninstall,
    DeleteGame,
    FindBackup,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PosterFocus {
    pub x: f64,
    pub y: f64,
}

impl Default for PosterFocus {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SaveRoot {
    pub root_id: String,
    pub kind: RootKind,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GameSummary {
    pub game_id: String,
    pub revision: u64,
    pub name: String,
    pub icon_id: Option<String>,
    pub icon_url: Option<String>,
    pub install_state: InstallState,
    pub process_state: ProcessState,
    pub save_state: SaveState,
    pub cloud_state: CloudState,
    pub cloud_latest_backup_at: Option<String>,
    #[serde(default)]
    pub playtime_seconds: u64,
    #[serde(default)]
    pub last_played_at: Option<String>,
    pub allowed_actions: Vec<GameAction>,
    pub primary_action: PrimaryAction,
    pub rules_version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GameDetail {
    pub game_id: String,
    pub revision: u64,
    pub name: String,
    pub icon_id: Option<String>,
    pub icon_url: Option<String>,
    pub install_state: InstallState,
    pub process_state: ProcessState,
    pub save_state: SaveState,
    pub cloud_state: CloudState,
    pub cloud_latest_backup_at: Option<String>,
    #[serde(default)]
    pub playtime_seconds: u64,
    #[serde(default)]
    pub last_played_at: Option<String>,
    pub allowed_actions: Vec<GameAction>,
    pub primary_action: PrimaryAction,
    pub rules_version: u64,
    pub program_path: String,
    pub roots: Vec<SaveRoot>,
    pub poster_id: Option<String>,
    pub poster_url: Option<String>,
    pub poster_focus: PosterFocus,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredAppearance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_id: Option<String>,
    pub poster_id: Option<String>,
    pub icon_id: Option<String>,
    pub poster_focus: PosterFocus,
}

impl Default for StoredAppearance {
    fn default() -> Self {
        Self {
            backdrop_id: None,
            cover_id: None,
            logo_id: None,
            poster_id: None,
            icon_id: None,
            poster_focus: PosterFocus::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredGame {
    pub game_id: String,
    pub revision: u64,
    pub name: String,
    pub program_path: String,
    pub roots: Vec<SaveRoot>,
    pub appearance: StoredAppearance,
    pub rules_version: u64,
    pub save_state: SaveState,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFile {
    pub schema_version: String,
    pub next_sequence: u64,
    pub games: Vec<StoredGame>,
}

impl LibraryFile {
    pub fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_owned(),
            next_sequence: 1,
            games: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatus {
    pub state: StorageState,
    pub provider: Option<String>,
    pub message: String,
    pub connected_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StorageState {
    Disconnected,
    NeedsAuth,
    Connected,
    Error,
}

impl StorageStatus {
    pub fn disconnected() -> Self {
        Self {
            state: StorageState::Disconnected,
            provider: None,
            message: "未连接网盘".to_owned(),
            connected_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    Accepted,
    Running,
    Checking,
    WaitingUser,
    RollingBack,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgress {
    pub phase: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskResult {
    pub completed_steps: Vec<String>,
    pub retained_items: Vec<String>,
    pub failed_items: Vec<String>,
    pub removed_bytes: u64,
    pub restored_files: u64,
    pub launch_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskView {
    pub task_id: String,
    pub request_id: String,
    pub game_id: String,
    pub binding_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub action: String,
    pub state: TaskState,
    pub seq: u64,
    pub progress: Option<TaskProgress>,
    pub error: Option<ApiError>,
    pub result: Option<TaskResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GameProcessStatus {
    pub game_id: String,
    pub process_state: ProcessState,
    pub playtime_seconds: u64,
    pub last_played_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStatusResult {
    pub games: Vec<GameProcessStatus>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyInput {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskChangedEvent {
    pub task_id: String,
    pub request_id: String,
    pub game_id: String,
    pub binding_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub action: String,
    pub state: TaskState,
    pub seq: u64,
    pub progress: Option<TaskProgress>,
    pub error: Option<ApiError>,
    pub result: Option<TaskResult>,
    pub recoverable_error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Bootstrap {
    pub schema_version: String,
    pub games: Vec<GameSummary>,
    pub storage: StorageStatus,
    pub tasks: Vec<TaskView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ListGamesResult {
    pub games: Vec<GameSummary>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetGameInput {
    pub game_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GetGameResult {
    pub game: GameDetail,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginEditInput {
    pub game_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BeginEditResult {
    pub edit_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelEditInput {
    pub edit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelEditResult {
    pub cancelled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickLocalInput {
    pub edit_id: String,
    pub purpose: PickPurpose,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalSelection {
    pub selection_id: String,
    pub path: String,
    pub file_name: String,
    pub purpose: PickPurpose,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PickLocalResult {
    pub selection: Option<LocalSelection>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewArtworkInput {
    pub edit_id: String,
    pub selection_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArtworkPreview {
    pub preview_id: String,
    pub slot: ArtworkSlot,
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub file_name: String,
    pub byte_length: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtworkChoice {
    pub mode: ArtworkMode,
    pub preview_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceInput {
    pub backdrop: Option<ArtworkChoice>,
    pub cover: Option<ArtworkChoice>,
    pub logo: Option<ArtworkChoice>,
    pub expected_revision: u64,
    pub poster: ArtworkChoice,
    pub icon: ArtworkChoice,
    pub poster_focus: PosterFocus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootInput {
    pub root_id: Option<String>,
    pub kind: RootKind,
    pub selection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveGameInput {
    pub edit_id: String,
    pub game_id: Option<String>,
    pub expected_revision: u64,
    pub name: String,
    pub program_selection_id: Option<String>,
    pub roots: Vec<RootInput>,
    pub appearance: AppearanceInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SaveGameResult {
    pub game: GameDetail,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestInput {
    pub game_id: String,
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UnlinkGameResult {
    pub game_id: String,
    pub unlinked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LaunchGameResult {
    pub game_id: String,
    pub launched: bool,
    pub pid: Option<u32>,
    pub process_state: ProcessState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TerminateGameResult {
    pub game_id: String,
    pub stopped: bool,
    pub process_state: ProcessState,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenLocationInput {
    pub game_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenLocationResult {
    pub opened: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTaskInput {
    pub task_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRequestInput {
    pub request_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_contracts_use_expected_wire_values() {
        assert_eq!(
            serde_json::to_string(&RootKind::Directory).unwrap(),
            "\"DIRECTORY\""
        );
        assert_eq!(
            serde_json::to_string(&ArtworkMode::Replace).unwrap(),
            "\"REPLACE\""
        );
        assert_eq!(
            serde_json::to_string(&SaveState::NewGame).unwrap(),
            "\"NEW_GAME\""
        );
        assert_eq!(
            serde_json::to_string(&TaskState::RollingBack).unwrap(),
            "\"ROLLING_BACK\""
        );
    }

    #[test]
    fn poster_focus_defaults_to_center() {
        assert_eq!(PosterFocus::default(), PosterFocus { x: 0.5, y: 0.5 });
    }
}
