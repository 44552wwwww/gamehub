//! 持久化存储绑定与“最近一次列出/成功上传”的云快照索引（均为非敏感元数据）。
//!
//! - 绑定：`{data_dir}/storage/bindings.json`（主）+ `bindings.json.bak`（上一份有效）。
//!   原子写；只在主文件有效时轮换备份；损坏/未来版本只读拒绝，绝不空覆盖。
//! - 凭证：`{data_dir}/storage/credentials/{bindingId}.dpapi`，只有 DPAPI 十六进制密文。
//! - 云快照索引：`{data_dir}/storage/cloud_index.json`，不含凭证，是可重建缓存。

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ApiError, AppResult};
use crate::models::{CloudState, StorageState, StorageStatus};
use crate::storage::{QuarkWebDavConfig, SafeSegment, MAX_USERNAME_CHARS};

use super::types::{
    CloudSnapshotInfo, StorageBindingView, BINDINGS_FILE_NAME, BINDING_PROVIDER_ID,
    CLOUD_INDEX_FILE_NAME, STORAGE_PROVIDER_DISPLAY,
};

pub const BINDINGS_SCHEMA_VERSION: &str = "1.0";
pub const CLOUD_INDEX_SCHEMA_VERSION: &str = "1.0";
pub const MAX_LABEL_CHARS: usize = 64;

pub(crate) fn now_rfc3339() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Millis, false)
}

pub fn storage_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("storage")
}

pub fn bindings_path(data_dir: &Path) -> PathBuf {
    storage_dir(data_dir).join(BINDINGS_FILE_NAME)
}

pub fn bindings_backup_path(data_dir: &Path) -> PathBuf {
    storage_dir(data_dir).join(format!("{BINDINGS_FILE_NAME}.bak"))
}

pub fn credentials_dir(data_dir: &Path) -> PathBuf {
    storage_dir(data_dir).join("credentials")
}

pub fn cloud_cache_root(data_dir: &Path) -> PathBuf {
    storage_dir(data_dir).join("cache")
}

pub fn cloud_index_path(data_dir: &Path) -> PathBuf {
    storage_dir(data_dir).join(CLOUD_INDEX_FILE_NAME)
}

/// 单个已保存的存储绑定（非敏感字段；密码只以 DPAPI 密文文件存在）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StorageBindingRecord {
    pub binding_id: String,
    pub provider: String,
    pub base_url: String,
    pub test_prefix: String,
    pub label: String,
    pub username: String,
    /// 仅文件名（相对 `storage/credentials/`），固定为 `{bindingId}.dpapi`。
    pub credential_file: String,
    pub created_at: String,
    /// 最近一次成功只读验证时间；失败不会抹掉这个“上次验证成功”的事实。
    pub verified_at: Option<String>,
    pub last_checked_at: Option<String>,
    /// 最近一次检查失败的脱敏说明；最近一次检查成功时为 null。
    pub last_error: Option<String>,
}

impl StorageBindingRecord {
    /// 最近一次检查是否成功且存在成功验证记录。启动时据此展示“已配置并验证”，
    /// 不进行任何网络访问。
    pub fn is_verified(&self) -> bool {
        self.verified_at.is_some() && self.last_error.is_none()
    }

