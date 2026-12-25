//! T11：本地/模拟的卸载安全内核。
//!
//! 本模块是纯安全策略与“只读计划 + 可注入执行器”：
//!
//! 1. [`plan_uninstall`] 只读地生成 [`UninstallPlan`]。它不会删除、创建或写入
//!    游戏目录，也不会读取 Windows 注册表。注册卸载入口必须由调用方作为
//!    [`RegisteredUninstaller`] 传入。
//! 2. PORTABLE（用户明确指定专属根）才枚举候选文件；REGISTERED（Windows 登记
//!    卸载入口）只生成调用卸载器的计划，不自行枚举或删除安装目录。
//! 3. 归属未知、没有专属根、没有登记入口时，计划是 [`UninstallMode::GuidanceOnly`]，
//!    只给出打开安装目录 / Windows 卸载入口的手动引导，绝不自动清理。
//! 4. 执行前：[`execute_uninstall`] 会重新核对每个候选的身份（大小、修改时间、
//!    可选文件 ID）、重走受保护路径检查、确认未过期且已由用户确认。任何一项不通过
//!    都不删除任何文件。
//! 5. 删除只通过注入的 [`FileOps`]；登记卸载器只通过注入的 [`UninstallDriver`]。
//!    测试替身只在 `cfg(test)` 下提供，生产代码不包含真实卸载器调用。
//! 6. [`UninstallConfirmation`] 是一次性凭据：执行副作用前会置 `consumed = true`。
//!    同一个凭据再次执行会被拒绝（`CONFIRMATION_ALREADY_USED`），因此卸载器返回
//!    超时/未知结果后，不可能在同一次确认中再次调用。
//!
//! 上层（service / Tauri 命令）的职责见各公开结构体的文档；特别要注意：
//! - 计划应由后端生成并保存在后端，前端只传 `planId` 与用户确认，不能把整个
//!   [`UninstallPlan`] 或候选列表当作可信输入传回。
//! - `save_protection` 只有在真正完成云回读或外部备份验证后才能填入
//!   `verified: true` 的证据；本模块不会、也无法代替上层验证。
//! - 计划过期、被阻塞、未确认时执行函数不会产生任何副作用。

use crate::error::{ApiError, AppResult};
use crate::path_policy::{
    canonical_existing_no_link, is_forbidden_save_root, is_same_or_descendant, paths_overlap,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// 计划默认有效期（秒）。过期计划必须重新生成，不能执行。
pub const DEFAULT_PLAN_TTL_SECS: u64 = 15 * 60;

// ---- 计划阻塞码（`PlanBlocker::code`） ------------------------------------

pub const BLOCKER_OWNERSHIP_UNKNOWN: &str = "OWNERSHIP_UNKNOWN";
pub const BLOCKER_DEDICATED_ROOT_REQUIRED: &str = "DEDICATED_ROOT_REQUIRED";
pub const BLOCKER_REGISTERED_UNINSTALLER_REQUIRED: &str = "REGISTERED_UNINSTALLER_REQUIRED";
pub const BLOCKER_REGISTERED_UNINSTALLER_INVALID: &str = "REGISTERED_UNINSTALLER_INVALID";
pub const BLOCKER_REGISTERED_UNINSTALLER_UNAVAILABLE: &str = "REGISTERED_UNINSTALLER_UNAVAILABLE";
pub const BLOCKER_ROOT_FORBIDDEN: &str = "ROOT_FORBIDDEN";
pub const BLOCKER_ROOT_OVERLAPS_PROTECTED: &str = "ROOT_OVERLAPS_PROTECTED";
pub const BLOCKER_PROGRAM_OUTSIDE_DEDICATED_ROOT: &str = "PROGRAM_OUTSIDE_DEDICATED_ROOT";
pub const BLOCKER_SCAN_INCOMPLETE: &str = "SCAN_INCOMPLETE";
pub const BLOCKER_SAVE_BACKUP_REQUIRED: &str = "SAVE_BACKUP_REQUIRED";
pub const BLOCKER_SAVE_STATE_UNKNOWN: &str = "SAVE_STATE_UNKNOWN";
pub const BLOCKER_SAVE_LOCATIONS_UNREGISTERED: &str = "SAVE_LOCATIONS_UNREGISTERED";

// ---- 计划警告码（`PlanWarning::code`） ------------------------------------

pub const WARN_PROGRAM_MISSING: &str = "PROGRAM_MISSING";
pub const WARN_PROTECTED_PATHS_SKIPPED: &str = "PROTECTED_PATHS_SKIPPED";
pub const WARN_LINKS_SKIPPED: &str = "LINKS_SKIPPED";
pub const WARN_PROTECTED_EVIDENCE_UNVERIFIED: &str = "SAVE_PROTECTION_EVIDENCE_UNVERIFIED";
pub const WARN_REGISTERED_UNINSTALLER_ONLY: &str = "REGISTERED_UNINSTALLER_ONLY";
pub const WARN_UNINSTALLER_VERIFICATION_REQUIRED: &str = "UNINSTALLER_VERIFICATION_REQUIRED";
pub const WARN_DIRECTORY_RETAINED: &str = "DIRECTORY_RETAINED";
pub const WARN_CANDIDATE_MISSING: &str = "CANDIDATE_MISSING";

// ---- 执行回执错误码（`ApiError::code`） -----------------------------------

pub const ERROR_PLAN_BLOCKED: &str = "PLAN_BLOCKED";
pub const ERROR_PLAN_EXPIRED: &str = "PLAN_EXPIRED";
pub const ERROR_CONFIRMATION_REQUIRED: &str = "CONFIRMATION_REQUIRED";
pub const ERROR_CONFIRMATION_ALREADY_USED: &str = "CONFIRMATION_ALREADY_USED";
pub const ERROR_PLAN_TAMPERED: &str = "PLAN_TAMPERED";
pub const ERROR_PLAN_INVALID: &str = "PLAN_INVALID";
pub const ERROR_ROOT_CHANGED: &str = "DEDICATED_ROOT_CHANGED";
pub const ERROR_ROOT_FORBIDDEN: &str = "ROOT_FORBIDDEN";
pub const ERROR_PROTECTED_PATH_CHANGED: &str = "PROTECTED_PATH_CHANGED";
pub const ERROR_CANDIDATE_IDENTITY_CHANGED: &str = "CANDIDATE_IDENTITY_CHANGED";
pub const ERROR_CANDIDATE_STAT_FAILED: &str = "CANDIDATE_STAT_FAILED";
pub const ERROR_FILE_DELETE_FAILED: &str = "FILE_DELETE_FAILED";
pub const ERROR_UNINSTALLER_FAILED: &str = "UNINSTALLER_FAILED";
pub const ERROR_UNINSTALLER_TIMEOUT: &str = "UNINSTALLER_TIMEOUT";
pub const ERROR_UNINSTALLER_UNKNOWN: &str = "UNINSTALLER_RESULT_UNKNOWN";
pub const ERROR_INVALID_PROTECTED_PATH: &str = "INVALID_PROTECTED_PATH";

/// 安装/归属类型。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InstallKind {
    /// 免安装游戏：只有用户明确指定的专属根目录才可自动清理。
    Portable,
    /// Windows 登记卸载入口：由注入的卸载器处理，模块不自行枚举安装目录。
    Registered,
    /// 归属无法确认：只能给出手动引导。
    Unknown,
}

/// 受保护路径类别。`SaveRoot` 会参与内置存档保护；其余类别用于统一禁止/跳过。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProtectedKind {
    SaveRoot,
    OtherGame,
    GameHubData,
    Recovery,
    Artwork,
    SharedLibrary,
    Registration,
    Other,
}

impl ProtectedKind {
    fn label(self) -> &'static str {
        match self {
            Self::SaveRoot => "存档根",
            Self::OtherGame => "其它游戏",
            Self::GameHubData => "GameHub 数据目录",
            Self::Recovery => "保护副本/回收目录",
            Self::Artwork => "海报/图标资源目录",
            Self::SharedLibrary => "共享库",
            Self::Registration => "游戏登记数据",
            Self::Other => "其它受保护路径",
        }
    }
}

/// 一条受保护路径。调用方负责给出完整列表：本游戏存档根、
/// 其它游戏程序及其根、保护副本、配图目录、登记数据、共享库等。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedPath {
    pub path: PathBuf,
    pub kind: ProtectedKind,
    #[serde(default)]
    pub label: Option<String>,
}

impl ProtectedPath {
    pub fn new(kind: ProtectedKind, path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kind,
            label: None,
        }
    }

    pub fn labelled(kind: ProtectedKind, path: impl Into<PathBuf>, label: &str) -> Self {
        Self {
            path: path.into(),
            kind,
            label: Some(label.to_owned()),
        }
    }
}

/// 用户对本地存档进度的认知，由上层根据 SaveState 等状态传入。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaveProgress {
    /// 明确没有本地进度。
    None,
    /// 存在本地进度（会触发内置存档保护）。
    Local,
    /// 无法确认：按最保守方式阻止自动卸载/清理。
    Unknown,
}

/// 云回读验证证据。只有 `verified == true` 且标识与摘要非空才被采信。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudReadbackProof {
    pub snapshot_id: String,
    pub manifest_digest: String,
    /// 仅当上层真正完成独立会话的云回读并比对成功后才可置为 true。
    pub verified: bool,
    #[serde(default)]
    pub verified_at: Option<String>,
}

impl CloudReadbackProof {
    /// 上层在完成验证之后才能调用；名称强调“已验证”。
    pub fn verified(snapshot_id: impl Into<String>, manifest_digest: impl Into<String>) -> Self {
        Self {
            snapshot_id: snapshot_id.into(),
            manifest_digest: manifest_digest.into(),
            verified: true,
            verified_at: None,
        }
    }

    fn is_valid(&self) -> bool {
        self.verified
            && !self.snapshot_id.trim().is_empty()
            && !self.manifest_digest.trim().is_empty()
    }
}

/// 外部备份验证证据。只有 `verified == true` 且目标与摘要非空才被采信。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalBackupProof {
    /// 外部备份位置（可以是展示用的脱敏位置，但必须可辨认）。
    pub backup_location: String,
    pub digest: String,
    /// 仅当上层真正完成备份并校验一致后才可置为 true。
    pub verified: bool,
    #[serde(default)]
    pub verified_at: Option<String>,
}

impl ExternalBackupProof {
    pub fn verified(backup_location: impl Into<String>, digest: impl Into<String>) -> Self {
        Self {
            backup_location: backup_location.into(),
            digest: digest.into(),
            verified: true,
            verified_at: None,
        }
    }

    fn is_valid(&self) -> bool {
        self.verified && !self.backup_location.trim().is_empty() && !self.digest.trim().is_empty()
    }
}

/// 显式的存档保护证据。**不默认信任**：字段缺失、`verified == false`、
/// 摘要为空都不算“已保护”。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SaveProtectionEvidence {
    #[serde(default)]
    pub cloud_readback: Option<CloudReadbackProof>,
    #[serde(default)]
    pub external_backup: Option<ExternalBackupProof>,
}

impl SaveProtectionEvidence {
    pub fn cloud(proof: CloudReadbackProof) -> Self {
        Self {
            cloud_readback: Some(proof),
            external_backup: None,
        }
    }

    pub fn external(proof: ExternalBackupProof) -> Self {
        Self {
            cloud_readback: None,
            external_backup: Some(proof),
        }
    }

    /// 存在至少一条显式且字段完整的已验证证据。
    pub fn is_verified(&self) -> bool {
        self.cloud_readback.as_ref().is_some_and(|p| p.is_valid())
            || self.external_backup.as_ref().is_some_and(|p| p.is_valid())
    }

