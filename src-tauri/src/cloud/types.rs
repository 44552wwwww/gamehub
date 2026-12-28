//! 应用内云存储的 IPC / 内部 API 类型。全部使用 camelCase，时间带偏移。

use crate::saves::{ManifestRootKind, SnapshotManifest};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// 绑定记录中的 provider 标识（与协议层 `PROVIDER_ID` 区分：这里描述应用绑定类型）。
pub const BINDING_PROVIDER_ID: &str = "webdav-loopback";
/// 面向用户的 provider 可读名称。不宣称真实夸克已验证。
pub const STORAGE_PROVIDER_DISPLAY: &str = "本机 OpenList / WebDAV";
/// 绑定文件名（位于 data_dir/storage 下）。
pub const BINDINGS_FILE_NAME: &str = "bindings.json";
/// 云端“最近一次列出/成功上传”索引名（位于 data_dir/storage 下）。
pub const CLOUD_INDEX_FILE_NAME: &str = "cloud_index.json";

/// `connect_storage` 入参。`password` 只用于本次命令：不实现 Debug、不序列化回显，
/// 也不进入任何错误文本或持久化结构。
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectStorageInput {
    pub base_url: String,
    pub test_prefix: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub label: Option<String>,
}

impl fmt::Debug for ConnectStorageInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectStorageInput")
            .field("base_url", &self.base_url)
            .field("test_prefix", &self.test_prefix)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("label", &self.label)
            .finish()
    }
}

/// 用现有 `ConvertFrom-SecureString` 密文文件创建绑定（不输入、不解出、不回显密码）。
/// 仅 Rust API；不注册为 Tauri 命令。
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedStorageBindingInput {
    pub base_url: String,
    pub test_prefix: String,
    pub username: String,
    #[serde(default)]
    pub label: Option<String>,
    /// 现有 DPAPI 十六进制密文文件的绝对路径，例如本机 OpenList 的
    /// `D:\OpenList\gamehub-t01.dpapi`。不会被复制为引用，只读取其密文内容。
    pub credential_file: PathBuf,
}

impl fmt::Debug for SeedStorageBindingInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedStorageBindingInput")
            .field("base_url", &self.base_url)
            .field("test_prefix", &self.test_prefix)
            .field("username", &self.username)
            .field("label", &self.label)
            .field("credential_file", &"<redacted path>")
            .finish()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStorageInput {
    #[serde(default)]
    pub binding_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisconnectStorageInput {
    #[serde(default)]
    pub binding_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DisconnectStorageResult {
    pub binding_id: Option<String>,
    pub disconnected: bool,
    pub message: String,
}

/// 脱敏的绑定视图。没有 password、密文或凭据文件内容；username 也不在此视图中。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageBindingView {
    pub binding_id: String,
    pub label: String,
    pub base_url: String,
    pub test_prefix: String,
    /// 可读名称，例如 `本机 OpenList / WebDAV`。
    pub provider: String,
    /// 稳定的绑定 provider 标识 `webdav-loopback`。
    pub provider_id: String,
    /// 仅当本次实时只读检查成功（或该绑定最近一次检查成功）时为 true。
    pub connected: bool,
    pub verified_at: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CloudSnapshotSource {
    Cloud,
}

/// 云端完整快照摘要。只有 manifest 解析/校验成功且 save.zip 存在且大小与清单一致
/// 才会出现在返回列表里；不会为列表下载整包。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudSnapshotInfo {
    pub snapshot_id: String,
    pub game_id: String,
    pub game_name: String,
    pub parent_id: Option<String>,
    pub created_at: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub archive_size: u64,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    pub binding_id: String,
    pub source: CloudSnapshotSource,
}

/// 脱敏的跳过/提示信息，不包含远端正文或凭据。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudWarning {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub game_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
}