    pub fn view(&self, connected: bool, message: impl Into<String>) -> StorageBindingView {
        StorageBindingView {
            binding_id: self.binding_id.clone(),
            label: self.label.clone(),
            base_url: self.base_url.clone(),
            test_prefix: self.test_prefix.clone(),
            provider: STORAGE_PROVIDER_DISPLAY.to_owned(),
            provider_id: BINDING_PROVIDER_ID.to_owned(),
            connected,
            verified_at: self.verified_at.clone(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StorageBindingsFile {
    pub schema_version: String,
    pub active_binding_id: Option<String>,
    pub bindings: Vec<StorageBindingRecord>,
}

impl StorageBindingsFile {
    pub fn empty() -> Self {
        Self {
            schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
            active_binding_id: None,
            bindings: Vec::new(),
        }
    }

    pub fn active(&self) -> Option<&StorageBindingRecord> {
        let id = self.active_binding_id.as_deref()?;
        self.bindings
            .iter()
            .find(|binding| binding.binding_id == id)
    }

    pub fn find(&self, binding_id: &str) -> Option<&StorageBindingRecord> {
        self.bindings
            .iter()
            .find(|binding| binding.binding_id == binding_id)
    }

    pub fn find_index(&self, binding_id: &str) -> Option<usize> {
        self.bindings
            .iter()
            .position(|binding| binding.binding_id == binding_id)
    }
}

fn corrupt_bindings() -> ApiError {
    ApiError::new(
        "CLOUD_BINDINGS_CORRUPT",
        "网盘绑定配置损坏或无法读取；为避免丢失已有绑定，GameHub 没有删除或覆盖原文件",
        "RECONNECT_STORAGE",
    )
}

fn newer_bindings(version: &str) -> ApiError {
    ApiError::new(
        "CLOUD_BINDINGS_NEWER_VERSION",
        format!(
            "网盘绑定配置版本为 {version}，当前 GameHub 只能只读识别 {BINDINGS_SCHEMA_VERSION}；不会降级覆盖"
        ),
        "UPDATE_APP",
    )
}

fn bindings_io() -> ApiError {
    ApiError::new(
        "CLOUD_BINDINGS_IO",
        "无法写入网盘绑定配置；原配置保持不变，请检查磁盘写权限或重试",
        "RETRY_OR_CHECK_DISK",
    )
}

fn is_safe_binding_id(value: &str) -> bool {
    SafeSegment::parse(value).is_ok()
}

/// 校验一条绑定记录的不变量；任何一项不满足都把整个绑定文件视为损坏。
pub fn validate_binding_record(record: &StorageBindingRecord) -> bool {
    if record.provider != BINDING_PROVIDER_ID {
        return false;
    }
    if !is_safe_binding_id(&record.binding_id) {
        return false;
    }
    if record.credential_file != format!("{}.dpapi", record.binding_id) {
        return false;
    }
    if record.username.is_empty()
        || record.username.chars().count() > MAX_USERNAME_CHARS
        || record.username.chars().any(char::is_control)
    {
        return false;
    }
    if record.label.chars().count() > MAX_LABEL_CHARS || record.label.chars().any(char::is_control)
    {
        return false;
    }
    QuarkWebDavConfig::with_base_url(&record.base_url, &record.test_prefix, &record.username)
        .is_ok()
}

fn validate_bindings_file(file: &StorageBindingsFile) -> bool {
    if file.schema_version != BINDINGS_SCHEMA_VERSION {
        return false;
    }
    if let Some(active) = &file.active_binding_id {
        if file.find(active).is_none() {
            return false;
        }
    }
    let mut ids = HashSet::new();
    let mut credential_files = HashSet::new();
    for record in &file.bindings {
        if !validate_binding_record(record) {
            return false;
        }
        if !ids.insert(record.binding_id.as_str())
            || !credential_files.insert(record.credential_file.as_str())
        {
            return false;
        }
    }
    true
}

enum Candidate {
    Missing,
    Valid(StorageBindingsFile),
    Corrupt,
    Unsupported(String),
}

fn read_candidate(path: &Path) -> Candidate {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Candidate::Missing,
        Err(_) => return Candidate::Corrupt,
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Candidate::Corrupt,
    };
    let version = match value.get("schemaVersion").and_then(Value::as_str) {
        Some(version) => version.to_owned(),
        None => return Candidate::Corrupt,
    };
    if version != BINDINGS_SCHEMA_VERSION {
        return Candidate::Unsupported(version);
    }
    match serde_json::from_value::<StorageBindingsFile>(value) {
        Ok(file) if validate_bindings_file(&file) => Candidate::Valid(file),
        _ => Candidate::Corrupt,
    }
}

/// 加载绑定文件。
///
/// 主文件损坏时直接返回错误（不会用备份“猜”一个连接状态，也不会覆盖原文件）；
/// 主文件缺失但备份有效时只读恢复使用备份内容。两者都不存在时返回空绑定。
pub fn load_bindings(data_dir: &Path) -> AppResult<StorageBindingsFile> {
    let primary = read_candidate(&bindings_path(data_dir));
    match primary {
        Candidate::Valid(file) => Ok(file),
        Candidate::Unsupported(version) => Err(newer_bindings(&version)),
        Candidate::Missing => match read_candidate(&bindings_backup_path(data_dir)) {
            Candidate::Valid(file) => Ok(file),
            Candidate::Missing => Ok(StorageBindingsFile::empty()),
            Candidate::Unsupported(version) => Err(newer_bindings(&version)),
            Candidate::Corrupt => Err(corrupt_bindings()),
        },
        Candidate::Corrupt => Err(corrupt_bindings()),
    }
}

/// 原子保存绑定文件。主文件损坏/未来版本时绝不覆盖；主文件有效时先把旧主文件
/// 轮换为 `bindings.json.bak`，再替换主文件。
pub fn save_bindings(data_dir: &Path, file: &StorageBindingsFile) -> AppResult<()> {
    if !validate_bindings_file(file) {
        return Err(ApiError::new(
            "CLOUD_BINDINGS_INVALID",
            "待保存的网盘绑定配置不合法，未写入",
            "RECONNECT_STORAGE",
        ));
    }
    let storage = storage_dir(data_dir);
    fs::create_dir_all(&storage).map_err(|_| bindings_io())?;

    let primary_path = bindings_path(data_dir);
    let backup_path = bindings_backup_path(data_dir);
    match read_candidate(&primary_path) {
        Candidate::Unsupported(version) => return Err(newer_bindings(&version)),
        Candidate::Corrupt => return Err(corrupt_bindings()),
        Candidate::Missing | Candidate::Valid(_) => {}
    }

    let serialized = serde_json::to_vec_pretty(file).map_err(|_| bindings_io())?;
    let temp_path = storage.join(format!(
        ".bindings.json.tmp-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        handle.write_all(&serialized)?;
        handle.flush()?;
        handle.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(bindings_io());
    }

    // 只有“当前主文件有效”才轮换为备份；损坏的主文件绝不能被覆盖或丢弃。
    if let Candidate::Valid(_) = read_candidate(&primary_path) {
        if backup_path.exists() && fs::remove_file(&backup_path).is_err() {
            let _ = fs::remove_file(&temp_path);
            return Err(bindings_io());
        }
        if fs::rename(&primary_path, &backup_path).is_err() {
            let _ = fs::remove_file(&temp_path);
            return Err(bindings_io());
        }
    }
    if fs::rename(&temp_path, &primary_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(bindings_io());
    }
    Ok(())
}

/// 凭证文件的绝对路径；记录已在加载时校验，`credentialFile` 只能是安全的
/// `{bindingId}.dpapi` 文件名。
pub fn credential_path(data_dir: &Path, record: &StorageBindingRecord) -> PathBuf {
    credentials_dir(data_dir).join(&record.credential_file)
}

/// 解析 `bindingId?`：提供了就必须存在；未提供则使用唯一的 active 绑定。
pub fn resolve_binding<'a>(
    file: &'a StorageBindingsFile,
    binding_id: Option<&str>,
) -> AppResult<&'a StorageBindingRecord> {
    match binding_id {
        Some(id) => file.find(id).ok_or_else(|| {
            ApiError::new(
                "CLOUD_BINDING_NOT_FOUND",
                "找不到指定的网盘绑定；请刷新状态或重新连接网盘",
                "RECONNECT_STORAGE",
            )
        }),
        None => file.active().ok_or_else(|| {
            ApiError::new(
                "CLOUD_NOT_CONNECTED",
                "尚未连接网盘；请先配置并验证本机 WebDAV 连接",
                "CONNECT_STORAGE",
            )
        }),
    }
}

fn corrupt_storage_status() -> StorageStatus {
    StorageStatus {
        state: StorageState::Disconnected,
        provider: None,
        message:
            "网盘绑定配置损坏或无法读取，未自动删除或覆盖；请修复配置或重新连接网盘（启动时未联网）"
                .to_owned(),
        connected_at: None,
    }
}

/// 启动/离线时使用的持久化连接状态。绝不联网；不把“配置存在”虚报成实时连接。
pub fn storage_status_from_disk(data_dir: &Path) -> StorageStatus {
    let file = match load_bindings(data_dir) {
        Ok(file) => file,
        Err(error) => {
            if error.code == "CLOUD_BINDINGS_NEWER_VERSION" {
                return StorageStatus {
                    state: StorageState::Disconnected,
                    provider: None,
                    message: "网盘绑定由更新版本的 GameHub 保存，当前版本只读不覆盖；请更新应用或重新连接网盘（启动时未联网）"
                        .to_owned(),
                    connected_at: None,
                };
            }
            return corrupt_storage_status();
        }
    };
    let Some(active) = file.active() else {
        return StorageStatus::disconnected();
    };
    if let Some(error) = &active.last_error {
        return StorageStatus {
            state: StorageState::Error,
            provider: Some(STORAGE_PROVIDER_DISPLAY.to_owned()),
            message: format!("上次只读连接检查失败：{error}（启动时未联网，未自动重试）"),
            connected_at: None,
        };
    }
    match &active.verified_at {
        Some(verified_at) => StorageStatus {
            state: StorageState::Connected,
            provider: Some(STORAGE_PROVIDER_DISPLAY.to_owned()),
            message:
                "上次连接验证通过，未识别网盘账号。启动时未联网，请点击「重新检查连接」确认当前状态。"
                    .to_owned(),
            connected_at: Some(verified_at.clone()),
        },
        None => StorageStatus {
            state: StorageState::Disconnected,
            provider: Some(STORAGE_PROVIDER_DISPLAY.to_owned()),
            message: "网盘绑定尚未通过只读验证，未连接（启动时未联网）".to_owned(),
            connected_at: None,
        },
    }
}

/// 是否存在“已验证且最近一次检查没有失败”的 active 绑定。仅依据持久化元数据，
/// 不联网，也不代表此刻实时可达。
pub fn active_binding_is_verified(data_dir: &Path) -> bool {
    match load_bindings(data_dir) {
        Ok(file) => file.active().is_some_and(StorageBindingRecord::is_verified),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// 云快照索引（不含凭证，可重建）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
struct CloudIndexFile {
    #[serde(default)]
    schema_version: String,
    #[serde(default)]
    bindings: BTreeMap<String, CloudBindingIndex>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
struct CloudBindingIndex {
    #[serde(default)]
    games: BTreeMap<String, CloudGameIndex>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CloudGameIndex {
    game_id: String,
    game_name: String,
    snapshots: Vec<CloudSnapshotInfo>,
    updated_at: String,
}

fn empty_index() -> CloudIndexFile {
    CloudIndexFile {
        schema_version: CLOUD_INDEX_SCHEMA_VERSION.to_owned(),
        bindings: BTreeMap::new(),
    }
}

fn read_cloud_index(data_dir: &Path) -> Option<CloudIndexFile> {
    let bytes = fs::read(cloud_index_path(data_dir)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    if value.get("schemaVersion").and_then(Value::as_str) != Some(CLOUD_INDEX_SCHEMA_VERSION) {
        return None;
    }
    serde_json::from_value::<CloudIndexFile>(value).ok()
}

fn write_cloud_index(data_dir: &Path, index: &CloudIndexFile) -> AppResult<()> {
    let storage = storage_dir(data_dir);
    fs::create_dir_all(&storage).map_err(|_| {
        ApiError::new(
            "CLOUD_INDEX_IO",
            "无法保存云快照索引缓存；不会影响云端或本机存档",
            "RETRY_OR_CHECK_DISK",
        )
    })?;
    let serialized = serde_json::to_vec_pretty(index).map_err(|_| {
        ApiError::new(
            "CLOUD_INDEX_IO",
            "无法序列化云快照索引缓存",
            "RETRY_OR_CHECK_DISK",
        )
    })?;
    let temp = storage.join(format!(
        ".cloud_index.json.tmp-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        handle.write_all(&serialized)?;
        handle.flush()?;
        handle.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(ApiError::new(
            "CLOUD_INDEX_IO",
            "无法写入云快照索引缓存；不会影响云端或本机存档",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    if fs::rename(&temp, cloud_index_path(data_dir)).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(ApiError::new(
            "CLOUD_INDEX_IO",
            "无法替换云快照索引缓存；不会影响云端或本机存档",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    Ok(())
}

fn sort_newest_first(snapshots: &mut [CloudSnapshotInfo]) {
    snapshots.sort_by(|left, right| {
        let left_time = chrono::DateTime::parse_from_rfc3339(&left.created_at).ok();
        let right_time = chrono::DateTime::parse_from_rfc3339(&right.created_at).ok();
        right_time
            .cmp(&left_time)
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| right.snapshot_id.cmp(&left.snapshot_id))
    });
}

// Protect read-modify-write transactions only. Discovery and transfers run outside this lock.
static INDEX_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn index_guard() -> std::sync::MutexGuard<'static, ()> {
    INDEX_WRITE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) struct DiscoveryBaseline(CloudIndexFile);
impl DiscoveryBaseline {
    pub(super) fn capture(data_dir: &Path) -> Self {
        Self(read_cloud_index(data_dir).unwrap_or_else(empty_index))
    }
    pub(super) fn publish(
        &self,
        data_dir: &Path,
        binding_id: &str,
        game_id: &str,
        name: Option<&str>,
        snapshots: Vec<CloudSnapshotInfo>,
    ) -> AppResult<()> {
        let _guard = index_guard();
        let previous = self
            .0
            .bindings
            .get(binding_id)
            .and_then(|b| b.games.get(game_id));
        let index = read_cloud_index(data_dir).unwrap_or_else(empty_index);
        let current = index
            .bindings
            .get(binding_id)
            .and_then(|b| b.games.get(game_id));
        if previous != current || load_bindings(data_dir)?.find(binding_id).is_none() {
            return Err(ApiError::new(
                "CLOUD_INDEX_CHANGED",
                "查询期间云存档或账号发生变化，请刷新列表",
                "REFRESH",
            ));
        }
        replace_snapshots(data_dir, binding_id, game_id, name, snapshots)
    }
}

pub(super) fn forget_snapshot(data_dir: &Path, snapshot: &CloudSnapshotInfo) -> AppResult<usize> {
    let _guard = index_guard();
    let mut remaining =
        cached_cloud_snapshots(data_dir, &snapshot.game_id, Some(&snapshot.binding_id));
    remaining.retain(|item| item.snapshot_id != snapshot.snapshot_id);
    let count = remaining.len();
    replace_snapshots(
        data_dir,
        &snapshot.binding_id,
        &snapshot.game_id,
        Some(&snapshot.game_name),
        remaining,
    )?;
    Ok(count)
}

/// 记录一次成功的 `list_cloud_snapshots` 结果。空列表也会记录为“已列出但没有
/// 可用快照”（NoBackup）；不会因为连接正常就把游戏标成 Available。
pub fn record_cloud_snapshots(
    data_dir: &Path,
    binding_id: &str,
    game_id: &str,
    game_name: Option<&str>,
    snapshots: Vec<CloudSnapshotInfo>,
) -> AppResult<()> {
    let _guard = index_guard();
    replace_snapshots(data_dir, binding_id, game_id, game_name, snapshots)
}

fn replace_snapshots(
    data_dir: &Path,
    binding_id: &str,
    game_id: &str,
    game_name: Option<&str>,
    mut snapshots: Vec<CloudSnapshotInfo>,
) -> AppResult<()> {
    if SafeSegment::parse(binding_id).is_err() || SafeSegment::parse(game_id).is_err() {
        return Ok(());
    }
    sort_newest_first(&mut snapshots);
    let mut index = read_cloud_index(data_dir).unwrap_or_else(empty_index);
    index.schema_version = CLOUD_INDEX_SCHEMA_VERSION.to_owned();
    let binding = index.bindings.entry(binding_id.to_owned()).or_default();
    let previous_name = binding
        .games
        .get(game_id)
        .map(|game| game.game_name.clone());
    let name = game_name
        .map(str::to_owned)
        .or_else(|| snapshots.first().map(|snapshot| snapshot.game_name.clone()))
        .or(previous_name)
        .unwrap_or_else(|| game_id.to_owned());
    binding.games.insert(
        game_id.to_owned(),
        CloudGameIndex {
            game_id: game_id.to_owned(),
            game_name: name,
            snapshots,
            updated_at: now_rfc3339(),
        },
    );
    write_cloud_index(data_dir, &index)
}

/// 记录一次成功上传/下载验证后的单个快照（与已列出快照按 snapshotId 合并）。
pub fn record_verified_cloud_snapshot(
    data_dir: &Path,
    snapshot: &CloudSnapshotInfo,
) -> AppResult<()> {
    let _guard = index_guard();
    if SafeSegment::parse(&snapshot.binding_id).is_err()
        || SafeSegment::parse(&snapshot.game_id).is_err()
    {
        return Ok(());
    }
    let mut index = read_cloud_index(data_dir).unwrap_or_else(empty_index);
    index.schema_version = CLOUD_INDEX_SCHEMA_VERSION.to_owned();
    let binding = index
        .bindings
        .entry(snapshot.binding_id.clone())
        .or_default();
    let game = binding
        .games
        .entry(snapshot.game_id.clone())
        .or_insert_with(|| CloudGameIndex {
            game_id: snapshot.game_id.clone(),
            game_name: snapshot.game_name.clone(),
            snapshots: Vec::new(),
            updated_at: now_rfc3339(),
        });
    game.game_name = snapshot.game_name.clone();
    game.snapshots
        .retain(|existing| existing.snapshot_id != snapshot.snapshot_id);
    game.snapshots.push(snapshot.clone());
    sort_newest_first(&mut game.snapshots);
    game.updated_at = now_rfc3339();
    write_cloud_index(data_dir, &index)
}

/// 删除某个绑定的全部云快照索引（断开绑定/凭据失效时使用；不触碰存档）。
pub fn remove_binding_index(data_dir: &Path, binding_id: &str) -> AppResult<()> {
    let _guard = index_guard();
    let mut index = match read_cloud_index(data_dir) {
        Some(index) => index,
        None => return Ok(()),
    };
    if index.bindings.remove(binding_id).is_none() {
        return Ok(());
    }
    write_cloud_index(data_dir, &index)
}

/// 最近一次成功列出/上传的快照摘要缓存（不联网）。
pub fn cached_cloud_snapshots(
    data_dir: &Path,
    game_id: &str,
    binding_id: Option<&str>,
) -> Vec<CloudSnapshotInfo> {
    let bindings = match load_bindings(data_dir) {
        Ok(file) => file,
        Err(_) => return Vec::new(),
    };
    let Some(resolved) = (match binding_id {
        Some(id) => bindings.find(id),
        None => bindings.active(),
    }) else {
        return Vec::new();
    };
    let Some(index) = read_cloud_index(data_dir) else {
        return Vec::new();
    };
    index
        .bindings
        .get(&resolved.binding_id)
        .and_then(|binding| binding.games.get(game_id))
        .map(|game| game.snapshots.clone())
        .unwrap_or_default()
}

/// 供 `summaryFromStored`/`get_bootstrap` 离线使用的云状态：
/// - 没有已验证的 active 绑定（或读取配置损坏/上次检查失败）→ Disconnected；
/// - 有已验证绑定且有该游戏的已缓存完整快照 → Available；
/// - 有已验证绑定且该游戏已成功列出但无完整快照 → NoBackup；
/// - 有已验证绑定但还没有该游戏的索引 → Unknown。
pub fn cached_cloud_state(data_dir: &Path, game_id: &str) -> CloudState {
    let bindings = match load_bindings(data_dir) {
        Ok(file) => file,
        Err(_) => return CloudState::Disconnected,
    };
    let Some(active) = bindings.active() else {
        return CloudState::Disconnected;
    };
    if !active.is_verified() {
        return CloudState::Disconnected;
    }
    let Some(index) = read_cloud_index(data_dir) else {
        return CloudState::Unknown;
    };
    match index
        .bindings
        .get(&active.binding_id)
        .and_then(|binding| binding.games.get(game_id))
    {
        Some(game) if !game.snapshots.is_empty() => CloudState::Available,
        Some(_) => CloudState::NoBackup,
        None => CloudState::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::types::CloudSnapshotSource;
    use crate::models::StorageState;

    fn record(id: &str) -> StorageBindingRecord {
        StorageBindingRecord {
            binding_id: id.to_owned(),
            provider: BINDING_PROVIDER_ID.to_owned(),
            base_url: "http://127.0.0.1:5244/dav".to_owned(),
            test_prefix: "runs".to_owned(),
            label: "本机 OpenList".to_owned(),
            username: "gamehub-t01".to_owned(),
            credential_file: format!("{id}.dpapi"),
            created_at: "2026-12-25T20:00:00+08:00".to_owned(),
            verified_at: Some("2026-12-25T20:00:01+08:00".to_owned()),
            last_checked_at: Some("2026-12-25T20:00:01+08:00".to_owned()),
            last_error: None,
        }
    }

    fn file_with(record: StorageBindingRecord) -> StorageBindingsFile {
        StorageBindingsFile {
            schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
            active_binding_id: Some(record.binding_id.clone()),
            bindings: vec![record],
        }
    }

    fn snapshot(
        binding: &str,
        game: &str,
        snapshot_id: &str,
        created_at: &str,
    ) -> CloudSnapshotInfo {
        CloudSnapshotInfo {
            snapshot_id: snapshot_id.to_owned(),
            game_id: game.to_owned(),
            game_name: "测试游戏".to_owned(),
            parent_id: None,
            created_at: created_at.to_owned(),
            file_count: 1,
            total_bytes: 3,
            archive_size: 100,
            manifest_sha256: "a".repeat(64),
            archive_sha256: "b".repeat(64),
            binding_id: binding.to_owned(),
            source: CloudSnapshotSource::Cloud,
        }
    }

    #[test]
    fn missing_bindings_load_empty_and_status_is_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_bindings(dir.path()).unwrap();
        assert!(loaded.bindings.is_empty());
        assert_eq!(loaded.active_binding_id, None);
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Disconnected);
        assert_eq!(status.provider, None);
        assert_eq!(status.connected_at, None);
        assert!(!bindings_path(dir.path()).exists());
    }

    #[test]
    fn roundtrip_uses_camel_case_and_rotates_previous_valid_backup() {
        let dir = tempfile::tempdir().unwrap();
        let first = file_with(record("binding-first"));
        save_bindings(dir.path(), &first).unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(bindings_path(dir.path())).unwrap()).unwrap();
        assert_eq!(value["schemaVersion"], "1.0");
        assert_eq!(value["activeBindingId"], "binding-first");
        assert_eq!(value["bindings"][0]["provider"], "webdav-loopback");
        assert_eq!(value["bindings"][0]["baseUrl"], "http://127.0.0.1:5244/dav");
        assert_eq!(
            value["bindings"][0]["credentialFile"],
            "binding-first.dpapi"
        );
        assert!(value["bindings"][0].get("password").is_none());

        let mut second_record = record("binding-first");
        second_record.label = "更新后的标签".to_owned();
        let second = file_with(second_record);
        save_bindings(dir.path(), &second).unwrap();
        assert_eq!(load_bindings(dir.path()).unwrap(), second);
        let backup: StorageBindingsFile =
            serde_json::from_slice(&fs::read(bindings_backup_path(dir.path())).unwrap()).unwrap();
        assert_eq!(backup, first);
    }

    #[test]
    fn corrupt_primary_is_read_only_and_never_overwritten_even_with_backup() {
        let dir = tempfile::tempdir().unwrap();
        save_bindings(dir.path(), &file_with(record("binding-first"))).unwrap();
        let mut second_record = record("binding-second");
        second_record.label = "第二版".to_owned();
        save_bindings(dir.path(), &file_with(second_record)).unwrap();
        fs::write(bindings_path(dir.path()), b"{ not json").unwrap();
        let corrupt_bytes = fs::read(bindings_path(dir.path())).unwrap();

        assert_eq!(
            load_bindings(dir.path()).unwrap_err().code,
            "CLOUD_BINDINGS_CORRUPT"
        );
        assert_eq!(
            save_bindings(dir.path(), &file_with(record("binding-third")))
                .unwrap_err()
                .code,
            "CLOUD_BINDINGS_CORRUPT"
        );
        assert_eq!(fs::read(bindings_path(dir.path())).unwrap(), corrupt_bytes);
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Disconnected);
        assert!(status.message.contains("损坏"));
        // 损坏主文件不会自动采用旧备份来声称 connected，也不会删除备份。
        assert!(bindings_backup_path(dir.path()).exists());
    }

    #[test]
    fn missing_primary_with_valid_backup_is_reused_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let first = file_with(record("binding-first"));
        save_bindings(dir.path(), &first).unwrap();
        save_bindings(dir.path(), &file_with(record("binding-first"))).unwrap();
        fs::remove_file(bindings_path(dir.path())).unwrap();
        assert_eq!(load_bindings(dir.path()).unwrap(), first);
        assert!(!bindings_path(dir.path()).exists());
    }

    #[test]
    fn future_schema_is_read_only_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(storage_dir(dir.path())).unwrap();
        let original = br#"{"schemaVersion":"9.0","activeBindingId":null,"bindings":[]}"#;
        fs::write(bindings_path(dir.path()), original).unwrap();
        assert_eq!(
            load_bindings(dir.path()).unwrap_err().code,
            "CLOUD_BINDINGS_NEWER_VERSION"
        );
        assert_eq!(
            save_bindings(dir.path(), &StorageBindingsFile::empty())
                .unwrap_err()
                .code,
            "CLOUD_BINDINGS_NEWER_VERSION"
        );
        assert_eq!(
            fs::read(bindings_path(dir.path())).unwrap(),
            original.to_vec()
        );
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Disconnected);
        assert!(status.message.contains("更新版本"));
    }

    #[test]
    fn traversal_or_invalid_records_make_the_file_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        for mutate in [
            |record: &mut StorageBindingRecord| {
                record.credential_file = "../outside.dpapi".to_owned();
            },
            |record: &mut StorageBindingRecord| {
                record.credential_file = "other.dpapi".to_owned();
            },
            |record: &mut StorageBindingRecord| {
                record.provider = "quark-real".to_owned();
            },
            |record: &mut StorageBindingRecord| {
                record.base_url = "https://127.0.0.1:5244/dav".to_owned();
            },
            |record: &mut StorageBindingRecord| {
                record.base_url = "http://127.0.0.1:5244/dav/../x".to_owned();
            },
            |record: &mut StorageBindingRecord| {
                record.binding_id = "../binding".to_owned();
                record.credential_file = "../binding.dpapi".to_owned();
            },
        ] {
            let mut bad = record("binding-ok");
            mutate(&mut bad);
            let file = StorageBindingsFile {
                schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
                active_binding_id: Some(bad.binding_id.clone()),
                bindings: vec![bad],
            };
            fs::create_dir_all(storage_dir(dir.path())).unwrap();
            fs::write(
                bindings_path(dir.path()),
                serde_json::to_vec(&file).unwrap(),
            )
            .unwrap();
            assert_eq!(
                load_bindings(dir.path()).unwrap_err().code,
                "CLOUD_BINDINGS_CORRUPT"
            );
        }
    }

    #[test]
    fn active_id_must_exist_and_ids_must_be_unique() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = file_with(record("binding-a"));
        file.active_binding_id = Some("binding-missing".to_owned());
        save_bindings(dir.path(), &file).unwrap_err();
        let duplicate = StorageBindingsFile {
            schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
            active_binding_id: Some("binding-a".to_owned()),
            bindings: vec![record("binding-a"), record("binding-a")],
        };
        save_bindings(dir.path(), &duplicate).unwrap_err();
    }

    #[test]
    fn persisted_verified_status_is_connected_but_failed_check_is_error_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        save_bindings(dir.path(), &file_with(record("binding-first"))).unwrap();
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Connected);
        assert_eq!(status.provider.as_deref(), Some(STORAGE_PROVIDER_DISPLAY));
        assert!(status.message.contains("启动时未联网"));
        assert!(status.message.contains("重新检查连接"));
        assert!(status.message.contains("未识别网盘账号"));
        assert_eq!(
            status.connected_at.as_deref(),
            Some("2026-12-25T20:00:01+08:00")
        );
        assert!(active_binding_is_verified(dir.path()));

        let mut failed = record("binding-first");
        failed.last_error = Some("CLOUD_AUTH_REQUIRED: 网盘要求重新授权".to_owned());
        save_bindings(dir.path(), &file_with(failed)).unwrap();
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Error);
        assert_eq!(status.connected_at, None);
        assert!(status.message.contains("启动时未联网"));
        assert!(!active_binding_is_verified(dir.path()));

        let mut unverified = record("binding-first");
        unverified.verified_at = None;
        save_bindings(dir.path(), &file_with(unverified)).unwrap();
        let status = storage_status_from_disk(dir.path());
        assert_eq!(status.state, StorageState::Disconnected);
        assert_eq!(status.connected_at, None);
    }