    pub fn evidence_kind(&self) -> Option<SaveEvidenceKind> {
        if self.cloud_readback.as_ref().is_some_and(|p| p.is_valid()) {
            Some(SaveEvidenceKind::CloudReadback)
        } else if self.external_backup.as_ref().is_some_and(|p| p.is_valid()) {
            Some(SaveEvidenceKind::ExternalBackup)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaveEvidenceKind {
    CloudReadback,
    ExternalBackup,
}

/// 存档保护结论。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaveGuardState {
    /// 没有本地进度，已登记的存档根仍受保护。
    Clear,
    /// 有本地进度且存在显式已验证的保护证据，可标记为“存档已保护”。
    Protected,
    /// 有本地进度但没有已验证证据：必须先备份并验证（阻塞）。
    NeedsBackupAndVerification,
    /// 本地进度状态未知：先检查（阻塞）。
    NeedsCheck,
    /// 未登记存档位置：禁止自动深度清理（阻塞）。
    UnregisteredSaveLocations,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SaveGuardSummary {
    pub state: SaveGuardState,
    pub local_progress: SaveProgress,
    pub registered_save_roots: usize,
    pub protection_verified: bool,
    pub evidence_kind: Option<SaveEvidenceKind>,
    pub message: String,
}

/// Windows 登记的卸载入口。由调用方从自己已读取的记录提供；本模块不访问注册表。
///
/// `install_location` 仅作展示/引导，**绝不会**被当作清理根目录；模块也不会
/// 按卸载登记去枚举安装目录（登记 ≠ 完整文件清单）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredUninstaller {
    /// Windows “应用和功能”条目的稳定标识（不透明字符串）。
    pub entry_id: String,
    pub display_name: String,
    /// 已登记的卸载程序路径。执行阶段只会把它交给注入的 [`UninstallDriver`]。
    pub program_path: PathBuf,
    #[serde(default)]
    pub arguments: Vec<String>,
    /// 仅展示/引导用，不是清理根。
    #[serde(default)]
    pub install_location: Option<PathBuf>,
}

impl RegisteredUninstaller {
    fn is_well_formed(&self) -> bool {
        !self.entry_id.trim().is_empty()
            && !self.display_name.trim().is_empty()
            && self.program_path.is_absolute()
            && !self.program_path.as_os_str().is_empty()
    }
}

/// 只读卸载计划的输入。`dedicated_root` 必须来自用户的明确选择，绝不能由
/// `program_path.parent()` 自动推导；上层也不要把 `verify` 类证据默认为 true。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallRequest {
    pub game_id: String,
    pub game_name: String,
    /// 已登记的游戏程序路径。用于确认便携版专属根是否真的包含该程序，以及作为引导信息。
    pub program_path: PathBuf,
    pub install_kind: InstallKind,
    /// 仅 PORTABLE 使用：用户明确指定的专属安装根；None 时只返回引导计划。
    #[serde(default)]
    pub dedicated_root: Option<PathBuf>,
    /// 仅 REGISTERED 使用：Windows 登记卸载入口。
    #[serde(default)]
    pub registered_uninstaller: Option<RegisteredUninstaller>,
    /// 受保护路径列表（存档、其它游戏、保护副本、配图、登记等）。
    #[serde(default)]
    pub protected_paths: Vec<ProtectedPath>,
    /// GameHub 自身数据目录：始终自动加入受保护集合。
    pub gamehub_data_dir: PathBuf,
    /// 本游戏已登记的存档根。空列表会阻塞自动深度清理。
    #[serde(default)]
    pub save_roots: Vec<PathBuf>,
    /// 是否存在本地存档进度。
    pub local_progress: SaveProgress,
    /// 显式已完成的存档保护证据；默认 None。
    #[serde(default)]
    pub save_protection: Option<SaveProtectionEvidence>,
    /// 计划有效期覆盖；None 使用 [`DEFAULT_PLAN_TTL_SECS`]。
    #[serde(default)]
    pub plan_ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UninstallMode {
    /// 便携版：只清理计划中且执行前身份复核通过的候选文件/目录。
    PortableCleanup,
    /// 已登记卸载器：只调用注入的卸载器一次，不自行删除任何文件。
    RegisteredUninstaller,
    /// 仅手动引导：不删除文件，不调用卸载器。
    GuidanceOnly,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UninstallState {
    /// 需要用户/上层处理：计划被阻塞、仅引导、未确认等，未产生副作用。
    WaitingUser,
    /// 便携版候选文件已全部按计划删除（目录移除为尽力而为）。
    Completed,
    /// 已调用过登记卸载器（成功/超时/结果未知）；必须由上层核对，绝不能再调用一次。
    DeferredVerification,
    /// 身份复核失败、删除失败、卸载器报告失败、计划被篡改等。
    Failed,
    /// 计划已过期；需重新生成。
    Expired,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DriverOutcome {
    Success,
    Failed,
    Timeout,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DriverReport {
    pub outcome: DriverOutcome,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub message: String,
}

impl DriverReport {
    pub fn success(exit_code: i32, message: impl Into<String>) -> Self {
        Self {
            outcome: DriverOutcome::Success,
            exit_code: Some(exit_code),
            message: message.into(),
        }
    }

    pub fn failed(exit_code: Option<i32>, message: impl Into<String>) -> Self {
        Self {
            outcome: DriverOutcome::Failed,
            exit_code,
            message: message.into(),
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            outcome: DriverOutcome::Timeout,
            exit_code: None,
            message: message.into(),
        }
    }

    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            outcome: DriverOutcome::Unknown,
            exit_code: None,
            message: message.into(),
        }
    }
}

/// 交给注入式卸载器的请求。它只包含登记入口描述，不包含任何文件候选。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DriverRequest {
    pub plan_id: String,
    pub game_id: String,
    pub entry: RegisteredUninstaller,
}

/// 登记卸载器抽象。生产适配器由上层在**获得单独授权后**注入；本模块不提供、
/// 也不会调用任何真实卸载器。`invoke` 必须最多被调用一次；框架已用一次性确认
/// 保证同一确认只调用一次。
pub trait UninstallDriver {
    fn invoke(&mut self, request: &DriverRequest) -> DriverReport;
}

/// 文件系统抽象。执行阶段的所有读取和删除都经过它；实现不得递归删除。
pub trait FileOps {
    /// 不跟随符号链接/重解析点的元数据读取；`Ok(None)` 表示不存在。
    fn lstat(&mut self, path: &Path) -> io::Result<Option<FileStat>>;
    /// 只删除单个普通文件。
    fn remove_file(&mut self, path: &Path) -> io::Result<()>;
    /// 只删除空目录（非递归）。
    fn remove_dir(&mut self, path: &Path) -> io::Result<()>;
}

/// 不跟随链接的元数据快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub is_file: bool,
    pub is_dir: bool,
    pub is_link_like: bool,
    pub size: u64,
    pub modified: Option<FileTimestamp>,
    pub file_id: Option<FileId>,
}

/// 生产文件系统实现。只做单文件/空目录删除，从不递归，从不跟随链接。
#[derive(Debug, Default, Clone, Copy)]
pub struct StdFileOps;

impl FileOps for StdFileOps {
    fn lstat(&mut self, path: &Path) -> io::Result<Option<FileStat>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Some(stat_from_metadata(&metadata))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }
}

impl<T: FileOps + ?Sized> FileOps for &mut T {
    fn lstat(&mut self, path: &Path) -> io::Result<Option<FileStat>> {
        (**self).lstat(path)
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        (**self).remove_file(path)
    }

    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        (**self).remove_dir(path)
    }
}

/// 修改时间，Unix epoch 起的秒与纳秒；负秒表示 1970 之前。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileTimestamp {
    pub unix_seconds: i64,
    pub nanos: u32,
}

/// 可选的文件 ID（Unix：dev + ino）。
///
/// Windows 的 `MetadataExt::file_index` / `volume_serial_number` 目前仍是
/// std 不稳定接口；本模块不引入 unsafe FFI 或新依赖，因此该平台记录为 `None`。
/// 文件身份仍强制核对相对路径、大小、修改时间与“不是链接”。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileId {
    pub volume: Option<u64>,
    pub index: u64,
}

/// 候选文件的身份。执行前必须逐项重新核对。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileIdentity {
    /// 相对专属根的路径，统一用 `/` 分隔；不能是绝对路径、不能含 `..`。
    pub relative_path: String,
    pub size: u64,
    pub modified: FileTimestamp,
    #[serde(default)]
    pub file_id: Option<FileId>,
}

/// 候选目录的身份。目录大小/修改时间在删除子项后会变化，因此仅用文件 ID
/// （若可用）与“仍是无链接目录”作复核；目录移除只清空空目录，失败则保留。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryIdentity {
    /// 相对专属根的路径；空字符串表示专属根目录本身。
    pub relative_path: String,
    #[serde(default)]
    pub modified: Option<FileTimestamp>,
    #[serde(default)]
    pub file_id: Option<FileId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UninstallCandidate {
    File(FileIdentity),
    Directory(DirectoryIdentity),
}

impl UninstallCandidate {
    pub fn relative_path(&self) -> &str {
        match self {
            Self::File(identity) => &identity.relative_path,
            Self::Directory(identity) => &identity.relative_path,
        }
    }

    pub fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }

    pub fn is_directory(&self) -> bool {
        matches!(self, Self::Directory(_))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkipReason {
    /// 与受保护路径重叠（在根内、受保护）。
    ProtectedPath,
    /// 符号链接、目录联接或其他重解析点：不穿透、不删除。
    Link,
    /// 无法用计划里的相对路径表示的文件名。
    NonUnicodeName,
    /// 既不是普通文件也不是目录，也不是已识别链接。
    OtherFilesystemEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SkippedItem {
    pub relative_path: String,
    pub path: PathBuf,
    pub reason: SkipReason,
    pub protected_kind: Option<ProtectedKind>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanWarning {
    pub code: String,
    pub message: String,
}

impl PlanWarning {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanBlocker {
    pub code: String,
    pub message: String,
    /// 与 `ApiError.next` 同风格的下一步提示，例如 `BACKUP_AND_VERIFY_SAVES`。
    pub next: String,
}

impl PlanBlocker {
    fn new(code: &str, message: impl Into<String>, next: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            next: next.to_owned(),
        }
    }
}

/// 归属未知/缺少明确的归属信息时的纯手动引导。字段只用于展示与打开位置，
/// 不授权任何删除或卸载器调用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallGuidance {
    pub message: String,
    /// 可供用户手动打开的安装目录（例如 exe 父目录）。**不是**自动清理根。
    pub open_install_directory: Option<PathBuf>,
    /// 是否可引导用户去 Windows “应用和功能/已安装的应用”手动卸载。
    pub open_windows_uninstall_entry: bool,
    /// 若调用方提供了登记入口，可原样展示给用户手动选择。
    pub registered_uninstaller: Option<RegisteredUninstaller>,
    pub note: String,
}

/// 只读卸载计划。调用方确认前应先完整展示候选、跳过项、阻塞与警告。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallPlan {
    pub plan_id: String,
    pub game_id: String,
    pub game_name: String,
    pub mode: UninstallMode,
    pub install_kind: InstallKind,
    /// 生成时间（UTC RFC3339）。
    pub created_at: String,
    /// 过期时间（UTC RFC3339）。
    pub expires_at: String,
    /// 已登记程序路径（若存在则为规范路径）。
    pub program_path: PathBuf,
    /// 便携版专属根的规范路径；仅 PortableCleanup 时存在。
    pub dedicated_root: Option<PathBuf>,
    pub candidates: Vec<UninstallCandidate>,
    /// 候选文件的逻辑字节之和（不是已释放的磁盘空间）。
    pub estimated_logical_bytes: u64,
    pub skipped: Vec<SkippedItem>,
    pub warnings: Vec<PlanWarning>,
    pub blockers: Vec<PlanBlocker>,
    /// 生成计划时采用的受保护路径快照（已合并存档根与 GameHub 数据目录）。
    pub protected_paths: Vec<ProtectedPath>,
    pub save_guard: SaveGuardSummary,
    /// 仅登记卸载器模式存在。
    pub uninstaller: Option<RegisteredUninstaller>,
    /// 仅 GuidanceOnly 存在。
    pub guidance: Option<UninstallGuidance>,
}

impl UninstallPlan {
    /// 是否没有阻塞且不是纯引导计划。
    pub fn is_executable(&self) -> bool {
        self.mode != UninstallMode::GuidanceOnly && self.blockers.is_empty()
    }

    pub fn expires_at_time(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.expires_at)
            .ok()
            .map(|value| value.with_timezone(&Utc))
    }

    /// 过期（含等于过期时刻）或时间不可解析时视为过期。
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at_time()
            .map_or(true, |expires| now >= expires)
    }

    /// 候选相对路径的绝对路径（仍须先通过相对路径安全检查）。
    pub fn candidate_path(&self, relative_path: &str) -> Option<PathBuf> {
        let root = self.dedicated_root.as_ref()?;
        resolve_candidate_path(root, relative_path)
    }

    /// 在用户**明确确认这份计划**之后由上层调用，生成一次性确认凭据。
    /// 不要在未展示计划或未得到用户确认时调用。
    pub fn confirmation_after_user_confirmation(&self) -> UninstallConfirmation {
        UninstallConfirmation {
            plan_id: self.plan_id.clone(),
            confirmed: true,
            consumed: false,
        }
    }
}

/// 一次性确认凭据。`consumed` 由 [`execute_uninstall`] 在真正产生副作用之前置为
/// true；同一凭据再次执行会被拒绝，因此卸载器超时/结果未知后不会被重复调用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallConfirmation {
    pub plan_id: String,
    /// 仅用户确认后才应为 true。
    pub confirmed: bool,
    /// 已使用；由执行函数维护，调用方不得自行改回 false。
    #[serde(default)]
    pub consumed: bool,
}

/// 执行回执。上层应持久化它并把状态映射到任务状态（例如
/// `DeferredVerification` → 任务 `CHECKING`/`WAITING_USER`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallReceipt {
    pub plan_id: String,
    pub game_id: String,
    pub mode: UninstallMode,
    pub state: UninstallState,
    /// 本次执行是否调用过卸载器。
    pub driver_invoked: bool,
    pub driver_outcome: Option<DriverOutcome>,
    pub driver_exit_code: Option<i32>,
    pub driver_message: Option<String>,
    /// 实际删除的候选文件（相对根的 `/` 路径）。
    pub deleted_files: Vec<String>,
    /// 实际移除的候选目录（根目录显示为 `.`）。
    pub removed_directories: Vec<String>,
    /// 未能移除（非空、出现新文件、被改为链接等）的目录；不视为文件清理失败。
    pub retained_directories: Vec<String>,
    /// 实际删除的候选文件逻辑字节之和；不等于已释放磁盘空间。
    pub deleted_bytes: u64,
    pub error: Option<ApiError>,
    pub warnings: Vec<PlanWarning>,
    pub message: String,
    /// 登记卸载流程已调用过注入的卸载器（或计划要求核对）；上层必须核对实际结果。
    pub needs_verification: bool,
}

impl UninstallReceipt {
    fn new(plan: &UninstallPlan) -> Self {
        Self {
            plan_id: plan.plan_id.clone(),
            game_id: plan.game_id.clone(),
            mode: plan.mode,
            state: UninstallState::WaitingUser,
            driver_invoked: false,
            driver_outcome: None,
            driver_exit_code: None,
            driver_message: None,
            deleted_files: Vec::new(),
            removed_directories: Vec::new(),
            retained_directories: Vec::new(),
            deleted_bytes: 0,
            error: None,
            warnings: plan.warnings.clone(),
            message: String::new(),
            needs_verification: false,
        }
    }
}

// ============================================================================
// 计划阶段
// ============================================================================

/// 使用当前时间生成只读计划。
pub fn plan_uninstall_now(request: &UninstallRequest) -> AppResult<UninstallPlan> {
    plan_uninstall(request, Utc::now())
}