impl CloudWarning {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            game_id: None,
            snapshot_id: None,
        }
    }

    pub fn for_snapshot(mut self, game_id: &str, snapshot_id: &str) -> Self {
        self.game_id = Some(game_id.to_owned());
        self.snapshot_id = Some(snapshot_id.to_owned());
        self
    }

    pub fn for_game(mut self, game_id: &str) -> Self {
        self.game_id = Some(game_id.to_owned());
        self
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCloudSnapshotsInput {
    pub game_id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListCloudSnapshotsResult {
    pub binding_id: String,
    /// 该游戏的 `snapshots` 目录是否存在；缺失与空目录都不算错误但含义不同。
    pub directory_present: bool,
    pub snapshots: Vec<CloudSnapshotInfo>,
    pub warnings: Vec<CloudWarning>,
    pub listed_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCloudGamesInput {
    #[serde(default)]
    pub binding_id: Option<String>,
}

/// 从最新完整快照的 manifest.roots 提取的根标签；只是展示标签，不是可执行/可写
/// 的本机路径，调用方不得据此直接创建或恢复文件。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudRootInfo {
    pub root_id: String,
    pub path: String,
    pub kind: ManifestRootKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudGameInfo {
    pub game_id: String,
    pub game_name: String,
    pub binding_id: String,
    pub snapshot_count: usize,
    pub latest_snapshot_id: String,
    pub latest_created_at: String,
    /// 最新完整快照的解压后文件总字节数。
    pub latest_total_bytes: u64,
    /// 最新完整快照的 save.zip 字节数。
    pub latest_archive_size: u64,
    /// 所有完整快照的 save.zip 字节数之和（不是本机磁盘占用）。
    pub total_bytes: u64,
    /// 最新完整快照的 roots 标签。
    pub roots: Vec<CloudRootInfo>,
    /// 全部结构完整的快照摘要（按创建时间新到旧）。
    pub snapshots: Vec<CloudSnapshotInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListCloudGamesResult {
    pub binding_id: String,
    /// `GameHub/v1/games` 是否存在。缺失时返回空列表 + warning；权限错误是 Err。
    pub root_present: bool,
    pub games: Vec<CloudGameInfo>,
    pub warnings: Vec<CloudWarning>,
    pub listed_at: String,
}

/// Lightweight recovery candidate: derived only from the top-level readable game
/// directory name. No snapshot directory or manifest has been inspected yet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudGameCandidate {
    pub game_id: String,
    pub game_name: String,
    pub binding_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListCloudGameCandidatesResult {
    pub binding_id: String,
    pub root_present: bool,
    pub candidates: Vec<CloudGameCandidate>,
    pub warnings: Vec<CloudWarning>,
    pub listed_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCloudSnapshotInput {
    #[serde(default)]
    pub binding_id: Option<String>,
    pub game_id: String,
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCloudSnapshotResult {
    pub game_id: String,
    pub snapshot_id: String,
    pub deleted: bool,
    pub remaining: usize,
}

/// 已完整回读并逐文件校验、写入应用数据缓存目录的云端快照。
#[derive(Debug, Clone)]
pub struct VerifiedCloudSnapshot {
    pub binding_id: String,
    pub game_id: String,
    pub snapshot_id: String,
    pub manifest: SnapshotManifest,
    /// 远端 manifest.json 的原始字节（摘要按这些原始字节计算）。
    pub manifest_bytes: Vec<u8>,
    pub manifest_sha256: String,
    /// 最终缓存中的 `save.zip` 路径（位于 app data 下）。
    pub archive_path: PathBuf,
    pub archive_sha256: String,
    pub archive_size: u64,
    pub file_count: usize,
    pub total_bytes: u64,
    pub cache_dir: PathBuf,
    pub verified_at: String,
}

/// 上传结果。`outcomes.archive_outcome()/manifest_outcome()` 可区分是本次创建还是
/// 已存在且完整回读一致（幂等续跑）。
pub struct CloudPublishedSnapshot {
    pub binding_id: String,
    pub snapshot: CloudSnapshotInfo,
    pub outcomes: crate::storage::PublishedSnapshot,
}

/// One explicit `rootId -> local file-picker selection` mapping supplied by the user when
/// adopting a cloud game on a new device. Remote manifest labels are never used as paths.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudRootSelectionInput {
    pub root_id: String,
    pub selection_id: String,
}

/// Register a locally installed program and user-chosen save directories for a cloud game
/// discovered under the bound account. The remote `gameId` is retained so future listings
/// resolve to the same cloud namespace; no file is restored by this command itself.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdoptCloudGameInput {
    pub edit_id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    pub game_id: String,
    pub snapshot_id: String,
    pub program_selection_id: String,
    pub root_selections: Vec<CloudRootSelectionInput>,
}