    #[test]
    fn cloud_index_is_binding_scoped_and_never_marks_unlisted_games_available() {
        let dir = tempfile::tempdir().unwrap();
        save_bindings(dir.path(), &file_with(record("binding-a"))).unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-a"),
            CloudState::Unknown
        );

        record_cloud_snapshots(
            dir.path(),
            "binding-a",
            "game-a",
            Some("测试游戏"),
            vec![snapshot(
                "binding-a",
                "game-a",
                "snap-1",
                "2026-12-25T20:00:00+08:00",
            )],
        )
        .unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-a"),
            CloudState::Available
        );
        assert_eq!(
            cached_cloud_state(dir.path(), "game-other"),
            CloudState::Unknown
        );
        assert_eq!(cached_cloud_snapshots(dir.path(), "game-a", None).len(), 1);

        record_cloud_snapshots(
            dir.path(),
            "binding-a",
            "game-empty",
            Some("空"),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-empty"),
            CloudState::NoBackup
        );

        // 另一绑定（非 active）的快照不会让当前 active 账号的游戏变成 Available。
        record_cloud_snapshots(
            dir.path(),
            "binding-other",
            "game-a",
            Some("测试游戏"),
            vec![snapshot(
                "binding-other",
                "game-a",
                "snap-9",
                "2026-12-25T20:00:00+08:00",
            )],
        )
        .unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-a"),
            CloudState::Available
        );

        // 上传/下载验证的单个快照与已有快照按 snapshotId 合并，新到旧排序。
        record_verified_cloud_snapshot(
            dir.path(),
            &snapshot("binding-a", "game-a", "snap-2", "2026-12-26T20:00:00+08:00"),
        )
        .unwrap();
        let cached = cached_cloud_snapshots(dir.path(), "game-a", None);
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].snapshot_id, "snap-2");

        // 索引损坏只影响缓存推断，不会让游戏被误报 Available，也不会触碰绑定。
        fs::write(cloud_index_path(dir.path()), b"not json").unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-a"),
            CloudState::Unknown
        );
        assert!(load_bindings(dir.path()).is_ok());
    }

    #[test]
    fn cloud_index_survives_without_credentials_and_binding_removal_is_scoped() {
        let dir = tempfile::tempdir().unwrap();
        save_bindings(dir.path(), &file_with(record("binding-a"))).unwrap();
        record_cloud_snapshots(
            dir.path(),
            "binding-a",
            "game-a",
            None,
            vec![snapshot(
                "binding-a",
                "game-a",
                "snap-1",
                "2026-12-25T20:00:00+08:00",
            )],
        )
        .unwrap();
        let text = fs::read_to_string(cloud_index_path(dir.path())).unwrap();
        assert!(!text.to_lowercase().contains("password"));
        assert!(!text.contains(".dpapi"));
        remove_binding_index(dir.path(), "binding-a").unwrap();
        assert_eq!(
            cached_cloud_state(dir.path(), "game-a"),
            CloudState::Unknown
        );
    }
}