/// 生成只读卸载计划。**只读取**文件元数据和目录列表，不创建、不写入、不删除；
/// 不访问注册表，不调用卸载器。
pub fn plan_uninstall(request: &UninstallRequest, now: DateTime<Utc>) -> AppResult<UninstallPlan> {
    validate_request(request)?;
    let ttl = request.plan_ttl_secs.unwrap_or(DEFAULT_PLAN_TTL_SECS);
    if ttl == 0 {
        return Err(invalid_request("计划有效期必须大于 0"));
    }
    let created_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let expires_at = (now + Duration::seconds(ttl.min(i64::MAX as u64) as i64))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let plan_id = format!("uninstall-{}", Uuid::new_v4());

    let protection = build_protection(request)?;
    let (save_guard, save_blockers) = evaluate_save_guard(request);

    let mut warnings = Vec::new();
    if request.save_protection.is_some() && !save_guard.protection_verified {
        push_warning(
            &mut warnings,
            WARN_PROTECTED_EVIDENCE_UNVERIFIED,
            "提供的存档保护证据未通过显式校验（verified 为 false、摘要为空或字段不完整），不会视为“存档已保护”。",
        );
    }

    let program = resolve_program(&request.program_path)?;
    // 缺失时仍保留（词法）绝对路径用于引导；不把它的父目录当作清理根。
    let program_for_plan = program
        .clone()
        .unwrap_or_else(|| normalize_compare_path(&request.program_path));
    if program.is_none() {
        push_warning(
            &mut warnings,
            WARN_PROGRAM_MISSING,
            "登记的游戏程序当前不存在；仍按显式归属生成只读计划。",
        );
    }
    let program_parent = program_for_plan
        .parent()
        .map(Path::to_path_buf)
        .or_else(|| request.program_path.parent().map(Path::to_path_buf));

    let mut plan = UninstallPlan {
        plan_id,
        game_id: request.game_id.clone(),
        game_name: request.game_name.clone(),
        mode: UninstallMode::GuidanceOnly,
        install_kind: request.install_kind,
        created_at,
        expires_at,
        program_path: program_for_plan,
        dedicated_root: None,
        candidates: Vec::new(),
        estimated_logical_bytes: 0,
        skipped: Vec::new(),
        warnings,
        blockers: save_blockers,
        protected_paths: protection
            .iter()
            .map(|entry| ProtectedPath {
                path: entry.raw.clone(),
                kind: entry.kind,
                label: entry.label.clone(),
            })
            .collect(),
        save_guard,
        uninstaller: None,
        guidance: None,
    };

    match request.install_kind {
        InstallKind::Unknown => {
            push_blocker(
                &mut plan.blockers,
                BLOCKER_OWNERSHIP_UNKNOWN,
                "无法确认该游戏属于专属目录安装还是 Windows 登记卸载，未生成任何自动清理候选；请打开安装目录或 Windows 卸载入口手动确认归属。",
                "OPEN_INSTALL_DIRECTORY_OR_WINDOWS_UNINSTALL",
            );
            plan.guidance = Some(guidance_for(
                request,
                program_parent.clone(),
                "归属未知：仅提供手动引导，不会自动删除文件或调用卸载器。",
            ));
            Ok(plan)
        }
        InstallKind::Portable => {
            let Some(root_raw) = request.dedicated_root.as_ref() else {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_DEDICATED_ROOT_REQUIRED,
                    "没有用户明确指定的专属安装根目录：不能直接把 exe 父目录当作专属根，未生成自动清理候选；请先让用户指定专属根，或按引导手动处理。",
                    "CHOOSE_DEDICATED_ROOT",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "未指定专属安装根：仅提供手动引导。exe 所在目录只用于打开查看，不是自动清理根。",
                ));
                return Ok(plan);
            };

            let root = canonical_portable_root(root_raw)?;

            if is_forbidden_save_root(&root) {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_ROOT_FORBIDDEN,
                    "指定的专属根落在禁止清理的范围内（整盘、系统目录、用户主目录、公共目录、AppData 根或共享位置）；不会扫描或清理，请改用手动引导。",
                    "CHOOSE_ANOTHER_ROOT",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "专属根位于禁止范围：仅提供手动引导。",
                ));
                return Ok(plan);
            }

            if let Some(conflict) = protection.iter().find(|entry| {
                paths_overlap(&entry.norm, &root) && is_same_or_descendant(&entry.norm, &root)
            }) {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_ROOT_OVERLAPS_PROTECTED,
                    format!(
                        "专属根与受保护路径重叠（{}：{}），不能把它当作可清理的专属根；请改用其它根或按引导手动处理。",
                        conflict.kind.label(),
                        conflict.raw.display()
                    ),
                    "CHOOSE_ANOTHER_ROOT",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "专属根位于受保护路径之内或与之相同：仅提供手动引导。",
                ));
                return Ok(plan);
            }

            if let Some(resolved_program) = program.as_ref() {
                if !is_same_or_descendant(&root, resolved_program) {
                    push_blocker(
                        &mut plan.blockers,
                        BLOCKER_PROGRAM_OUTSIDE_DEDICATED_ROOT,
                        "已登记的游戏程序不在用户指定的专属根内，无法确认这个根的归属；未生成自动清理候选，请重新确认专属根或按引导手动处理。",
                        "CHOOSE_DEDICATED_ROOT",
                    );
                    plan.guidance = Some(guidance_for(
                        request,
                        program_parent.clone(),
                        "游戏程序不在专属根内：仅提供手动引导。",
                    ));
                    return Ok(plan);
                }
            }

            let scan = scan_portable_root(&root, &protection);
            let had_protected_skipped = scan
                .skipped
                .iter()
                .any(|item| item.reason == SkipReason::ProtectedPath);
            let had_link_skipped = scan
                .skipped
                .iter()
                .any(|item| item.reason == SkipReason::Link);

            plan.mode = UninstallMode::PortableCleanup;
            plan.dedicated_root = Some(root);
            plan.candidates = scan.candidates;
            plan.skipped = scan.skipped;
            plan.estimated_logical_bytes = scan.bytes;
            if let Some(incomplete) = scan.incomplete {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_SCAN_INCOMPLETE,
                    format!("专属根扫描不完整，无法保证覆盖全部候选：{incomplete}。请更换根目录或改用手动处理。"),
                    "CHOOSE_ANOTHER_ROOT",
                );
            }
            if had_protected_skipped {
                push_warning(
                    &mut plan.warnings,
                    WARN_PROTECTED_PATHS_SKIPPED,
                    "专属根内有受保护路径，已从候选中排除并保持原样（见 skipped）。",
                );
            }
            if had_link_skipped {
                push_warning(
                    &mut plan.warnings,
                    WARN_LINKS_SKIPPED,
                    "专属根内发现符号链接/重解析点，未穿透也未列入候选（见 skipped）。",
                );
            }
            Ok(plan)
        }
        InstallKind::Registered => {
            let Some(entry) = request.registered_uninstaller.as_ref() else {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_REGISTERED_UNINSTALLER_REQUIRED,
                    "没有可用的 Windows 登记卸载入口，未生成自动卸载计划；请按引导手动处理。",
                    "OPEN_WINDOWS_UNINSTALL",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "没有登记卸载入口：仅提供手动引导。",
                ));
                return Ok(plan);
            };

            if !entry.is_well_formed() {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_REGISTERED_UNINSTALLER_INVALID,
                    "Windows 登记卸载入口信息不完整（缺少条目标识、显示名或绝对程序路径），未生成自动卸载计划；请按引导手动处理。",
                    "OPEN_WINDOWS_UNINSTALL",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "登记卸载入口无效：仅提供手动引导。",
                ));
                return Ok(plan);
            }

            if !entry.program_path.exists() {
                push_blocker(
                    &mut plan.blockers,
                    BLOCKER_REGISTERED_UNINSTALLER_UNAVAILABLE,
                    "Windows 登记卸载入口的程序当前不存在，未生成自动卸载计划；请按引导手动处理。",
                    "OPEN_WINDOWS_UNINSTALL",
                );
                plan.guidance = Some(guidance_for(
                    request,
                    program_parent.clone(),
                    "登记卸载入口不可用：仅提供手动引导。",
                ));
                return Ok(plan);
            }

            plan.mode = UninstallMode::RegisteredUninstaller;
            plan.uninstaller = Some(entry.clone());
            push_warning(
                &mut plan.warnings,
                WARN_REGISTERED_UNINSTALLER_ONLY,
                "已登记卸载入口流程只调用一次注入的卸载器，不自行枚举或删除安装目录文件；注册表、公共缓存、运行库不在清理范围。",
            );
            Ok(plan)
        }
    }
}

fn invalid_request(message: &str) -> ApiError {
    ApiError::new("INVALID_UNINSTALL_REQUEST", message, "CHECK_INPUT")
}

fn validate_request(request: &UninstallRequest) -> AppResult<()> {
    if request.game_id.trim().is_empty() {
        return Err(invalid_request("gameId 不能为空"));
    }
    if !request.program_path.is_absolute() {
        return Err(invalid_request("游戏程序路径必须是本机绝对路径"));
    }
    if !request.gamehub_data_dir.is_absolute() {
        return Err(invalid_request("GameHub 数据目录必须是本机绝对路径"));
    }
    if let Some(root) = &request.dedicated_root {
        if !root.is_absolute() {
            return Err(invalid_request("专属安装根必须是本机绝对路径"));
        }
    }
    for protected in &request.protected_paths {
        if !protected.path.is_absolute() {
            return Err(invalid_request("受保护路径必须是本机绝对路径"));
        }
    }
    for root in &request.save_roots {
        if !root.is_absolute() {
            return Err(invalid_request("存档根必须是本机绝对路径"));
        }
    }
    if let Some(entry) = &request.registered_uninstaller {
        if !entry.program_path.is_absolute() {
            return Err(invalid_request("登记卸载程序的路径必须是本机绝对路径"));
        }
    }
    Ok(())
}

fn guidance_for(
    request: &UninstallRequest,
    program_parent: Option<PathBuf>,
    message: &str,
) -> UninstallGuidance {
    UninstallGuidance {
        message: message.to_owned(),
        open_install_directory: program_parent,
        open_windows_uninstall_entry: true,
        registered_uninstaller: request.registered_uninstaller.clone(),
        note: "仅提供手动引导：此计划不会自动删除文件，也不会调用卸载器。".to_owned(),
    }
}

fn push_blocker(list: &mut Vec<PlanBlocker>, code: &str, message: impl Into<String>, next: &str) {
    if !list.iter().any(|item| item.code == code) {
        list.push(PlanBlocker::new(code, message, next));
    }
}

fn push_warning(list: &mut Vec<PlanWarning>, code: &str, message: impl Into<String>) {
    let message = message.into();
    if !list
        .iter()
        .any(|item| item.code == code && item.message == message)
    {
        list.push(PlanWarning::new(code, message));
    }
}

fn evaluate_save_guard(request: &UninstallRequest) -> (SaveGuardSummary, Vec<PlanBlocker>) {
    let evidence_verified = request
        .save_protection
        .as_ref()
        .is_some_and(SaveProtectionEvidence::is_verified);
    let evidence_kind = if evidence_verified {
        request
            .save_protection
            .as_ref()
            .and_then(SaveProtectionEvidence::evidence_kind)
    } else {
        None
    };

    let mut blockers = Vec::new();
    if request.save_roots.is_empty() {
        blockers.push(PlanBlocker::new(
            BLOCKER_SAVE_LOCATIONS_UNREGISTERED,
            "未登记该游戏的存档位置，禁止自动深度清理；请先登记存档根，或改用 Windows 卸载入口/手动处理。",
            "REGISTER_SAVE_ROOTS",
        ));
    }
    if request.local_progress == SaveProgress::Local && !evidence_verified {
        blockers.push(PlanBlocker::new(
            BLOCKER_SAVE_BACKUP_REQUIRED,
            "检测到本地存档进度，但还没有已验证的云回读或外部备份证据：需先备份并验证，之后才能卸载。卸载本身不会删除存档。",
            "BACKUP_AND_VERIFY_SAVES",
        ));
    }
    if request.local_progress == SaveProgress::Unknown {
        blockers.push(PlanBlocker::new(
            BLOCKER_SAVE_STATE_UNKNOWN,
            "无法确认是否存在本地存档进度；请先检查存档状态，再决定是否卸载或清理。",
            "CHECK_SAVE_STATE",
        ));
    }

    let state = if request.local_progress == SaveProgress::Local && !evidence_verified {
        SaveGuardState::NeedsBackupAndVerification
    } else if request.local_progress == SaveProgress::Unknown {
        SaveGuardState::NeedsCheck
    } else if request.save_roots.is_empty() {
        SaveGuardState::UnregisteredSaveLocations
    } else if request.local_progress == SaveProgress::Local {
        SaveGuardState::Protected
    } else {
        SaveGuardState::Clear
    };

    let message = match state {
        SaveGuardState::Clear => "未检测到本地存档进度；已登记的存档根仍受保护，不会被清理。",
        SaveGuardState::Protected => {
            "存档已保护：已提供显式验证的云回读或外部备份证据；卸载不会删除本地存档。"
        }
        SaveGuardState::NeedsBackupAndVerification => {
            "需先备份并验证本地存档：当前没有已验证的云回读或外部备份证据，禁止卸载/清理。"
        }
        SaveGuardState::NeedsCheck => "无法确认本地存档状态，请先检查；当前禁止自动卸载/清理。",
        SaveGuardState::UnregisteredSaveLocations => {
            "未登记存档位置，禁止自动深度清理；请先登记存档根或手动处理。"
        }
    };

    let summary = SaveGuardSummary {
        state,
        local_progress: request.local_progress,
        registered_save_roots: request.save_roots.len(),
        protection_verified: evidence_verified,
        evidence_kind,
        message: message.to_owned(),
    };
    (summary, blockers)
}

fn canonical_portable_root(root: &Path) -> AppResult<PathBuf> {
    let canonical = canonical_existing_no_link(root)?;
    let metadata = fs::metadata(&canonical).map_err(|_| {
        ApiError::new(
            "PATH_NOT_FOUND",
            "指定的专属安装根目录不存在或当前无法读取",
            "CHOOSE_ANOTHER",
        )
    })?;
    if !metadata.is_dir() {
        return Err(ApiError::new(
            "PATH_NOT_FOUND",
            "专属安装根必须是目录",
            "CHOOSE_ANOTHER",
        ));
    }
    Ok(canonical)
}

fn resolve_program(program: &Path) -> AppResult<Option<PathBuf>> {
    match fs::symlink_metadata(program) {
        Ok(metadata) => {
            if is_link_like(&metadata) {
                return Err(ApiError::new(
                    "PATH_LINK_NOT_ALLOWED",
                    "游戏程序路径经过符号链接、目录联接或其他重解析点，不能生成自动清理计划",
                    "CHOOSE_ANOTHER",
                ));
            }
            let canonical = canonical_existing_no_link(program)?;
            Ok(Some(canonical))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ApiError::new(
            "PATH_NOT_FOUND",
            "无法读取登记的游戏程序路径",
            "CHOOSE_ANOTHER",
        )),
    }
}

// ============================================================================
// 受保护路径与扫描
// ============================================================================

struct Protection {
    raw: PathBuf,
    norm: PathBuf,
    kind: ProtectedKind,
    label: Option<String>,
}

fn build_protection(request: &UninstallRequest) -> AppResult<Vec<Protection>> {
    let mut entries: Vec<(PathBuf, ProtectedKind, Option<String>)> = Vec::new();
    for protected in &request.protected_paths {
        entries.push((
            protected.path.clone(),
            protected.kind,
            protected.label.clone(),
        ));
    }
    for root in &request.save_roots {
        entries.push((root.clone(), ProtectedKind::SaveRoot, None));
    }
    entries.push((
        request.gamehub_data_dir.clone(),
        ProtectedKind::GameHubData,
        Some("GameHub 自身数据目录".to_owned()),
    ));

    let mut seen = HashSet::new();
    let mut protection = Vec::new();
    for (raw, kind, label) in entries {
        if !raw.is_absolute() {
            return Err(invalid_request("受保护路径必须是本机绝对路径"));
        }
        let norm = normalize_compare_path(&raw);
        if !seen.insert(comparison_key(&norm)) {
            continue;
        }
        protection.push(Protection {
            raw,
            norm,
            kind,
            label,
        });
    }
    Ok(protection)
}

fn normalize_compare_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn comparison_key(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect::<Vec<_>>()
        .join("/")
}

fn component_eq(left: &Component<'_>, right: &Component<'_>) -> bool {
    left.as_os_str().to_string_lossy().to_lowercase()
        == right.as_os_str().to_string_lossy().to_lowercase()
}

/// `root` 为 `path` 的组件前缀时，返回 `/` 分隔的相对路径（可能是空串）；
/// 路径不含非 Unicode 组件或越界时为 None。
fn relative_path_from(root: &Path, path: &Path) -> Option<String> {
    let root_components: Vec<Component<'_>> = root.components().collect();
    let path_components: Vec<Component<'_>> = path.components().collect();
    if root_components.len() > path_components.len() {
        return None;
    }
    if !root_components
        .iter()
        .zip(path_components.iter())
        .all(|(left, right)| component_eq(left, right))
    {
        return None;
    }
    let mut parts = Vec::new();
    for component in &path_components[root_components.len()..] {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// 把计划里的相对路径安全地拼到 `root` 下：只接受普通组件，统一以 `/` 分隔，
/// 拒绝绝对路径、`..`、`.`、盘符、NUL 与反斜杠（避免跨平台分隔符歧义）。
fn resolve_candidate_path(root: &Path, relative_path: &str) -> Option<PathBuf> {
    if relative_path.contains('\0') || relative_path.contains('\\') {
        return None;
    }
    if relative_path.is_empty() {
        return Some(root.to_path_buf());
    }
    if relative_path.starts_with('/') {
        return None;
    }
    let mut path = root.to_path_buf();
    let mut count = 0usize;
    for component in Path::new(relative_path).components() {
        match component {
            Component::Normal(part) => {
                path.push(part);
                count += 1;
            }
            _ => return None,
        }
    }
    if count == 0 || !is_same_or_descendant(root, &path) {
        return None;
    }
    Some(path)
}

struct ScanOutcome {
    candidates: Vec<UninstallCandidate>,
    skipped: Vec<SkippedItem>,
    bytes: u64,
    incomplete: Option<String>,
}

fn scan_portable_root(root: &Path, protection: &[Protection]) -> ScanOutcome {
    let mut outcome = ScanOutcome {
        candidates: Vec::new(),
        skipped: Vec::new(),
        bytes: 0,
        incomplete: None,
    };

    let root_metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => {
            outcome.incomplete = Some(format!("无法读取专属根目录 {}：{error}", root.display()));
            return outcome;
        }
    };
    outcome
        .candidates
        .push(UninstallCandidate::Directory(DirectoryIdentity {
            relative_path: String::new(),
            modified: root_metadata
                .modified()
                .ok()
                .map(timestamp_from_system_time),
            file_id: file_id_from_metadata(&root_metadata),
        }));

    // 预先记录严格位于根内的受保护路径；它们不会被列入候选。
    let mut protected_inside: Vec<&Protection> = protection
        .iter()
        .filter(|entry| {
            paths_overlap(root, &entry.norm) && !is_same_or_descendant(&entry.norm, root)
        })
        .collect();
    protected_inside.sort_by(|left, right| {
        relative_path_from(root, &left.norm).cmp(&relative_path_from(root, &right.norm))
    });
    for entry in protected_inside {
        let Some(relative_path) = relative_path_from(root, &entry.norm) else {
            continue;
        };
        outcome.skipped.push(SkippedItem {
            relative_path,
            path: entry.norm.clone(),
            reason: SkipReason::ProtectedPath,
            protected_kind: Some(entry.kind),
            detail: format!(
                "受保护路径（{}）位于专属根内；不会列成候选，也不会删除。",
                entry.kind.label()
            ),
        });
    }

    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let iter = match fs::read_dir(&dir) {
            Ok(iter) => iter,
            Err(error) => {
                outcome.incomplete = Some(format!("无法读取目录 {}：{error}", dir.display()));
                continue;
            }
        };
        let mut entries = Vec::new();
        for entry in iter {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(error) => {
                    outcome.incomplete = Some(format!("无法读取目录项 {}：{error}", dir.display()));
                }
            }
        }
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let path = entry.path();

            // 只跳过“位于受保护路径内/与之相同”的条目；受保护路径的祖先目录仍会
            // 作为候选目录列出（之后移除空目录时会因非空而保留）。
            if protection
                .iter()
                .any(|protected| is_same_or_descendant(&protected.norm, &path))
            {
                continue;
            }

            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    outcome.incomplete =
                        Some(format!("无法读取 {} 的身份：{error}", path.display()));
                    continue;
                }
            };

            let Some(relative_path) = relative_path_from(root, &path) else {
                outcome.skipped.push(SkippedItem {
                    relative_path: entry.file_name().to_string_lossy().into_owned(),
                    path: path.clone(),
                    reason: SkipReason::NonUnicodeName,
                    protected_kind: None,
                    detail: "文件名不是有效 Unicode，无法用计划中的相对路径安全核对，未列入候选。"
                        .to_owned(),
                });
                outcome.incomplete = Some(format!(
                    "目录中存在无法用 Unicode 表示的文件名：{}",
                    path.display()
                ));
                continue;
            };

            if is_link_like(&metadata) {
                outcome.skipped.push(SkippedItem {
                    relative_path,
                    path: path.clone(),
                    reason: SkipReason::Link,
                    protected_kind: None,
                    detail: "符号链接、目录联接或其他重解析点不会被穿透，也不会被删除。".to_owned(),
                });
                continue;
            }

            if metadata.is_dir() {
                outcome
                    .candidates
                    .push(UninstallCandidate::Directory(DirectoryIdentity {
                        relative_path,
                        modified: metadata.modified().ok().map(timestamp_from_system_time),
                        file_id: file_id_from_metadata(&metadata),
                    }));
                pending.push(path);
            } else if metadata.is_file() {
                let Some(modified) = metadata.modified().ok().map(timestamp_from_system_time)
                else {
                    outcome.incomplete = Some(format!("无法读取文件修改时间：{}", path.display()));
                    continue;
                };
                let size = metadata.len();
                outcome.bytes = outcome.bytes.saturating_add(size);
                outcome
                    .candidates
                    .push(UninstallCandidate::File(FileIdentity {
                        relative_path,
                        size,
                        modified,
                        file_id: file_id_from_metadata(&metadata),
                    }));
            } else {
                outcome.skipped.push(SkippedItem {
                    relative_path,
                    path: path.clone(),
                    reason: SkipReason::OtherFilesystemEntry,
                    protected_kind: None,
                    detail: "不是普通文件或目录，未列入候选。".to_owned(),
                });
            }
        }
    }

    outcome.candidates.sort_by(|left, right| {
        left.relative_path()
            .cmp(right.relative_path())
            .then_with(|| left.is_file().cmp(&right.is_file()))
    });
    outcome.skipped.sort_by(|left, right| {
        left.relative_path
            .cmp(&right.relative_path)
            .then_with(|| left.path.cmp(&right.path))
    });
    outcome
}

// ============================================================================
// 元数据与身份
// ============================================================================

fn timestamp_from_system_time(time: SystemTime) -> FileTimestamp {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => FileTimestamp {
            unix_seconds: duration.as_secs().min(i64::MAX as u64) as i64,
            nanos: duration.subsec_nanos(),
        },
        Err(error) => {
            let duration = error.duration();
            if duration.subsec_nanos() == 0 {
                FileTimestamp {
                    unix_seconds: -(duration.as_secs().min(i64::MAX as u64) as i64),
                    nanos: 0,
                }
            } else {
                FileTimestamp {
                    unix_seconds: -(duration.as_secs().min(i64::MAX as u64) as i64) - 1,
                    nanos: 1_000_000_000 - duration.subsec_nanos(),
                }
            }
        }
    }
}

#[cfg(windows)]
fn is_link_like(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT：符号链接、目录联接、挂载点等。
    metadata.file_type().is_symlink() || (metadata.file_attributes() & 0x400) != 0
}

#[cfg(not(windows))]
fn is_link_like(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn file_id_from_metadata(_metadata: &Metadata) -> Option<FileId> {
    // Windows 上 `MetadataExt::file_index` / `volume_serial_number` 仍是 unstable
    // (`windows_by_handle`)；本模块不引入 unsafe FFI 或新依赖。身份复核仍强制
    // 比较相对路径对应的对象、大小、修改时间与“不是链接”。
    None
}

#[cfg(unix)]
fn file_id_from_metadata(metadata: &Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some(FileId {
        volume: Some(metadata.dev()),
        index: metadata.ino(),
    })
}

#[cfg(all(not(windows), not(unix)))]
fn file_id_from_metadata(_metadata: &Metadata) -> Option<FileId> {
    None
}

fn stat_from_metadata(metadata: &Metadata) -> FileStat {
    FileStat {
        is_file: metadata.is_file(),
        is_dir: metadata.is_dir(),
        is_link_like: is_link_like(metadata),
        size: metadata.len(),
        modified: metadata.modified().ok().map(timestamp_from_system_time),
        file_id: file_id_from_metadata(metadata),
    }
}

fn file_identity_matches(expected: &FileIdentity, stat: &FileStat) -> bool {
    if stat.is_link_like || !stat.is_file {
        return false;
    }
    if stat.size != expected.size {
        return false;
    }
    if stat.modified != Some(expected.modified) {
        return false;
    }
    match (&expected.file_id, &stat.file_id) {
        (Some(want), Some(got)) => want == got,
        (Some(_), None) => false,
        // 计划未记录文件 ID（平台不支持）时，大小 + 修改时间仍是必须匹配的身份。
        (None, _) => true,
    }
}

fn directory_identity_matches(expected: &DirectoryIdentity, stat: &FileStat) -> bool {
    if stat.is_link_like || !stat.is_dir {
        return false;
    }
    match (&expected.file_id, &stat.file_id) {
        (Some(want), Some(got)) => want == got,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn display_relative(relative_path: &str) -> String {
    if relative_path.is_empty() {
        ".".to_owned()
    } else {
        relative_path.to_owned()
    }
}

// ============================================================================
// 执行阶段
// ============================================================================

/// 执行一份已被用户确认的只读计划。
///
/// 参数说明：
/// - `confirmation`：必须由用户确认计划后生成；本函数在产生副作用前置 `consumed`。
/// - `now`：用于过期判断（测试可注入固定时间）。
/// - `current_protected`：当前最新的受保护路径（其它游戏/存档/配图等）。它会与
///   计划内的快照合并；任何新增受保护路径与候选重叠时都会拒绝执行。
/// - `driver`：仅 REGISTERED 模式使用；PORTABLE 模式不会调用它。
/// - `files`：执行期全部文件读取/删除都经过它。
///
/// 便携版先对全部候选做预检（根目录、链接、相对路径、受保护冲突、身份），
/// 全部通过后才开始删除；任一文件删除失败立即停止，不再删除后续文件或目录。
/// 登记卸载器模式不自行删除任何文件，只调用注入的卸载器一次。
pub fn execute_uninstall(
    plan: &UninstallPlan,
    confirmation: &mut UninstallConfirmation,
    now: DateTime<Utc>,
    current_protected: &[ProtectedPath],
    driver: &mut dyn UninstallDriver,
    files: &mut dyn FileOps,
) -> UninstallReceipt {
    let receipt = UninstallReceipt::new(plan);

    if confirmation.consumed {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_CONFIRMATION_ALREADY_USED,
            "这份确认凭据已经使用过；不会再次调用卸载器或删除任何文件。",
            "DO_NOT_RETRY",
        );
    }
    if !confirmation.confirmed || confirmation.plan_id != plan.plan_id {
        return finish_with_error(
            receipt,
            UninstallState::WaitingUser,
            ERROR_CONFIRMATION_REQUIRED,
            "计划尚未由用户确认，或确认凭据与计划不匹配；未执行任何操作。",
            "CONFIRM_PLAN",
        );
    }
    if plan.is_expired(now) {
        return finish_with_error(
            receipt,
            UninstallState::Expired,
            ERROR_PLAN_EXPIRED,
            "计划已过期；请重新生成只读计划并再次确认，不会执行旧计划的任何操作。",
            "REPLAN",
        );
    }
    if plan.mode == UninstallMode::GuidanceOnly || !plan.blockers.is_empty() {
        let codes = plan
            .blockers
            .iter()
            .map(|blocker| blocker.code.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let message = if plan.mode == UninstallMode::GuidanceOnly {
            "计划仅为手动引导，不会自动删除文件或调用卸载器。".to_owned()
        } else {
            format!("计划存在阻塞项（{codes}），不会执行任何删除或卸载。")
        };
        return finish_with_error(
            receipt,
            UninstallState::WaitingUser,
            ERROR_PLAN_BLOCKED,
            message,
            "RESOLVE_BLOCKERS",
        );
    }

    match plan.mode {
        UninstallMode::PortableCleanup => {
            execute_portable(plan, confirmation, current_protected, files, receipt)
        }
        UninstallMode::RegisteredUninstaller => {
            execute_registered(plan, confirmation, current_protected, driver, receipt)
        }
        UninstallMode::GuidanceOnly => unreachable!("handled above"),
    }
}

fn finish_with_error(
    mut receipt: UninstallReceipt,
    state: UninstallState,
    code: &str,
    message: impl Into<String>,
    next: &str,
) -> UninstallReceipt {
    let message = message.into();
    receipt.state = state;
    receipt.message = message.clone();
    receipt.error = Some(ApiError::new(code, message, next));
    receipt
}

fn execute_registered(
    plan: &UninstallPlan,
    confirmation: &mut UninstallConfirmation,
    current_protected: &[ProtectedPath],
    driver: &mut dyn UninstallDriver,
    mut receipt: UninstallReceipt,
) -> UninstallReceipt {
    let Some(entry) = plan.uninstaller.clone() else {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_PLAN_INVALID,
            "登记卸载计划缺少卸载入口，拒绝执行。",
            "REPLAN",
        );
    };
    if let Err(error) = collect_runtime_protection(plan, current_protected) {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            &error.code,
            error.message,
            &error.next,
        );
    }

    // 副作用之前消费一次性确认：无论卸载器返回什么，同一确认都不能再次调用。
    confirmation.consumed = true;
    receipt.driver_invoked = true;

    let request = DriverRequest {
        plan_id: plan.plan_id.clone(),
        game_id: plan.game_id.clone(),
        entry,
    };
    let report = driver.invoke(&request);
    receipt.driver_outcome = Some(report.outcome);
    receipt.driver_exit_code = report.exit_code;
    receipt.driver_message = Some(report.message.clone());

    match report.outcome {
        DriverOutcome::Success => {
            receipt.state = UninstallState::DeferredVerification;
            receipt.needs_verification = true;
            receipt.message = "已调用登记的卸载入口且卸载器报告成功；需由上层核对程序是否真正移除，不会自动再次调用卸载器。".to_owned();
            push_warning(
                &mut receipt.warnings,
                WARN_UNINSTALLER_VERIFICATION_REQUIRED,
                "卸载器返回成功不等于已核对程序移除，请核对安装状态。",
            );
        }
        DriverOutcome::Failed => {
            let message = format!(
                "卸载器报告失败（退出码 {:?}）：{}。不会继续删除任何文件，也不会自动重试。",
                report.exit_code, report.message
            );
            receipt.state = UninstallState::Failed;
            receipt.message = message.clone();
            receipt.error = Some(ApiError::new(
                ERROR_UNINSTALLER_FAILED,
                message,
                "WAITING_USER",
            ));
        }
        DriverOutcome::Timeout => {
            let message = format!(
                "卸载器等待超时，结果未知：{}。绝不能再次调用卸载器；请先核对实际卸载结果。",
                report.message
            );
            receipt.state = UninstallState::DeferredVerification;
            receipt.needs_verification = true;
            receipt.message = message.clone();
            receipt.error = Some(ApiError::new(
                ERROR_UNINSTALLER_TIMEOUT,
                message,
                "VERIFY_BEFORE_ANY_RETRY",
            ));
            push_warning(
                &mut receipt.warnings,
                WARN_UNINSTALLER_VERIFICATION_REQUIRED,
                "卸载器超时/结果未知，必须核对实际状态，不得自动重试。",
            );
        }
        DriverOutcome::Unknown => {
            let message = format!(
                "卸载器没有给出可信结果：{}。绝不能再次调用卸载器；请先核对实际卸载结果。",
                report.message
            );
            receipt.state = UninstallState::DeferredVerification;
            receipt.needs_verification = true;
            receipt.message = message.clone();
            receipt.error = Some(ApiError::new(
                ERROR_UNINSTALLER_UNKNOWN,
                message,
                "VERIFY_BEFORE_ANY_RETRY",
            ));
            push_warning(
                &mut receipt.warnings,
                WARN_UNINSTALLER_VERIFICATION_REQUIRED,
                "卸载器结果未知，必须核对实际状态，不得自动重试。",
            );
        }
    }
    receipt
}

fn collect_runtime_protection(
    plan: &UninstallPlan,
    current_protected: &[ProtectedPath],
) -> Result<Vec<(PathBuf, ProtectedKind)>, ApiError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for protected in plan.protected_paths.iter().chain(current_protected.iter()) {
        if !protected.path.is_absolute() {
            return Err(ApiError::new(
                ERROR_PROTECTED_PATH_CHANGED,
                "受保护路径不是绝对路径，拒绝执行。",
                "REPLAN",
            ));
        }
        let norm = normalize_compare_path(&protected.path);
        if seen.insert(comparison_key(&norm)) {
            out.push((norm, protected.kind));
        }
    }
    Ok(out)
}

fn execute_portable(
    plan: &UninstallPlan,
    confirmation: &mut UninstallConfirmation,
    current_protected: &[ProtectedPath],
    files: &mut dyn FileOps,
    mut receipt: UninstallReceipt,
) -> UninstallReceipt {
    let Some(root) = plan.dedicated_root.clone() else {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_PLAN_INVALID,
            "便携清理计划缺少专属根目录，拒绝执行。",
            "REPLAN",
        );
    };
    if !root.is_absolute() {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_PLAN_TAMPERED,
            "计划中的专属根不是绝对路径，拒绝执行。",
            "REPLAN",
        );
    }

    // 1) 先把计划内容当不可信输入检查：相对路径安全、无重复、根目录候选仅能为目录。
    let mut planned_files: Vec<&FileIdentity> = Vec::new();
    let mut planned_dirs: Vec<&DirectoryIdentity> = Vec::new();
    let mut seen_paths = HashSet::new();
    for candidate in &plan.candidates {
        let (relative_path, is_directory) = match candidate {
            UninstallCandidate::File(identity) => (identity.relative_path.as_str(), false),
            UninstallCandidate::Directory(identity) => (identity.relative_path.as_str(), true),
        };
        if relative_path.contains('\\')
            || relative_path.contains('\0')
            || (!is_directory && relative_path.is_empty())
            || relative_path.starts_with('/')
        {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                format!("计划包含不安全的相对路径：{relative_path:?}，拒绝执行。"),
                "REPLAN",
            );
        }
        let mut component_count = 0usize;
        for component in Path::new(relative_path).components() {
            match component {
                Component::Normal(_) => component_count += 1,
                _ => {
                    return finish_with_error(
                        receipt,
                        UninstallState::Failed,
                        ERROR_PLAN_TAMPERED,
                        format!("计划包含路径穿越或非相对路径：{relative_path:?}，拒绝执行。"),
                        "REPLAN",
                    );
                }
            }
        }
        if !is_directory && component_count == 0 {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                "计划中的文件候选使用了空相对路径，拒绝执行。",
                "REPLAN",
            );
        }
        if relative_path.is_empty() && !is_directory {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                "计划中的根候选必须是目录，拒绝执行。",
                "REPLAN",
            );
        }
        if resolve_candidate_path(&root, relative_path).is_none() {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                format!("计划候选路径无法安全解析：{relative_path:?}，拒绝执行。"),
                "REPLAN",
            );
        }
        if !seen_paths.insert(relative_path.to_owned()) {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                format!("计划包含重复候选路径：{relative_path:?}，拒绝执行。"),
                "REPLAN",
            );
        }
        match candidate {
            UninstallCandidate::File(identity) => planned_files.push(identity),
            UninstallCandidate::Directory(identity) => planned_dirs.push(identity),
        }
    }

    // 2) 根目录：仍存在、每一级都无链接、仍是目录、仍不在禁止范围。
    if let Err((message, is_link)) = verify_root_chain(&root, files) {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_ROOT_CHANGED,
            if is_link {
                format!("专属根（或其上级）现在是符号链接/重解析点，拒绝执行：{message}")
            } else {
                format!("专属根已变化或不可读取：{message}")
            },
            "REPLAN",
        );
    }
    if is_forbidden_save_root(&root) {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_ROOT_FORBIDDEN,
            "专属根现在落入禁止清理的范围，拒绝执行。",
            "REPLAN",
        );
    }

    // 3) 受保护路径（计划快照 + 最新列表）：祖先/相同则整体拒绝。
    let protection = match collect_runtime_protection(plan, current_protected) {
        Ok(protection) => protection,
        Err(error) => {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                &error.code,
                error.message,
                &error.next,
            );
        }
    };
    if let Some((protected, kind)) = protection.iter().find(|(protected, _)| {
        paths_overlap(protected, &root) && is_same_or_descendant(protected, &root)
    }) {
        return finish_with_error(
            receipt,
            UninstallState::Failed,
            ERROR_PROTECTED_PATH_CHANGED,
            format!(
                "专属根现在位于受保护路径（{}：{}）之内或与之相同，拒绝执行且不删除任何文件。",
                kind.label(),
                protected.display()
            ),
            "REPLAN",
        );
    }

    // 4) 全量预检：任一候选身份/受保护冲突都会导致零删除。
    for identity in &planned_files {
        let Some(full) = resolve_candidate_path(&root, &identity.relative_path) else {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                format!(
                    "计划候选路径无法安全解析：{:?}，拒绝执行。",
                    identity.relative_path
                ),
                "REPLAN",
            );
        };
        if protection
            .iter()
            .any(|(protected, _)| is_same_or_descendant(protected, &full))
        {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PROTECTED_PATH_CHANGED,
                format!(
                    "候选文件 {} 现在位于受保护路径内，拒绝执行且不删除任何文件。",
                    identity.relative_path
                ),
                "REPLAN",
            );
        }
        match files.lstat(&full) {
            Ok(Some(stat)) if file_identity_matches(identity, &stat) => {}
            Ok(_) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_IDENTITY_CHANGED,
                    format!(
                        "候选文件 {} 在计划后发生变化（大小/修改时间/文件 ID 不一致，或已变成链接/缺失）；未删除任何文件，请重新生成计划。",
                        identity.relative_path
                    ),
                    "REPLAN",
                );
            }
            Err(error) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_STAT_FAILED,
                    format!(
                        "无法复核候选文件 {} 的身份：{error}；未删除任何文件。",
                        identity.relative_path
                    ),
                    "REPLAN",
                );
            }
        }
    }
    for identity in &planned_dirs {
        let Some(full) = resolve_candidate_path(&root, &identity.relative_path) else {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                format!(
                    "计划目录候选无法安全解析：{:?}，拒绝执行。",
                    identity.relative_path
                ),
                "REPLAN",
            );
        };
        if protection
            .iter()
            .any(|(protected, _)| is_same_or_descendant(protected, &full))
        {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PROTECTED_PATH_CHANGED,
                format!(
                    "候选目录 {} 现在位于受保护路径内，拒绝执行且不删除任何文件。",
                    display_relative(&identity.relative_path)
                ),
                "REPLAN",
            );
        }
        match files.lstat(&full) {
            Ok(Some(stat)) if directory_identity_matches(identity, &stat) => {}
            Ok(_) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_IDENTITY_CHANGED,
                    format!(
                        "候选目录 {} 在计划后发生变化（文件 ID 不一致，或已变成链接/缺失）；未删除任何文件，请重新生成计划。",
                        display_relative(&identity.relative_path)
                    ),
                    "REPLAN",
                );
            }
            Err(error) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_STAT_FAILED,
                    format!(
                        "无法复核候选目录 {}：{error}；未删除任何文件。",
                        display_relative(&identity.relative_path)
                    ),
                    "REPLAN",
                );
            }
        }
    }

    // 5) 预检全部通过；在产生任何副作用前消费一次性确认。
    confirmation.consumed = true;

    planned_files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    for identity in &planned_files {
        let Some(full) = resolve_candidate_path(&root, &identity.relative_path) else {
            return finish_with_error(
                receipt,
                UninstallState::Failed,
                ERROR_PLAN_TAMPERED,
                "候选路径在删除前突然无法解析，已停止。",
                "REPLAN",
            );
        };
        // 删除前紧邻复核一次，缩小 TOCTOU 窗口。
        match files.lstat(&full) {
            Ok(Some(stat)) if file_identity_matches(identity, &stat) => {}
            Ok(_) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_IDENTITY_CHANGED,
                    format!(
                        "候选文件 {} 在删除前复核时已变化；已停止，不再删除后续文件或目录。",
                        identity.relative_path
                    ),
                    "RECHECK_AND_REPLAN",
                );
            }
            Err(error) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_CANDIDATE_STAT_FAILED,
                    format!(
                        "删除前无法复核候选文件 {}：{error}；已停止，不再删除后续文件或目录。",
                        identity.relative_path
                    ),
                    "RECHECK_AND_REPLAN",
                );
            }
        }
        match files.remove_file(&full) {
            Ok(()) => {
                receipt.deleted_files.push(identity.relative_path.clone());
                receipt.deleted_bytes = receipt.deleted_bytes.saturating_add(identity.size);
            }
            Err(error) => {
                return finish_with_error(
                    receipt,
                    UninstallState::Failed,
                    ERROR_FILE_DELETE_FAILED,
                    format!(
                        "删除候选文件 {} 失败：{error}；已立即停止，不再删除后续文件或目录。",
                        identity.relative_path
                    ),
                    "RECHECK_AND_REPLAN",
                );
            }
        }
    }

    // 6) 目录：由深到浅、只删空目录；失败/非空仅保留，不影响文件清理结果。
    planned_dirs.sort_by(|left, right| {
        let left_depth = left
            .relative_path
            .split('/')
            .filter(|part| !part.is_empty())
            .count();
        let right_depth = right
            .relative_path
            .split('/')
            .filter(|part| !part.is_empty())
            .count();
        right_depth
            .cmp(&left_depth)
            .then_with(|| right.relative_path.cmp(&left.relative_path))
    });
    for identity in &planned_dirs {
        let Some(full) = resolve_candidate_path(&root, &identity.relative_path) else {
            receipt
                .retained_directories
                .push(display_relative(&identity.relative_path));
            continue;
        };
        let display = display_relative(&identity.relative_path);
        match files.lstat(&full) {
            Ok(Some(stat)) if directory_identity_matches(identity, &stat) => {
                match files.remove_dir(&full) {
                    Ok(()) => receipt.removed_directories.push(display),
                    Err(_) => receipt.retained_directories.push(display),
                }
            }
            Ok(Some(_)) => {
                receipt.retained_directories.push(display.clone());
                push_warning(
                    &mut receipt.warnings,
                    WARN_DIRECTORY_RETAINED,
                    format!("候选目录 {display} 在清理时已变化（可能是链接、被替换或不再是目录），已保留。"),
                );
            }
            Ok(None) => {
                push_warning(
                    &mut receipt.warnings,
                    WARN_CANDIDATE_MISSING,
                    format!("候选目录 {display} 已不存在，跳过目录移除。"),
                );
            }
            Err(error) => {
                receipt.retained_directories.push(display.clone());
                push_warning(
                    &mut receipt.warnings,
                    WARN_DIRECTORY_RETAINED,
                    format!("无法核对候选目录 {display}：{error}，已保留。"),
                );
            }
        }
    }

    receipt.state = UninstallState::Completed;
    receipt.message = format!(
        "便携版清理完成：删除 {} 个候选文件（逻辑字节 {}）；移除 {} 个空目录，保留 {} 个目录。",
        receipt.deleted_files.len(),
        receipt.deleted_bytes,
        receipt.removed_directories.len(),
        receipt.retained_directories.len()
    );
    receipt.error = None;
    receipt.needs_verification = false;
    receipt
}

/// 返回 `Err((message, is_link))`。
fn verify_root_chain(root: &Path, files: &mut dyn FileOps) -> Result<(), (String, bool)> {
    for ancestor in root.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match files.lstat(ancestor) {
            Ok(Some(stat)) => {
                if stat.is_link_like {
                    return Err((format!("{} 是链接/重解析点", ancestor.display()), true));
                }
            }
            Ok(None) => {
                return Err((format!("{} 不存在", ancestor.display()), false));
            }
            Err(error) => {
                return Err((format!("{} 无法读取：{error}", ancestor.display()), false));
            }
        }
    }
    match files.lstat(root) {
        Ok(Some(stat)) if stat.is_dir && !stat.is_link_like => Ok(()),
        Ok(Some(_)) => Err((format!("{} 不是可清理的普通目录", root.display()), false)),
        Ok(None) => Err((format!("{} 不存在", root.display()), false)),
        Err(error) => Err((format!("{} 无法读取：{error}", root.display()), false)),
    }
}

/// 仅供上层的路径判断复用：`candidate` 是否与任一受保护路径重叠。
pub fn candidate_overlaps_protected(candidate: &Path, protected: &[ProtectedPath]) -> bool {
    protected.iter().any(|entry| {
        let norm = normalize_compare_path(&entry.path);
        paths_overlap(&norm, candidate)
    })
}

// ============================================================================
// 测试替身（仅测试构建）
// ============================================================================

#[cfg(test)]
pub mod test_support {
    use super::*;

    /// 记录调用次数的模拟卸载器；不执行任何真实程序。
    #[derive(Debug, Clone)]
    pub struct MockUninstallDriver {
        pub outcome: DriverOutcome,
        pub exit_code: Option<i32>,
        pub message: String,
        calls: Vec<DriverRequest>,
    }

    impl MockUninstallDriver {
        pub fn new(outcome: DriverOutcome, exit_code: Option<i32>, message: &str) -> Self {
            Self {
                outcome,
                exit_code,
                message: message.to_owned(),
                calls: Vec::new(),
            }
        }

        pub fn success() -> Self {
            Self::new(DriverOutcome::Success, Some(0), "mock uninstaller success")
        }

        pub fn failed(exit_code: i32, message: &str) -> Self {
            Self::new(DriverOutcome::Failed, Some(exit_code), message)
        }

        pub fn timeout() -> Self {
            Self::new(DriverOutcome::Timeout, None, "mock uninstaller timed out")
        }

        pub fn unknown() -> Self {
            Self::new(
                DriverOutcome::Unknown,
                None,
                "mock uninstaller outcome unknown",
            )
        }

        pub fn call_count(&self) -> usize {
            self.calls.len()
        }

        pub fn calls(&self) -> &[DriverRequest] {
            &self.calls
        }
    }

    impl UninstallDriver for MockUninstallDriver {
        fn invoke(&mut self, request: &DriverRequest) -> DriverReport {
            self.calls.push(request.clone());
            DriverReport {
                outcome: self.outcome,
                exit_code: self.exit_code,
                message: self.message.clone(),
            }
        }
    }

    /// 在删除指定文件时注入失败的 `FileOps` 包装（用于验证失败即停止）。
    #[derive(Debug, Clone)]
    pub struct FailOnRemoveFile {
        pub inner: StdFileOps,
        pub fail_path: PathBuf,
    }

    impl FailOnRemoveFile {
        pub fn new(fail_path: impl Into<PathBuf>) -> Self {
            Self {
                inner: StdFileOps,
                fail_path: fail_path.into(),
            }
        }
    }

    impl FileOps for FailOnRemoveFile {
        fn lstat(&mut self, path: &Path) -> io::Result<Option<FileStat>> {
            self.inner.lstat(path)
        }

        fn remove_file(&mut self, path: &Path) -> io::Result<()> {
            if path == self.fail_path {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated delete failure",
                ))
            } else {
                self.inner.remove_file(path)
            }
        }

        fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
            self.inner.remove_dir(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn cloud_evidence() -> SaveProtectionEvidence {
        SaveProtectionEvidence::cloud(CloudReadbackProof::verified(
            "snapshot-1",
            "sha256:0123456789abcdef",
        ))
    }

    fn external_evidence() -> SaveProtectionEvidence {
        SaveProtectionEvidence::external(ExternalBackupProof::verified(
            r"E:\verified-backups\target\snapshot-1",
            "sha256:fedcba9876543210",
        ))
    }

    struct Fixture {
        _temp: TempDir,
        base: PathBuf,
        gamehub: PathBuf,
        saves: PathBuf,
        other_game: PathBuf,
        recovery: PathBuf,
        artwork: PathBuf,
        shared: PathBuf,
        root: PathBuf,
        program: PathBuf,
        neighbor: PathBuf,
        adjacent_decoy: PathBuf,
        uninstaller: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().to_path_buf();

            let gamehub = base.join("appdata").join("GameHub");
            let artwork = gamehub.join("artwork").join("game-target");
            let recovery = gamehub.join("recovery").join("game-target").join("task-1");
            fs::create_dir_all(&artwork).unwrap();
            fs::create_dir_all(&recovery).unwrap();
            fs::write(
                gamehub.join("library.json"),
                br#"{"schemaVersion":"1.0","nextSequence":2,"games":[]}"#,
            )
            .unwrap();
            fs::write(artwork.join("poster.png"), b"poster-bytes-never-delete").unwrap();
            fs::write(artwork.join("icon.png"), b"icon-bytes-never-delete").unwrap();
            fs::write(
                recovery.join("slot1.sav.protected-copy"),
                b"protected-copy-bytes",
            )
            .unwrap();

            let saves = base.join("saves").join("target");
            fs::create_dir_all(&saves).unwrap();
            fs::write(saves.join("slot1.sav"), b"save-slot-one").unwrap();
            fs::write(saves.join("slot2.sav"), b"save-slot-two").unwrap();

            let other_game = base.join("games").join("OtherGame");
            fs::create_dir_all(&other_game).unwrap();
            fs::write(other_game.join("OtherGame.exe"), b"MZ-other-game").unwrap();
            fs::write(other_game.join("other.pak"), b"other-game-data").unwrap();

            let shared = base.join("shared-libs");
            fs::create_dir_all(&shared).unwrap();
            fs::write(shared.join("runtime.dll"), b"shared-runtime").unwrap();

            let root = base.join("games").join("TargetGame");
            fs::create_dir_all(root.join("data").join("levels")).unwrap();
            fs::write(root.join("TargetGame.exe"), b"MZ-target-game").unwrap();
            fs::write(
                root.join("data").join("levels").join("level1.dat"),
                b"level-one",
            )
            .unwrap();
            fs::write(root.join("data").join("pack.bin"), b"pack-bytes-123").unwrap();
            fs::write(root.join("empty.txt"), b"").unwrap();
            fs::write(root.join("中文 说明.txt"), "中文内容".as_bytes()).unwrap();

            // 与专属根相邻（同一父目录）的文件、以及同名 exe 的“相邻副本”：
            // 都不在专属根内，绝不能被当作候选或删除。
            let neighbor = base.join("games").join("neighbor-notes.txt");
            fs::write(&neighbor, b"neighbor-notes-never-delete").unwrap();
            let adjacent_decoy = base.join("games").join("TargetGame.exe");
            fs::write(&adjacent_decoy, b"MZ-adjacent-decoy-exe").unwrap();

            let uninstaller_dir = base.join("windows-uninstall");
            fs::create_dir_all(&uninstaller_dir).unwrap();
            let uninstaller = uninstaller_dir.join("Uninstall TargetGame.exe");
            fs::write(&uninstaller, b"MZ-fake-uninstaller-never-executed").unwrap();

            let program = root.join("TargetGame.exe");
            Self {
                _temp: temp,
                base,
                gamehub,
                saves,
                other_game,
                recovery,
                artwork,
                shared,
                root,
                program,
                neighbor,
                adjacent_decoy,
                uninstaller,
            }
        }

        fn protected(&self) -> Vec<ProtectedPath> {
            vec![
                ProtectedPath::new(ProtectedKind::SaveRoot, &self.saves),
                ProtectedPath::new(ProtectedKind::OtherGame, &self.other_game),
                ProtectedPath::new(
                    ProtectedKind::OtherGame,
                    self.other_game.join("OtherGame.exe"),
                ),
                ProtectedPath::new(ProtectedKind::Recovery, &self.recovery),
                ProtectedPath::new(ProtectedKind::Artwork, &self.artwork),
                ProtectedPath::new(ProtectedKind::SharedLibrary, &self.shared),
                ProtectedPath::new(
                    ProtectedKind::Registration,
                    self.gamehub.join("library.json"),
                ),
            ]
        }

        fn request(&self) -> UninstallRequest {
            UninstallRequest {
                game_id: "game-target".to_owned(),
                game_name: "Target Game".to_owned(),
                program_path: self.program.clone(),
                install_kind: InstallKind::Portable,
                dedicated_root: Some(self.root.clone()),
                registered_uninstaller: None,
                protected_paths: self.protected(),
                gamehub_data_dir: self.gamehub.clone(),
                save_roots: vec![self.saves.clone()],
                local_progress: SaveProgress::None,
                save_protection: None,
                plan_ttl_secs: None,
            }
        }

        fn registered_request(&self) -> UninstallRequest {
            let mut request = self.request();
            request.install_kind = InstallKind::Registered;
            request.dedicated_root = None;
            request.registered_uninstaller = Some(RegisteredUninstaller {
                entry_id: "GameHub.Test.TargetGame".to_owned(),
                display_name: "Target Game".to_owned(),
                program_path: self.uninstaller.clone(),
                arguments: vec!["/S".to_owned()],
                install_location: Some(self.root.clone()),
            });
            request
        }

        fn assert_protected_intact(&self) {
            assert_eq!(
                fs::read(self.saves.join("slot1.sav")).unwrap(),
                b"save-slot-one"
            );
            assert_eq!(
                fs::read(self.saves.join("slot2.sav")).unwrap(),
                b"save-slot-two"
            );
            assert_eq!(
                fs::read(self.other_game.join("OtherGame.exe")).unwrap(),
                b"MZ-other-game"
            );
            assert_eq!(
                fs::read(self.other_game.join("other.pak")).unwrap(),
                b"other-game-data"
            );
            assert_eq!(
                fs::read(self.recovery.join("slot1.sav.protected-copy")).unwrap(),
                b"protected-copy-bytes"
            );
            assert_eq!(
                fs::read(self.artwork.join("poster.png")).unwrap(),
                b"poster-bytes-never-delete"
            );
            assert_eq!(
                fs::read(self.artwork.join("icon.png")).unwrap(),
                b"icon-bytes-never-delete"
            );
            assert_eq!(
                fs::read(self.gamehub.join("library.json")).unwrap(),
                br#"{"schemaVersion":"1.0","nextSequence":2,"games":[]}"#
            );
            assert_eq!(
                fs::read(self.shared.join("runtime.dll")).unwrap(),
                b"shared-runtime"
            );
            assert_eq!(
                fs::read(&self.neighbor).unwrap(),
                b"neighbor-notes-never-delete"
            );
            assert_eq!(
                fs::read(&self.adjacent_decoy).unwrap(),
                b"MZ-adjacent-decoy-exe"
            );
            assert_eq!(
                fs::read(&self.uninstaller).unwrap(),
                b"MZ-fake-uninstaller-never-executed"
            );
        }

        fn canonical_root(&self) -> PathBuf {
            dunce::canonicalize(&self.root).unwrap()
        }
    }

    fn file_rels(plan: &UninstallPlan) -> Vec<String> {
        let mut rels: Vec<String> = plan
            .candidates
            .iter()
            .filter(|candidate| candidate.is_file())
            .map(|candidate| candidate.relative_path().to_owned())
            .collect();
        rels.sort();
        rels
    }

    fn candidate_file<'a>(plan: &'a UninstallPlan, relative_path: &str) -> &'a FileIdentity {
        plan.candidates
            .iter()
            .find_map(|candidate| match candidate {
                UninstallCandidate::File(identity) if identity.relative_path == relative_path => {
                    Some(identity)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing file candidate {relative_path}"))
    }

    #[test]
    fn portable_plan_is_read_only_and_records_per_file_identity() {
        let fixture = Fixture::new();
        let before: Vec<(PathBuf, Vec<u8>)> = [
            fixture.program.clone(),
            fixture.root.join("data").join("levels").join("level1.dat"),
            fixture.root.join("data").join("pack.bin"),
            fixture.root.join("empty.txt"),
            fixture.root.join("中文 说明.txt"),
        ]
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();

        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();

        assert_eq!(plan.mode, UninstallMode::PortableCleanup);
        assert_eq!(plan.install_kind, InstallKind::Portable);
        assert_eq!(plan.game_id, "game-target");
        assert!(plan.plan_id.starts_with("uninstall-"));
        assert_eq!(plan.plan_id.len(), "uninstall-".len() + 36);
        assert_eq!(plan.created_at, "2026-01-02T03:04:05.000Z");
        assert_eq!(plan.expires_at, "2026-01-02T03:19:05.000Z");
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan.is_executable());
        assert_eq!(plan.dedicated_root, Some(fixture.canonical_root()));
        assert_eq!(plan.guidance, None);
        assert_eq!(plan.uninstaller, None);

        assert_eq!(
            file_rels(&plan),
            vec![
                "TargetGame.exe".to_owned(),
                "data/levels/level1.dat".to_owned(),
                "data/pack.bin".to_owned(),
                "empty.txt".to_owned(),
                "中文 说明.txt".to_owned(),
            ]
        );
        let directory_rels: Vec<&str> = plan
            .candidates
            .iter()
            .filter_map(|candidate| match candidate {
                UninstallCandidate::Directory(identity) => Some(identity.relative_path.as_str()),
                _ => None,
            })
            .collect();
        assert!(directory_rels.contains(&""));
        assert!(directory_rels.contains(&"data"));
        assert!(directory_rels.contains(&"data/levels"));

        // 零字节文件也算候选；预计逻辑字节只累计文件大小。
        let empty = candidate_file(&plan, "empty.txt");
        assert_eq!(empty.size, 0);
        let expected_bytes: u64 = before
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>();
        assert_eq!(plan.estimated_logical_bytes, expected_bytes);
        assert!(plan.estimated_logical_bytes > 0);

        // 身份：大小、修改时间，Windows 上可选文件 ID 也应记录。
        let pack = candidate_file(&plan, "data/pack.bin");
        let pack_meta = fs::metadata(fixture.root.join("data").join("pack.bin")).unwrap();
        assert_eq!(pack.size, pack_meta.len());
        assert_eq!(
            pack.modified,
            timestamp_from_system_time(pack_meta.modified().unwrap())
        );
        #[cfg(unix)]
        assert!(pack.file_id.is_some());
        #[cfg(windows)]
        assert!(pack.file_id.is_none(), "Windows 上可选文件 ID 目前不记录");
        let _ = candidate_file(&plan, "中文 说明.txt");

        // 受保护路径快照自动合并了存档根与 GameHub 数据目录。
        assert!(plan.protected_paths.iter().any(|protected| {
            protected.kind == ProtectedKind::SaveRoot && protected.path == fixture.saves
        }));
        assert!(plan.protected_paths.iter().any(|protected| {
            protected.kind == ProtectedKind::GameHubData && protected.path == fixture.gamehub
        }));

        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert_eq!(plan.save_guard.state, SaveGuardState::Clear);

        // 计划阶段绝不删除、不写：全部内容原样存在。
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        fixture.assert_protected_intact();

        // 两个计划 id 不应重复。
        let second = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        assert_ne!(first_id(&plan), first_id(&second));
    }

    fn first_id(plan: &UninstallPlan) -> &str {
        &plan.plan_id
    }

    #[test]
    fn portable_execute_cleans_only_planned_candidates_and_keeps_protected_artifacts() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let planned_rels = file_rels(&plan);
        let planned_bytes = plan.estimated_logical_bytes;
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;

        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );

        assert_eq!(
            receipt.state,
            UninstallState::Completed,
            "{:?}",
            receipt.error
        );
        assert!(receipt.error.is_none());
        assert_eq!(receipt.plan_id, plan.plan_id);
        assert_eq!(receipt.mode, UninstallMode::PortableCleanup);
        assert_eq!(receipt.deleted_files, planned_rels);
        assert_eq!(receipt.deleted_bytes, planned_bytes);
        assert!(!receipt.driver_invoked);
        assert_eq!(driver.call_count(), 0, "portable 模式不得调用卸载器");
        assert!(confirmation.consumed);

        assert!(!fixture.root.exists(), "空专属根应被移除");
        assert!(!fixture.program.exists());
        assert!(receipt.removed_directories.contains(&".".to_owned()));
        assert!(receipt.retained_directories.is_empty());

        // 相邻文件、相邻同名 exe、其它游戏、存档、保护副本、配图、登记、共享库
        // 以及注入用卸载器都保持原样。
        fixture.assert_protected_intact();
        assert_eq!(
            fs::read(&fixture.neighbor).unwrap(),
            b"neighbor-notes-never-delete"
        );
        assert_eq!(
            fs::read(&fixture.adjacent_decoy).unwrap(),
            b"MZ-adjacent-decoy-exe"
        );
        assert!(!fixture
            .other_game
            .join("OtherGame.exe")
            .starts_with(&fixture.root));
    }

    #[test]
    fn protected_subtree_inside_root_is_skipped_and_saves_are_never_deleted() {
        let fixture = Fixture::new();
        let inside_saves = fixture.root.join("saves");
        fs::create_dir_all(&inside_saves).unwrap();
        fs::write(inside_saves.join("slot.dat"), b"precious-local-save").unwrap();

        let mut request = fixture.request();
        request.save_roots = vec![inside_saves.clone()];
        request.local_progress = SaveProgress::Local;
        request.save_protection = Some(cloud_evidence());

        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert_eq!(plan.save_guard.state, SaveGuardState::Protected);
        assert!(plan.save_guard.protection_verified);
        assert_eq!(
            plan.save_guard.evidence_kind,
            Some(SaveEvidenceKind::CloudReadback)
        );
        assert!(plan.save_guard.message.contains("存档已保护"));

        let skipped = plan
            .skipped
            .iter()
            .find(|item| item.relative_path == "saves")
            .expect("saves 目录应记录为受保护跳过项");
        assert_eq!(skipped.reason, SkipReason::ProtectedPath);
        assert_eq!(skipped.protected_kind, Some(ProtectedKind::SaveRoot));
        assert!(!file_rels(&plan).iter().any(|rel| rel.starts_with("saves/")));
        assert!(!plan
            .candidates
            .iter()
            .any(|candidate| candidate.relative_path().starts_with("saves")));
        assert!(plan
            .warnings
            .iter()
            .any(|warning| warning.code == WARN_PROTECTED_PATHS_SKIPPED));
        let plan_bytes = plan.estimated_logical_bytes;

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &request.protected_paths,
            &mut driver,
            &mut ops,
        );

        assert_eq!(
            receipt.state,
            UninstallState::Completed,
            "{:?}",
            receipt.error
        );
        assert_eq!(receipt.deleted_bytes, plan_bytes);
        assert_eq!(
            fs::read(inside_saves.join("slot.dat")).unwrap(),
            b"precious-local-save"
        );
        assert!(fixture.root.exists(), "保存着受保护存档的根目录应被保留");
        assert!(!fixture.program.exists());
        assert!(receipt.retained_directories.contains(&".".to_owned()));
        assert!(!receipt.removed_directories.contains(&".".to_owned()));
        assert!(receipt
            .warnings
            .iter()
            .any(|warning| warning.code == WARN_PROTECTED_PATHS_SKIPPED));
    }

    #[test]
    fn local_progress_without_verified_evidence_blocks_and_never_deletes() {
        let fixture = Fixture::new();
        let mut request = fixture.request();
        request.local_progress = SaveProgress::Local;

        // 1) 完全没有证据。
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::PortableCleanup);
        assert_eq!(
            plan.save_guard.state,
            SaveGuardState::NeedsBackupAndVerification
        );
        assert!(!plan.save_guard.protection_verified);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_SAVE_BACKUP_REQUIRED));
        assert!(plan.blockers.iter().any(|blocker| {
            blocker.code == BLOCKER_SAVE_BACKUP_REQUIRED
                && blocker.message.contains("需先备份并验证")
        }));
        assert!(!plan.is_executable());
        // 仍提供只读候选预览。
        assert!(!file_rels(&plan).is_empty());

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(receipt.error.as_ref().unwrap().code, ERROR_PLAN_BLOCKED);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(receipt.deleted_bytes, 0);
        assert_eq!(driver.call_count(), 0);
        assert!(!confirmation.consumed, "被阻塞的计划不应消费确认凭据");
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // 2) 未验证 / 摘要为空 / 字段不完整的“证据”都不能算已保护。
        let invalid_evidence = [
            SaveProtectionEvidence {
                cloud_readback: Some(CloudReadbackProof {
                    snapshot_id: "snapshot-1".to_owned(),
                    manifest_digest: "sha256:abc".to_owned(),
                    verified: false,
                    verified_at: None,
                }),
                external_backup: None,
            },
            SaveProtectionEvidence {
                cloud_readback: Some(CloudReadbackProof {
                    snapshot_id: "snapshot-1".to_owned(),
                    manifest_digest: "   ".to_owned(),
                    verified: true,
                    verified_at: None,
                }),
                external_backup: None,
            },
            SaveProtectionEvidence {
                cloud_readback: None,
                external_backup: Some(ExternalBackupProof {
                    backup_location: "  ".to_owned(),
                    digest: "sha256:abc".to_owned(),
                    verified: true,
                    verified_at: None,
                }),
            },
            SaveProtectionEvidence {
                cloud_readback: None,
                external_backup: Some(ExternalBackupProof {
                    backup_location: r"E:\backups\x".to_owned(),
                    digest: "sha256:abc".to_owned(),
                    verified: false,
                    verified_at: None,
                }),
            },
            SaveProtectionEvidence::default(),
        ];
        for evidence in invalid_evidence.iter() {
            let mut request = request.clone();
            request.save_protection = Some(evidence.clone());
            let plan = plan_uninstall(&request, fixed_now()).unwrap();
            assert_eq!(
                plan.save_guard.state,
                SaveGuardState::NeedsBackupAndVerification,
                "invalid evidence must not count: {evidence:?}"
            );
            assert!(!plan.save_guard.protection_verified);
            assert!(!plan.is_executable());
            assert!(plan
                .blockers
                .iter()
                .any(|blocker| blocker.code == BLOCKER_SAVE_BACKUP_REQUIRED));
            assert!(plan
                .warnings
                .iter()
                .any(|warning| warning.code == WARN_PROTECTED_EVIDENCE_UNVERIFIED));
        }

        // 3) 显式验证证据（云回读 / 外部备份）才可以标记“存档已保护”。
        for evidence in [cloud_evidence(), external_evidence()] {
            let fixture = Fixture::new();
            let mut request = fixture.request();
            request.local_progress = SaveProgress::Local;
            request.save_protection = Some(evidence.clone());
            let plan = plan_uninstall(&request, fixed_now()).unwrap();
            assert_eq!(plan.save_guard.state, SaveGuardState::Protected);
            assert!(plan.save_guard.protection_verified);
            assert_eq!(plan.save_guard.evidence_kind, evidence.evidence_kind());
            assert!(!plan
                .blockers
                .iter()
                .any(|blocker| blocker.code == BLOCKER_SAVE_BACKUP_REQUIRED));
            assert!(plan.is_executable(), "{:?}", plan.blockers);

            let mut confirmation = plan.confirmation_after_user_confirmation();
            let mut driver = MockUninstallDriver::success();
            let mut ops = StdFileOps;
            let receipt = execute_uninstall(
                &plan,
                &mut confirmation,
                fixed_now(),
                &fixture.protected(),
                &mut driver,
                &mut ops,
            );
            assert_eq!(
                receipt.state,
                UninstallState::Completed,
                "{:?}",
                receipt.error
            );
            // 卸载本身不等于清理存档：已登记存档根即使证据齐备也保持原样。
            assert_eq!(
                fs::read(fixture.saves.join("slot1.sav")).unwrap(),
                b"save-slot-one"
            );
            fixture.assert_protected_intact();
        }
    }

    #[test]
    fn unregistered_save_locations_forbid_automatic_deep_cleanup() {
        let fixture = Fixture::new();
        let mut request = fixture.request();
        request.save_roots.clear();

        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(
            plan.save_guard.state,
            SaveGuardState::UnregisteredSaveLocations
        );
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_SAVE_LOCATIONS_UNREGISTERED));
        assert!(!plan.is_executable());

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(receipt.error.as_ref().unwrap().code, ERROR_PLAN_BLOCKED);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // 即使有本地进度和已验证证据，未登记存档位置仍禁止自动深度清理。
        request.local_progress = SaveProgress::Local;
        request.save_protection = Some(cloud_evidence());
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(
            plan.save_guard.state,
            SaveGuardState::UnregisteredSaveLocations
        );
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_SAVE_LOCATIONS_UNREGISTERED));
        assert!(!plan.is_executable());
    }

    #[test]
    fn unknown_ownership_and_missing_explicit_ownership_only_return_guidance() {
        let fixture = Fixture::new();
        let canonical_root = fixture.canonical_root();

        // a) 归属未知：即使携带一个根路径，也只能引导，不扫描、不清理。
        let mut request = fixture.request();
        request.install_kind = InstallKind::Unknown;
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_OWNERSHIP_UNKNOWN));
        assert!(plan.candidates.is_empty());
        assert_eq!(plan.estimated_logical_bytes, 0);
        assert!(plan.skipped.is_empty());
        assert_eq!(plan.dedicated_root, None);
        assert!(!plan.is_executable());
        let guidance = plan.guidance.as_ref().expect("guidance plan");
        assert_eq!(
            guidance.open_install_directory,
            Some(canonical_root.clone())
        );
        assert!(guidance.open_windows_uninstall_entry);
        assert!(guidance.note.contains("不会自动删除"));

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(receipt.error.as_ref().unwrap().code, ERROR_PLAN_BLOCKED);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(driver.call_count(), 0);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // b) PORTABLE 但用户未明确指定专属根：只能引导；不得把 exe 父目录当根。
        let mut request = fixture.request();
        request.dedicated_root = None;
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan.blockers.iter().any(|blocker| {
            blocker.code == BLOCKER_DEDICATED_ROOT_REQUIRED
                && blocker.message.contains("不能直接把 exe 父目录当作专属根")
        }));
        assert!(plan.candidates.is_empty());
        assert_eq!(plan.dedicated_root, None);
        let guidance = plan.guidance.as_ref().expect("guidance plan");
        assert_eq!(
            guidance.open_install_directory,
            Some(canonical_root.clone())
        );
        assert!(guidance.message.contains("仅提供手动引导"));

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(driver.call_count(), 0);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // c) REGISTERED 但没有登记卸载入口：引导打开安装目录 / Windows 卸载入口。
        let mut request = fixture.request();
        request.install_kind = InstallKind::Registered;
        request.dedicated_root = None;
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_REGISTERED_UNINSTALLER_REQUIRED));
        assert!(plan.candidates.is_empty());
        let guidance = plan.guidance.as_ref().expect("guidance plan");
        assert_eq!(guidance.open_install_directory, Some(canonical_root));
        assert!(guidance.open_windows_uninstall_entry);
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(driver.call_count(), 0);
        fixture.assert_protected_intact();
    }

    #[test]
    fn registered_entry_with_missing_program_or_invalid_entry_is_guidance_only() {
        let fixture = Fixture::new();

        let mut request = fixture.registered_request();
        request
            .registered_uninstaller
            .as_mut()
            .unwrap()
            .program_path = fixture.base.join("windows-uninstall").join("missing.exe");
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_REGISTERED_UNINSTALLER_UNAVAILABLE));
        assert!(plan.candidates.is_empty());
        assert!(plan.guidance.is_some());

        let mut request = fixture.registered_request();
        request.registered_uninstaller.as_mut().unwrap().entry_id = "   ".to_owned();
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_REGISTERED_UNINSTALLER_INVALID));
        assert!(plan.candidates.is_empty());
        fixture.assert_protected_intact();
    }

    #[test]
    fn forbidden_root_ranges_are_blocked_before_any_candidate_scan() {
        let fixture = Fixture::new();

        // GameHub 自身数据目录不能作为专属根（受保护路径重叠）。
        let mut request = fixture.request();
        request.dedicated_root = Some(fixture.gamehub.clone());
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_ROOT_OVERLAPS_PROTECTED));
        assert!(plan.candidates.is_empty());
        assert_eq!(plan.estimated_logical_bytes, 0);
        assert!(plan.guidance.is_some());
        assert!(!plan.is_executable());
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(driver.call_count(), 0);
        assert!(fixture.gamehub.join("library.json").exists());

        // 根位于受保护共享库之内也不能清理。
        let protected_zone = fixture.base.join("protected-zone");
        let child = protected_zone.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("keep.txt"), b"protected-zone-file").unwrap();
        let mut request = fixture.request();
        request.program_path = child.join("missing.exe");
        request.dedicated_root = Some(child.clone());
        request.protected_paths.push(ProtectedPath::new(
            ProtectedKind::SharedLibrary,
            &protected_zone,
        ));
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_ROOT_OVERLAPS_PROTECTED));
        assert!(plan.candidates.is_empty());
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &request.protected_paths,
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert!(child.join("keep.txt").exists());

        // 整盘、用户主目录、系统目录：复用 path_policy::is_forbidden_save_root。
        #[cfg(windows)]
        {
            let mut roots: Vec<PathBuf> = vec![PathBuf::from(r"C:\")];
            if let Some(home) = std::env::var_os("USERPROFILE") {
                roots.push(PathBuf::from(home));
            }
            if let Some(system) = std::env::var_os("SystemRoot") {
                roots.push(PathBuf::from(system));
            }
            for forbidden in roots {
                let mut request = fixture.request();
                request.dedicated_root = Some(forbidden.clone());
                let plan = plan_uninstall(&request, fixed_now()).unwrap();
                assert_eq!(plan.mode, UninstallMode::GuidanceOnly, "{forbidden:?}");
                assert!(
                    plan.blockers
                        .iter()
                        .any(|blocker| blocker.code == BLOCKER_ROOT_FORBIDDEN),
                    "expected ROOT_FORBIDDEN for {forbidden:?}: {:?}",
                    plan.blockers
                );
                assert!(plan.candidates.is_empty());
                assert!(plan.guidance.is_some());
            }
        }
        fixture.assert_protected_intact();
    }

    #[test]
    fn program_outside_explicit_root_blocks_portable_cleanup() {
        let fixture = Fixture::new();
        let mut request = fixture.request();
        request.program_path = fixture.other_game.join("OtherGame.exe");
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::GuidanceOnly);
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_PROGRAM_OUTSIDE_DEDICATED_ROOT));
        assert!(plan.candidates.is_empty());
        assert!(plan.guidance.is_some());

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();
    }

    #[cfg(windows)]
    fn make_dir_link(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("spawn cmd mklink /J");
        assert!(
            status.success(),
            "mklink /J failed for {link:?} -> {target:?}"
        );
    }

    #[cfg(unix)]
    fn make_dir_link(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn links_inside_root_are_skipped_never_followed_and_never_deleted() {
        let fixture = Fixture::new();
        let outside = fixture.base.join("outside-target");
        fs::create_dir_all(outside.join("nested")).unwrap();
        fs::write(outside.join("nested").join("precious.bin"), b"never-touch").unwrap();
        let link = fixture.root.join("linked-outside");
        make_dir_link(&link, &outside);

        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        let skipped = plan
            .skipped
            .iter()
            .find(|item| item.relative_path == "linked-outside")
            .expect("junction/symlink should be recorded as skipped");
        assert_eq!(skipped.reason, SkipReason::Link);
        assert!(plan
            .candidates
            .iter()
            .all(|candidate| !candidate.relative_path().starts_with("linked-outside")));
        assert!(plan
            .warnings
            .iter()
            .any(|warning| warning.code == WARN_LINKS_SKIPPED));
        assert!(plan.is_executable());

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(
            receipt.state,
            UninstallState::Completed,
            "{:?}",
            receipt.error
        );
        assert_eq!(
            fs::read(outside.join("nested").join("precious.bin")).unwrap(),
            b"never-touch"
        );
        assert!(fs::symlink_metadata(&link).is_ok(), "链接本身不应被删除");
        assert!(fixture.root.exists(), "根内仍有链接，根目录不能被移除");
        assert!(!fixture.program.exists());
        assert!(receipt.retained_directories.contains(&".".to_owned()));
        fixture.assert_protected_intact();
    }

    #[test]
    fn candidate_changed_after_plan_fails_preflight_with_zero_deletions() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let victim = fixture.root.join("data").join("pack.bin");
        fs::write(&victim, b"changed-content-after-plan").unwrap();

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );

        assert_eq!(receipt.state, UninstallState::Failed);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_CANDIDATE_IDENTITY_CHANGED
        );
        assert!(receipt.deleted_files.is_empty(), "预检失败必须零删除");
        assert_eq!(receipt.deleted_bytes, 0);
        assert_eq!(driver.call_count(), 0);
        assert!(!confirmation.consumed);

        assert!(fixture.root.join("data").join("pack.bin").exists());
        assert!(fixture.program.exists());
        assert!(fixture
            .root
            .join("data")
            .join("levels")
            .join("level1.dat")
            .exists());
        assert!(fixture.root.join("empty.txt").exists());
        assert_eq!(fs::read(&victim).unwrap(), b"changed-content-after-plan");
        assert!(fixture.root.exists());
    }

    #[test]
    fn tampered_plan_with_traversal_or_absolute_path_is_rejected() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let outside = fixture.base.join("outside-target.txt");
        fs::write(&outside, b"outside-file").unwrap();
        let outside_meta = fs::metadata(&outside).unwrap();
        let outside_identity = FileIdentity {
            relative_path: String::new(),
            size: outside_meta.len(),
            modified: timestamp_from_system_time(outside_meta.modified().unwrap()),
            file_id: file_id_from_metadata(&outside_meta),
        };

        let bad_paths = [
            "../outside-target.txt".to_owned(),
            "data/../../outside-target.txt".to_owned(),
            "data/../data/pack.bin".to_owned(),
            outside.to_string_lossy().into_owned(),
            "..\\outside-target.txt".to_owned(),
        ];
        for bad in bad_paths {
            let mut tampered = plan.clone();
            let mut identity = outside_identity.clone();
            identity.relative_path = bad.clone();
            tampered.candidates.push(UninstallCandidate::File(identity));
            let mut confirmation = tampered.confirmation_after_user_confirmation();
            let mut driver = MockUninstallDriver::success();
            let mut ops = StdFileOps;
            let receipt = execute_uninstall(
                &tampered,
                &mut confirmation,
                fixed_now(),
                &fixture.protected(),
                &mut driver,
                &mut ops,
            );
            assert_eq!(receipt.state, UninstallState::Failed, "path {bad:?}");
            assert_eq!(
                receipt.error.as_ref().unwrap().code,
                ERROR_PLAN_TAMPERED,
                "path {bad:?}"
            );
            assert!(receipt.deleted_files.is_empty(), "path {bad:?}");
            assert!(receipt.removed_directories.is_empty(), "path {bad:?}");
            assert!(outside.exists(), "path {bad:?}");
            assert!(fixture.program.exists(), "path {bad:?}");
            assert!(fixture.root.exists(), "path {bad:?}");
        }
    }

    #[test]
    fn expired_plan_is_refused_with_zero_side_effects() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let later = fixed_now() + Duration::seconds(DEFAULT_PLAN_TTL_SECS as i64 + 1);
        assert!(plan.is_expired(later));
        assert!(!plan.is_expired(fixed_now()));

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            later,
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::Expired);
        assert_eq!(receipt.error.as_ref().unwrap().code, ERROR_PLAN_EXPIRED);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(receipt.deleted_bytes, 0);
        assert_eq!(driver.call_count(), 0);
        assert!(!confirmation.consumed);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();
    }

    #[test]
    fn unconfirmed_or_mismatched_confirmation_does_nothing() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();

        let mut unconfirmed = UninstallConfirmation {
            plan_id: plan.plan_id.clone(),
            confirmed: false,
            consumed: false,
        };
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut unconfirmed,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_CONFIRMATION_REQUIRED
        );
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(driver.call_count(), 0);
        assert!(!unconfirmed.consumed);
        assert!(fixture.program.exists());

        let mut mismatched = UninstallConfirmation {
            plan_id: "another-plan".to_owned(),
            confirmed: true,
            consumed: false,
        };
        let receipt = execute_uninstall(
            &plan,
            &mut mismatched,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_CONFIRMATION_REQUIRED
        );
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(driver.call_count(), 0);
        assert!(!mismatched.consumed);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();
    }

    #[test]
    fn fresh_protected_path_after_plan_blocks_all_deletions() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let mut fresh = fixture.protected();
        fresh.push(ProtectedPath::new(
            ProtectedKind::Other,
            fixture.root.join("data").join("pack.bin"),
        ));

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fresh,
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::Failed);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_PROTECTED_PATH_CHANGED
        );
        assert!(receipt.deleted_files.is_empty(), "新增受保护路径必须零删除");
        assert_eq!(receipt.deleted_bytes, 0);
        assert!(fixture.program.exists());
        assert!(fixture.root.join("data").join("pack.bin").exists());
        assert!(!confirmation.consumed);
    }

    #[test]
    fn file_delete_failure_stops_further_deletions_and_remains_failed() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.request(), fixed_now()).unwrap();
        let victim = fixture.root.join("data").join("pack.bin");
        let fail_path = plan
            .dedicated_root
            .as_ref()
            .unwrap()
            .join("data")
            .join("pack.bin");

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = FailOnRemoveFile::new(fail_path);
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );

        let expected_order = file_rels(&plan);
        let position = expected_order
            .iter()
            .position(|rel| rel == "data/pack.bin")
            .unwrap();
        assert_eq!(receipt.state, UninstallState::Failed);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_FILE_DELETE_FAILED
        );
        assert_eq!(receipt.deleted_files, expected_order[..position]);
        let expected_bytes: u64 = expected_order[..position]
            .iter()
            .map(|rel| candidate_file(&plan, rel).size)
            .sum();
        assert_eq!(receipt.deleted_bytes, expected_bytes);
        assert!(confirmation.consumed);

        assert!(victim.exists(), "失败文件必须保留");
        for rel in &expected_order[position..] {
            assert!(fixture.root.join(rel).exists(), "失败后不得继续删除 {rel}");
        }
        assert!(victim.exists());
        assert!(fixture.root.exists(), "失败后不得继续移除目录");
        assert!(receipt.removed_directories.is_empty());
        assert_eq!(driver.call_count(), 0);

        // 同一确认再次执行会被拒绝，不会重放已删除的候选。
        let again = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(again.state, UninstallState::Failed);
        assert_eq!(
            again.error.as_ref().unwrap().code,
            ERROR_CONFIRMATION_ALREADY_USED
        );
        assert!(again.deleted_files.is_empty());
        assert_eq!(driver.call_count(), 0);
    }

    #[test]
    fn registered_success_invokes_injected_driver_once_without_deleting_files() {
        let fixture = Fixture::new();
        let request = fixture.registered_request();
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::RegisteredUninstaller);
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan.is_executable());
        assert!(
            plan.candidates.is_empty(),
            "登记模式不得自行枚举/删除安装文件"
        );
        assert_eq!(plan.estimated_logical_bytes, 0);
        assert!(plan.skipped.is_empty());
        assert_eq!(plan.dedicated_root, None);
        assert_eq!(
            plan.uninstaller.as_ref().unwrap().entry_id,
            "GameHub.Test.TargetGame"
        );
        assert!(plan
            .warnings
            .iter()
            .any(|warning| warning.code == WARN_REGISTERED_UNINSTALLER_ONLY));

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(
            receipt.state,
            UninstallState::DeferredVerification,
            "{:?}",
            receipt.error
        );
        assert!(receipt.error.is_none());
        assert!(receipt.driver_invoked);
        assert_eq!(receipt.driver_outcome, Some(DriverOutcome::Success));
        assert_eq!(receipt.driver_exit_code, Some(0));
        assert!(receipt.needs_verification);
        assert_eq!(driver.call_count(), 1);
        assert_eq!(driver.calls()[0].plan_id, plan.plan_id);
        assert_eq!(driver.calls()[0].game_id, "game-target");
        assert_eq!(driver.calls()[0].entry.entry_id, "GameHub.Test.TargetGame");
        assert_eq!(driver.calls()[0].entry.arguments, vec!["/S".to_owned()]);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(receipt.deleted_bytes, 0);
        assert!(confirmation.consumed);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // 同一确认再次执行：不得再次调用卸载器。
        let again = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(again.state, UninstallState::Failed);
        assert_eq!(
            again.error.as_ref().unwrap().code,
            ERROR_CONFIRMATION_ALREADY_USED
        );
        assert!(!again.driver_invoked);
        assert_eq!(driver.call_count(), 1);
        assert!(again.deleted_files.is_empty());
    }

    #[test]
    fn registered_failure_invokes_once_reports_failure_and_deletes_nothing() {
        let fixture = Fixture::new();
        let plan = plan_uninstall(&fixture.registered_request(), fixed_now()).unwrap();
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::failed(1603, "simulated failure");
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::Failed);
        assert_eq!(
            receipt.error.as_ref().unwrap().code,
            ERROR_UNINSTALLER_FAILED
        );
        assert_eq!(receipt.driver_outcome, Some(DriverOutcome::Failed));
        assert_eq!(receipt.driver_exit_code, Some(1603));
        assert!(receipt.driver_invoked);
        assert!(!receipt.needs_verification);
        assert_eq!(driver.call_count(), 1);
        assert!(receipt.deleted_files.is_empty());
        assert_eq!(receipt.deleted_bytes, 0);
        assert!(confirmation.consumed);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        let again = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(again.state, UninstallState::Failed);
        assert_eq!(
            again.error.as_ref().unwrap().code,
            ERROR_CONFIRMATION_ALREADY_USED
        );
        assert!(!again.driver_invoked);
        assert_eq!(driver.call_count(), 1);
        assert!(again.deleted_files.is_empty());
    }

    #[test]
    fn registered_timeout_and_unknown_defer_verification_and_never_call_again() {
        let fixture = Fixture::new();
        let cases = [
            (
                MockUninstallDriver::timeout(),
                ERROR_UNINSTALLER_TIMEOUT,
                DriverOutcome::Timeout,
            ),
            (
                MockUninstallDriver::unknown(),
                ERROR_UNINSTALLER_UNKNOWN,
                DriverOutcome::Unknown,
            ),
        ];
        for (driver, expected_code, expected_outcome) in cases {
            let plan = plan_uninstall(&fixture.registered_request(), fixed_now()).unwrap();
            let mut confirmation = plan.confirmation_after_user_confirmation();
            let mut driver = driver;
            let mut ops = StdFileOps;
            let receipt = execute_uninstall(
                &plan,
                &mut confirmation,
                fixed_now(),
                &fixture.protected(),
                &mut driver,
                &mut ops,
            );
            assert_eq!(receipt.state, UninstallState::DeferredVerification);
            assert_eq!(receipt.error.as_ref().unwrap().code, expected_code);
            assert_eq!(receipt.driver_outcome, Some(expected_outcome));
            assert!(receipt.driver_invoked);
            assert!(receipt.needs_verification);
            assert_eq!(driver.call_count(), 1);
            assert!(receipt.deleted_files.is_empty());
            assert!(confirmation.consumed);
            assert!(receipt
                .warnings
                .iter()
                .any(|warning| warning.code == WARN_UNINSTALLER_VERIFICATION_REQUIRED));
            assert!(fixture.program.exists());

            // 结果未知/超时：同一确认绝不能再调用一次。
            let again = execute_uninstall(
                &plan,
                &mut confirmation,
                fixed_now(),
                &fixture.protected(),
                &mut driver,
                &mut ops,
            );
            assert_eq!(again.state, UninstallState::Failed);
            assert_eq!(
                again.error.as_ref().unwrap().code,
                ERROR_CONFIRMATION_ALREADY_USED
            );
            assert!(!again.driver_invoked);
            assert_eq!(
                driver.call_count(),
                1,
                "unknown/timeout must never re-invoke"
            );
            assert!(again.deleted_files.is_empty());
            fixture.assert_protected_intact();
        }
    }

    #[test]
    fn registered_uninstall_is_blocked_when_local_saves_lack_verified_protection() {
        let fixture = Fixture::new();
        let mut request = fixture.registered_request();
        request.local_progress = SaveProgress::Local;
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert_eq!(plan.mode, UninstallMode::RegisteredUninstaller);
        assert!(!plan.blockers.is_empty());
        assert!(plan
            .blockers
            .iter()
            .any(|blocker| blocker.code == BLOCKER_SAVE_BACKUP_REQUIRED));
        assert!(!plan.is_executable());

        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::WaitingUser);
        assert_eq!(receipt.error.as_ref().unwrap().code, ERROR_PLAN_BLOCKED);
        assert_eq!(driver.call_count(), 0);
        assert!(!receipt.driver_invoked);
        assert!(!confirmation.consumed);
        assert!(fixture.program.exists());
        fixture.assert_protected_intact();

        // 显式证据齐备后，同一登记计划可执行，但存档仍原样保留。
        request.save_protection = Some(external_evidence());
        let plan = plan_uninstall(&request, fixed_now()).unwrap();
        assert!(plan.is_executable(), "{:?}", plan.blockers);
        assert_eq!(plan.save_guard.state, SaveGuardState::Protected);
        let mut confirmation = plan.confirmation_after_user_confirmation();
        let mut driver = MockUninstallDriver::success();
        let mut ops = StdFileOps;
        let receipt = execute_uninstall(
            &plan,
            &mut confirmation,
            fixed_now(),
            &fixture.protected(),
            &mut driver,
            &mut ops,
        );
        assert_eq!(receipt.state, UninstallState::DeferredVerification);
        assert_eq!(driver.call_count(), 1);
        assert_eq!(
            fs::read(fixture.saves.join("slot1.sav")).unwrap(),
            b"save-slot-one"
        );
        fixture.assert_protected_intact();
    }
}
