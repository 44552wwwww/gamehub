//! 动作编排：把 `jobs` 的不可变计划 / 受理幂等 / 任务日志与 `saves` 的本地文件操作连接起来。
//!
//! 真正执行的动作：`BACKUP`、`CLOUD_BACKUP`、`RESTORE`、`RESTORE_AND_LAUNCH`、
//! `CLEAR_LOCAL`、`UNDO_CLEAR`。
//!
//! * `BACKUP` 生成的是 `%LOCALAPPDATA%\GameHub\snapshots\{gameId}\{snapshotId}\` 下的
//!   **本地受管快照**（`save.zip` + `manifest.json`），不是云端备份，也不与网盘绑定混淆。
//! * `RESTORE` / `RESTORE_AND_LAUNCH` 从本地快照或已校验的云端缓存恢复；计划阶段先做差异预览并把
//!   staging 解包校验好，`startAction` 后仍由 `saves::restore` 再次校验并比较差异，目标在
//!   预览后发生变化会以 `RESTORE_PLAN_STALE` 拒绝且不写目标。
//! * `CLEAR_LOCAL` 复核预检指纹后用 `clear_scanned` 生成可撤销恢复包（`recovery/{gameId}/ghrec-*`），
//!   成功后把 `library.json` 中的 `saveState` 持久化为 `NEW_GAME`；`UNDO_CLEAR` 用
//!   `options.recoveryId` 恢复并把状态写回 `LOCAL`。
//! * `CLOUD_BACKUP` 冻结打包 -> 流式上传 save.zip + manifest.json -> 新连接完整回读校验
//!   （大小/SHA/清单）并逐文件隔离解包核对 -> 记录已验证云端快照。它**不会删除本地存档**，
//!   成功后 `saveState` 仍保持原样（LOCAL）、本地仍可启动，云端只是新增一份可恢复快照。
//!   失败、校验不符或结果未知时本地文件不动；结果未知的 PUT 只做只读复查，绝不重发。
//! * `OFFLOAD`（上传后删除本地）已彻底移除新执行路径：`planAction`/`acceptAction` 一律返回
//!   `OFFLOAD_REMOVED`，旧持久化计划/任务也不能继续执行；旧任务在 resume/直接执行时安全失败，
//!   不调用删除、不删除云端对象。`SaveState::Offloaded` 与旧云端快照的 list/restore 保留。
//! * `UNINSTALL` 仍返回明确的业务错误，不创建计划/任务、不删除文件、不调用卸载器。
//!
//! 后台线程只持有 `Arc<Mutex<AppService>>` 做短暂的状态写回，文件操作与任务日志都在锁外；
//! 每个副作用前先由 `jobs::JobStore::begin_step` 持久化意图，成功后写结果，落盘失败或
//! 回读失败绝不会把任务标成成功。

use crate::error::{ApiError, AppResult};
use crate::game_delete::{
    DeleteCandidate, DeleteMode, DeletePreview, DeleteScope, OfficialOutcome, ProgramPresence,
};
use crate::jobs::{
    self, AcceptResult, CreatePlanInput, JobAction, JobPlan, JobStore, StepOutcome, StepRecord,
    StepStatus, TaskLogView, TaskOutcome,
};
use crate::models::*;
#[cfg(test)]
use crate::saves::clear::clear_local;
use crate::saves::clear::{clear_scanned, undo_clear, ExclusiveOpenProbe, RecoveryToken};
use crate::saves::codes as save_codes;
use crate::saves::manifest::{
    parse_manifest, SnapshotFile, SnapshotManifest, ARCHIVE_FILE_NAME, MANIFEST_FILE_NAME,
};
use crate::saves::package::{
    create_snapshot, stage_package, verify_package, verify_staged, SnapshotMeta, StagedSnapshot,
};
use crate::saves::restore::{
    execute_restore, inspect_restore_journal, preview_restore, read_restore_journal,
    recover_restore, verify_restore_result, DirectoryStrategy, JournalRecord, RestoreAction,
    RestoreJournalState, RestorePlan, RestoreTarget,
};
use crate::saves::scan::{scan_roots, ScannedSave};
use crate::saves::util::{join_relative_path, sha256_bytes, SaveLimits};
use crate::AppService;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

pub const ERR_CLOUD_NOT_CONNECTED: &str = "CLOUD_NOT_CONNECTED";
pub const ERR_OFFLOAD_REMOVED: &str = "OFFLOAD_REMOVED";
pub const ERR_UNINSTALL_NOT_AUTHORIZED: &str = "UNINSTALL_NOT_AUTHORIZED";
pub const ERR_TASK_CANNOT_CANCEL: &str = "TASK_CANNOT_CANCEL";
pub const ERR_STATE_PERSIST_FAILED: &str = "SAVE_STATE_PERSIST_FAILED";
pub const ERR_LAUNCH_FAILED: &str = "LAUNCH_FAILED";
pub const ERR_SNAPSHOT_NOT_FOUND: &str = "SNAPSHOT_NOT_FOUND";
pub const ERR_SNAPSHOT_REQUIRED: &str = "SNAPSHOT_REQUIRED";
pub const ERR_RECOVERY_NOT_FOUND: &str = "RECOVERY_NOT_FOUND";
pub const ERR_RECOVERY_ALREADY_USED: &str = "RECOVERY_ALREADY_USED";
pub const ERR_RECOVERY_TARGET_CHANGED: &str = "RECOVERY_TARGET_CHANGED";
pub const ERR_RECOVERY_BUNDLE_CORRUPT: &str = "RECOVERY_BUNDLE_CORRUPT";
pub const ERR_RESTORE_PREVIEW_MISSING: &str = "RESTORE_PREVIEW_MISSING";
pub const ERR_RESTORE_PREVIEW_CHANGED: &str = "RESTORE_PREVIEW_CHANGED";

const KIND_BACKUP: &str = "BACKUP_SNAPSHOT";
const KIND_CLEAR: &str = "CLEAR_LOCAL_FILES";
const KIND_RESTORE: &str = "RESTORE_FILES";
const KIND_LAUNCH: &str = "LAUNCH_GAME";
const KIND_UNDO: &str = "UNDO_CLEAR_RESTORE";
const KIND_CLOUD_BACKUP_PACKAGE: &str = "CLOUD_BACKUP_PACKAGE";
const KIND_CLOUD_BACKUP_UPLOAD: &str = "CLOUD_BACKUP_UPLOAD";
const KIND_CLOUD_BACKUP_VERIFY: &str = "CLOUD_BACKUP_VERIFY";
const KIND_DELETE_FILES: &str = "DELETE_GAME_FILES";
const KIND_DELETE_UNINSTALL: &str = "DELETE_GAME_UNINSTALL";
const KIND_DELETE_FINALIZE: &str = "DELETE_GAME_FINALIZE";

const ACTION_SIDECAR: &str = "action.json";

// ---------------------------------------------------------------------------------------
// 契约类型（Rust 侧；TS 镜像见 src/ipc/contracts.ts）
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActionInput {
    pub game_id: String,
    /// 动作字符串（如 `RESTORE_AND_LAUNCH`）；大小写不敏感。
    pub action: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub options: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartActionInput {
    pub plan_id: String,
    pub request_id: String,
    #[serde(default)]
    pub confirmations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StartActionResult {
    pub task: TaskView,
    pub request_id: String,
    pub original_request_id: String,
    pub created: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskIdInput {
    pub task_id: String,
}

/// `planAction` 的返回值：不可变计划 + 预检事实（差异预览 / 选中的本地快照 / 撤销项）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActionView {
    #[serde(flatten)]
    pub plan: JobPlan,
    pub message: String,
    pub restore_preview: Option<RestorePlan>,
    pub snapshot: Option<SnapshotInfo>,
    pub recovery: Option<RecoveryItem>,
    /// DELETE_GAME 的只读候选清单；其他动作恒为 null。
    pub delete_preview: Option<DeletePreview>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub snapshot_id: String,
    pub game_id: String,
    pub game_name: String,
    pub created_at: String,
    pub parent_id: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    /// 固定为 `LOCAL`：这是应用数据目录里的受管本地快照，不是云端快照。
    pub source: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSnapshotsInput {
    pub game_id: String,
    /// 预留给以后网盘绑定；当前网盘未接入，此字段被忽略，只列出本地受管快照。
    #[serde(default)]
    pub binding_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSnapshotsResult {
    pub snapshots: Vec<SnapshotInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecoveryStatus {
    Available,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryItem {
    /// 可撤销恢复令牌（`ghrec-<uuid>`），也就是 `UNDO_CLEAR` 的 `options.recoveryId`。
    pub recovery_id: String,
    pub game_id: String,
    pub task_id: Option<String>,
    pub created_at: String,
    pub total_bytes: u64,
    pub file_count: usize,
    pub status: RecoveryStatus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecoveryItemsInput {
    pub game_id: String,
    #[serde(default)]
    pub include_undone: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecoveryItemsResult {
    pub items: Vec<RecoveryItem>,
}

// ---------------------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------------------

fn api_error(code: &str, message: impl Into<String>, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

fn bad_input(message: impl Into<String>) -> ApiError {
    api_error(jobs::ERR_INVALID_INPUT, message, "FIX_INPUT")
}

fn now_local_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

fn is_safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

fn lock_service(service: &Arc<Mutex<AppService>>) -> AppResult<MutexGuard<'_, AppService>> {
    service.lock().map_err(|_| {
        api_error(
            "BACKEND_UNAVAILABLE",
            "GameHub 本地后端状态异常，请重新启动应用",
            "RESTART_APP",
        )
    })
}

pub(crate) fn task_busy_error(task_id: &str) -> ApiError {
    api_error(
        jobs::ERR_TASK_BUSY,
        "请先处理未完成的任务",
        "WAIT_OR_VIEW_TASK",
    )
    .with_task_id(Some(task_id.to_owned()))
}

fn blocks_action(task: &TaskView, game_id: &str, action: JobAction, options: &Value) -> bool {
    if task.state == TaskState::Finished {
        return false;
    }
    let independent_backup = action == JobAction::CloudBackup
        && options.get("automatic").and_then(Value::as_bool) == Some(true)
        && task.game_id != game_id
        && task.action == JobAction::CloudBackup.as_str()
        && matches!(task.state, TaskState::Checking | TaskState::WaitingUser);
    !independent_backup
}

fn ensure_worker_idle(store: &JobStore) -> AppResult<()> {
    if let Some(active) = store.list_tasks()?.into_iter().find(|task| {
        matches!(
            task.state,
            TaskState::Accepted | TaskState::Running | TaskState::RollingBack
        )
    }) {
        return Err(task_busy_error(&active.task_id));
    }
    Ok(())
}

fn display_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64 / 1024.0;
    let mut index = 0;
    while size >= 1024.0 && index + 1 < units.len() {
        size /= 1024.0;
        index += 1;
    }
    let precision = if size >= 100.0 { 0 } else { 2 };
    format!("{size:.precision$} {}", units[index])
}

fn disabled_action_error(action: JobAction) -> ApiError {
    match action {
        JobAction::Offload => offload_removed_error(),
        JobAction::Uninstall => api_error(
            ERR_UNINSTALL_NOT_AUTHORIZED,
            "真实卸载与残留清理尚未启用且未获得单独授权；没有调用卸载器，也没有删除任何文件。请使用 Windows 卸载入口或只读卸载计划。",
            "OPEN_UNINSTALLER",
        ),
        _ => bad_input("该动作不支持这个操作"),
    }
}

/// `OFFLOAD`（上传后删除本地存档）已整体下线。所有入口共用这个明确的业务错误：
/// 不创建计划/任务、不改动本地或云端任何文件。`next = REPLAN` 指引调用方重新预检
/// `CLOUD_BACKUP`（上传云备份，保留本地）。
fn offload_removed_error() -> ApiError {
    api_error(
        ERR_OFFLOAD_REMOVED,
        "已停用“上传后删除本地存档”。请改用云备份，本地存档会保留。",
        "REPLAN",
    )
}

fn not_configured_error() -> ApiError {
    api_error(
        "SAVE_NOT_CONFIGURED",
        "请先在“编辑游戏”中添加存档位置",
        "EDIT_GAME",
    )
}

/// 本地清空/备份只接受明确具有本地进度的状态；`OFFLOADED`/`MISSING`/`UNKNOWN` 不能被
/// 普通操作悄悄降级为 `LOCAL`。
fn ensure_local_progress_state(save_state: SaveState, operation: &str) -> AppResult<()> {
    match save_state {
        SaveState::Local | SaveState::NewGame => Ok(()),
        SaveState::Offloaded | SaveState::Missing => Err(api_error(
            "SAVE_OFFLOADED",
            format!("本地进度状态为仅云端/缺失，不能直接{operation}；请先恢复或重新核对本地存档"),
            "RESTORE_FROM_CLOUD",
        )),
        SaveState::Unknown => Err(api_error(
            "SAVE_STATE_UNKNOWN",
            format!("本地进度状态尚未核对，不能直接{operation}；请先检查存档位置"),
            "CHECK_PATH",
        )),
        SaveState::NotConfigured => Err(not_configured_error()),
    }
}

fn ensure_only_options(options: &Value, allowed: &[&str]) -> AppResult<()> {
    let Some(map) = options.as_object() else {
        return Err(bad_input("options 必须是 JSON 对象"));
    };
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(bad_input(format!(
                "该动作不接受 options.{key}；不支持任意路径、清理范围或目标目录"
            )));
        }
    }
    Ok(())
}

fn scan_fingerprint(scanned: &ScannedSave) -> String {
    files_fingerprint(scanned.files.iter().map(|file| {
        (
            file.root_id.as_str(),
            file.path.as_str(),
            file.size,
            file.sha256.as_str(),
        )
    }))
}

fn files_fingerprint<'file>(
    files: impl Iterator<Item = (&'file str, &'file str, u64, &'file str)>,
) -> String {
    let mut lines: Vec<String> = files
        .map(|(root, path, size, digest)| format!("{root}/{path}\t{size}\t{digest}"))
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

fn kind_key(kind: RootKind) -> &'static str {
    match kind {
        RootKind::Directory => "DIRECTORY",
        RootKind::File => "FILE",
    }
}

/// 登记根集（rootId + 类型 + 规范化路径）的摘要。受理时用它确认“预检之后没换过存档位置”。
fn roots_digest(roots: &[SaveRoot]) -> String {
    let mut lines: Vec<String> = roots
        .iter()
        .map(|root| {
            format!(
                "{}\t{}\t{}",
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path)
            )
        })
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

/// 快照根目录：`dataDir/snapshots`（仅本地受管快照；不是网盘缓存）。
fn snapshots_root(data_dir: &Path) -> PathBuf {
    data_dir.join("snapshots")
}

fn snapshot_dir(data_dir: &Path, game_id: &str, snapshot_id: &str) -> PathBuf {
    snapshots_root(data_dir).join(game_id).join(snapshot_id)
}

fn previews_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("actions").join("previews")
}

fn staging_dir(data_dir: &Path, preview_id: &str) -> PathBuf {
    data_dir.join("staging").join(preview_id)
}

fn recovery_dir(data_dir: &Path, game_id: &str) -> PathBuf {
    data_dir.join("recovery").join(game_id)
}

fn cloud_backup_task_dir(data_dir: &Path, task_id: &str) -> PathBuf {
    data_dir.join("staging").join("cloud-backup").join(task_id)
}

fn next_step_id(steps: &[StepRecord], base: &str) -> String {
    let prefix = format!("{base}-");
    let count = steps
        .iter()
        .filter(|step| step.step_id == base || step.step_id.starts_with(&prefix))
        .count();
    format!("{base}-{}", count + 1)
}

// ---------------------------------------------------------------------------------------
// 本地快照（listSnapshots / BACKUP 产物）
// ---------------------------------------------------------------------------------------

/// 只做结构检查（清单可解析、字段完整、归档存在且大小相符）；完整 SHA-256 回读在校验
/// 快照与生成恢复计划时执行，避免 `listSnapshots` 对大快照每次全量哈希。
pub(crate) fn read_snapshot_info(
    data_dir: &Path,
    game_id: &str,
    snapshot_id: &str,
) -> Option<SnapshotInfo> {
    if !is_safe_segment(game_id) || !is_safe_segment(snapshot_id) {
        return None;
    }
    let dir = snapshot_dir(data_dir, game_id, snapshot_id);
    let manifest_path = dir.join(MANIFEST_FILE_NAME);
    let metadata = fs::symlink_metadata(&manifest_path).ok()?;
    if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
        return None;
    }
    let bytes = fs::read(&manifest_path).ok()?;
    let limits = SaveLimits::default();
    let manifest = parse_manifest(&bytes, &limits).ok()?;
    if manifest.game_id != game_id || manifest.snapshot_id != snapshot_id {
        return None;
    }
    if manifest.archive.path != ARCHIVE_FILE_NAME {
        return None;
    }
    let archive = dir.join(ARCHIVE_FILE_NAME);
    let archive_meta = fs::symlink_metadata(&archive).ok()?;
    if !archive_meta.is_file() || archive_meta.len() != manifest.archive.size {
        return None;
    }
    Some(SnapshotInfo {
        snapshot_id: manifest.snapshot_id.clone(),
        game_id: manifest.game_id.clone(),
        game_name: manifest.game_name.clone(),
        created_at: manifest.created_at.clone(),
        parent_id: manifest.parent_id.clone(),
        file_count: manifest.file_count(),
        total_bytes: manifest.total_bytes().unwrap_or(0),
        manifest_sha256: sha256_bytes(&bytes),
        archive_sha256: manifest.archive.sha256.clone(),
        source: "LOCAL".to_owned(),
    })
}

fn verify_local_snapshot(
    data_dir: &Path,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<SnapshotInfo> {
    let info = read_snapshot_info(data_dir, game_id, snapshot_id).ok_or_else(|| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本地受管快照 {snapshot_id} 不存在或不完整；本地快照不是云端备份"),
            "REPLAN",
        )
    })?;
    let dir = snapshot_dir(data_dir, game_id, snapshot_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照 {snapshot_id} 的清单: {error}"),
            "REPLAN",
        )
    })?;
    let limits = SaveLimits::default();
    let verified = verify_package(
        &manifest_bytes,
        &dir.join(ARCHIVE_FILE_NAME),
        &info.manifest_sha256,
        &limits,
    )?;
    if verified.archive_sha256 != info.archive_sha256
        || verified.file_count != info.file_count
        || verified.total_bytes != info.total_bytes
    {
        return Err(api_error(
            "SNAPSHOT_INVALID",
            format!("本地快照 {snapshot_id} 的清单与归档校验结果不一致"),
            "REPLAN",
        ));
    }
    Ok(info)
}

/// 列出某游戏本地受管快照（按创建时间倒序）。`bindingId` 当前被忽略：没有可信网盘连接，
/// 这里绝不返回云端快照。
pub fn list_snapshots_for(data_dir: &Path, game_id: &str) -> Vec<SnapshotInfo> {
    if !is_safe_segment(game_id) {
        return Vec::new();
    }
    let root = snapshots_root(data_dir).join(game_id);
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut snapshots: Vec<SnapshotInfo> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            read_snapshot_info(data_dir, game_id, name)
        })
        .collect();
    snapshots.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.snapshot_id.cmp(&left.snapshot_id))
    });
    snapshots
}

pub(crate) fn has_local_snapshots(data_dir: &Path, game_id: &str) -> bool {
    if !is_safe_segment(game_id) {
        return false;
    }
    let root = snapshots_root(data_dir).join(game_id);
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && entry.path().join(MANIFEST_FILE_NAME).is_file()
    })
}

// ---------------------------------------------------------------------------------------
// 可撤销清空恢复项（listRecoveryItems / UNDO_CLEAR）
// ---------------------------------------------------------------------------------------

/// `saves::clear` 写出的 `recovery.json` 的只读镜像（不修改该文件）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryRecordOnDisk {
    #[serde(default)]
    token: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    roots: Vec<RecoveryRootOnDisk>,
    #[serde(default)]
    files: Vec<SnapshotFile>,
    #[serde(default)]
    total_bytes: u64,
    #[serde(default)]
    undone_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryRootOnDisk {
    root_id: String,
    kind: RootKind,
    path: String,
}

/// 动作层写在恢复包里的侧车：把恢复令牌关联到任务，便于重启后核对。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryActionSidecar {
    task_id: String,
    game_id: String,
}

#[derive(Debug, Clone)]
struct RecoveryBundleOnDisk {
    token: String,
    dir: PathBuf,
    record: RecoveryRecordOnDisk,
    sidecar: Option<RecoveryActionSidecar>,
}

fn read_recovery_record(bundle_dir: &Path) -> Option<RecoveryRecordOnDisk> {
    let token = bundle_dir.file_name()?.to_str()?.to_owned();
    let bytes = fs::read(bundle_dir.join("recovery.json")).ok()?;
    let record: RecoveryRecordOnDisk = serde_json::from_slice(&bytes).ok()?;
    if record.token != token || record.created_at.trim().is_empty() {
        return None;
    }
    Some(record)
}

fn read_recovery_sidecar(bundle_dir: &Path) -> Option<RecoveryActionSidecar> {
    let bytes = fs::read(bundle_dir.join(ACTION_SIDECAR)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn scan_recovery_bundles(root: &Path) -> Vec<RecoveryBundleOnDisk> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut bundles: Vec<RecoveryBundleOnDisk> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let dir = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?.to_owned();
            if !name.starts_with("ghrec-") {
                return None;
            }
            let record = read_recovery_record(&dir)?;
            let sidecar = read_recovery_sidecar(&dir);
            Some(RecoveryBundleOnDisk {
                token: name,
                dir,
                record,
                sidecar,
            })
        })
        .collect();
    bundles.sort_by(|left, right| {
        right
            .record
            .created_at
            .cmp(&left.record.created_at)
            .then_with(|| right.token.cmp(&left.token))
    });
    bundles
}

fn recovery_item(game_id: &str, bundle: &RecoveryBundleOnDisk) -> RecoveryItem {
    RecoveryItem {
        recovery_id: bundle.token.clone(),
        game_id: game_id.to_owned(),
        task_id: bundle
            .sidecar
            .as_ref()
            .map(|sidecar| sidecar.task_id.clone()),
        created_at: bundle.record.created_at.clone(),
        total_bytes: bundle.record.total_bytes,
        file_count: bundle.record.files.len(),
        status: if bundle.record.undone_at.is_some() {
            RecoveryStatus::Undone
        } else {
            RecoveryStatus::Available
        },
    }
}

fn find_recovery_bundle(
    data_dir: &Path,
    game_id: &str,
    token: &str,
) -> AppResult<RecoveryBundleOnDisk> {
    if !is_safe_segment(token) {
        return Err(api_error(
            ERR_RECOVERY_NOT_FOUND,
            "恢复标识格式无效",
            "CHECK_RECOVERY",
        ));
    }
    let root = recovery_dir(data_dir, game_id);
    let bundles = scan_recovery_bundles(&root);
    bundles
        .into_iter()
        .find(|b| b.token == token)
        .ok_or_else(|| {
            api_error(
                ERR_RECOVERY_NOT_FOUND,
                format!("没有找到恢复项 {token}（可能已被清理或不属于这款游戏）"),
                "LIST_RECOVERY",
            )
        })
}

fn recovery_already_used() -> ApiError {
    api_error(
        ERR_RECOVERY_ALREADY_USED,
        "这份清空恢复项已经撤销过，不能重复恢复；请重新选择",
        "LIST_RECOVERY",
    )
}

fn recovery_target_changed() -> ApiError {
    api_error(
        ERR_RECOVERY_TARGET_CHANGED,
        "这款游戏的存档位置登记已经变化，不能直接用旧的清空恢复项；请重新登记或重新核对",
        "CHECK_PATH",
    )
}

fn normalize_path_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// 恢复包记录的根必须与当前登记的根集完全一致，避免把旧位置的文件“撤”回未登记处。
fn recovery_roots_match(record: &RecoveryRecordOnDisk, roots: &[SaveRoot]) -> bool {
    let recorded: BTreeSet<(String, &'static str, String)> = record
        .roots
        .iter()
        .map(|root| {
            (
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path),
            )
        })
        .collect();
    let current: BTreeSet<(String, &'static str, String)> = roots
        .iter()
        .map(|root| {
            (
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path),
            )
        })
        .collect();
    !recorded.is_empty() && recorded == current
}

fn recovery_bundle_corrupt(message: impl Into<String>) -> ApiError {
    api_error(ERR_RECOVERY_BUNDLE_CORRUPT, message, "KEEP_LOCAL")
}

/// 核对恢复包内每个备份文件仍在、大小与 SHA-256 与 `recovery.json` 一致。
fn verify_recovery_bundle_files(bundle: &RecoveryBundleOnDisk) -> AppResult<()> {
    let files_root = bundle.dir.join("files");
    for file in &bundle.record.files {
        if !crate::saves::util::is_valid_root_id(&file.root_id)
            || !crate::saves::util::is_safe_relative_path(&file.path)
        {
            return Err(recovery_bundle_corrupt("恢复包中的文件条目路径不合法"));
        }
        let backup = join_relative_path(&files_root.join(&file.root_id), &file.path);
        let metadata = fs::symlink_metadata(&backup).map_err(|_| {
            recovery_bundle_corrupt(format!("恢复包缺少备份文件 {}/{}", file.root_id, file.path))
        })?;
        if crate::saves::util::is_link_like(&metadata) || !metadata.is_file() {
            return Err(recovery_bundle_corrupt(format!(
                "恢复包里的备份不是普通文件 {}/{}",
                file.root_id, file.path
            )));
        }
        let (size, sha) = crate::saves::util::hash_file(&backup).map_err(|error| {
            recovery_bundle_corrupt(format!("无法读取恢复包备份: {}", error.message))
        })?;
        if size != file.size || sha != file.sha256 {
            return Err(recovery_bundle_corrupt(format!(
                "恢复包备份指纹与记录不一致 {}/{}",
                file.root_id, file.path
            )));
        }
    }
    Ok(())
}

fn write_recovery_sidecar(bundle_dir: &Path, task_id: &str, game_id: &str) -> std::io::Result<()> {
    let sidecar = RecoveryActionSidecar {
        task_id: task_id.to_owned(),
        game_id: game_id.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&sidecar)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    fs::write(bundle_dir.join(ACTION_SIDECAR), bytes)
}

pub(crate) fn has_available_recovery(data_dir: &Path, game_id: &str) -> bool {
    if !is_safe_segment(game_id) {
        return false;
    }
    scan_recovery_bundles(&recovery_dir(data_dir, game_id))
        .iter()
        .any(|bundle| bundle.record.undone_at.is_none() && !bundle.record.files.is_empty())
}

// ---------------------------------------------------------------------------------------
// 差异预览与 staging（RESTORE / RESTORE_AND_LAUNCH）
// ---------------------------------------------------------------------------------------

fn preview_error(message: impl Into<String>) -> ApiError {
    api_error(ERR_RESTORE_PREVIEW_MISSING, message, "REPLAN")
}

/// 生成 staging 解包和差异预览。只读目标存档，只写应用数据目录里的 staging/preview。
fn prepare_restore(
    data_dir: &Path,
    stored: &StoredGame,
    snapshot_id: &str,
) -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
    let info = verify_local_snapshot(data_dir, &stored.game_id, snapshot_id)?;
    let dir = snapshot_dir(data_dir, &stored.game_id, snapshot_id);
    let limits = SaveLimits::default();
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照清单: {error}"),
            "REPLAN",
        )
    })?;
    let preview_id = Uuid::new_v4().to_string();
    let staging = staging_dir(data_dir, &preview_id);
    let result = (|| -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
        let staged = stage_package(
            &manifest_bytes,
            &dir.join(ARCHIVE_FILE_NAME),
            &info.manifest_sha256,
            &staging,
            &limits,
        )?;
        let targets: Vec<RestoreTarget> = stored
            .roots
            .iter()
            .map(|root| {
                RestoreTarget::new(&root.root_id, PathBuf::from(&root.path))
                    .with_directory_strategy(DirectoryStrategy::Merge)
            })
            .collect();
        // 目录根统一用 MERGE：只替换快照中登记的文件，不删除根内其它文件（更保守）。
        let preview = preview_restore(&staged, &targets, DirectoryStrategy::Merge)?;
        let previews = previews_dir(data_dir);
        fs::create_dir_all(&previews).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        let bytes = serde_json::to_vec(&preview).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法序列化恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        fs::write(previews.join(format!("{preview_id}.json")), &bytes).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        Ok((preview_id.clone(), sha256_bytes(&bytes), preview, info))
    })();
    if result.is_err() {
        cleanup_preview(data_dir, &preview_id);
    }
    result
}

fn cleanup_preview(data_dir: &Path, preview_id: &str) {
    if !is_safe_segment(preview_id) {
        return;
    }
    let _ = fs::remove_dir_all(staging_dir(data_dir, preview_id));
    let _ = fs::remove_file(previews_dir(data_dir).join(format!("{preview_id}.json")));
    let _ = fs::remove_file(previews_dir(data_dir).join(format!("{preview_id}.manifest.json")));
}

fn load_restore_preview(
    data_dir: &Path,
    preview_id: &str,
    expected_digest: &str,
) -> AppResult<RestorePlan> {
    if !is_safe_segment(preview_id) {
        return Err(preview_error("恢复预览标识无效，请重新预检"));
    }
    let bytes = fs::read(previews_dir(data_dir).join(format!("{preview_id}.json")))
        .map_err(|_| preview_error("恢复差异预览已不存在（可能已过期或被清理），请重新预检"))?;
    if sha256_bytes(&bytes) != expected_digest {
        return Err(api_error(
            ERR_RESTORE_PREVIEW_CHANGED,
            "恢复差异预览与计划登记的摘要不一致，请重新预检",
            "REPLAN",
        ));
    }
    let preview: RestorePlan = serde_json::from_slice(&bytes)
        .map_err(|_| preview_error("恢复差异预览内容已损坏，请重新预检"))?;
    Ok(preview)
}

/// 用原始本地快照重新建立 staging，并确认在同一个计划/预览下目标未变化。
/// 正常路径下 staging 是 planAction 生成并持续存在的；只有 staging 被清理时才会重新解包。
fn ensure_staged_snapshot(
    data_dir: &Path,
    game_id: &str,
    preview_id: &str,
    preview: &RestorePlan,
) -> AppResult<StagedSnapshot> {
    let limits = SaveLimits::default();
    let snapshot_dir = snapshot_dir(data_dir, game_id, &preview.snapshot_id);
    let manifest_path = snapshot_dir.join(MANIFEST_FILE_NAME);
    let manifest_bytes = fs::read(&manifest_path).map_err(|_| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本地快照 {} 的清单已不存在，无法恢复", preview.snapshot_id),
            "REPLAN",
        )
    })?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    if manifest_sha256 != preview.manifest_sha256 {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "本地快照在预检后发生变化（清单摘要不同），请重新预检",
            "REPLAN",
        ));
    }
    let staging = staging_dir(data_dir, preview_id);
    if !staging.exists() {
        let archive = snapshot_dir.join(ARCHIVE_FILE_NAME);
        verify_package(&manifest_bytes, &archive, &manifest_sha256, &limits)?;
        stage_package(
            &manifest_bytes,
            &archive,
            &manifest_sha256,
            &staging,
            &limits,
        )?;
    }
    let manifest = parse_manifest(&manifest_bytes, &limits)?;
    let staged = StagedSnapshot {
        manifest_json: manifest_bytes,
        manifest_sha256,
        archive_sha256: manifest.archive.sha256.clone(),
        manifest,
        staging_dir: staging,
        limits,
    };
    verify_staged(&staged)?;
    let fresh = preview_restore(&staged, &preview.targets, preview.default_strategy)?;
    if fresh != *preview {
        return Err(api_error(
            save_codes::RESTORE_PLAN_STALE,
            "预览后本地存档发生了变化，请重新生成差异预览后再恢复",
            "REPLAN",
        ));
    }
    Ok(staged)
}

fn preview_manifest_path(data_dir: &Path, preview_id: &str) -> PathBuf {
    previews_dir(data_dir).join(format!("{preview_id}.manifest.json"))
}

fn verified_cloud_to_info(verified: &crate::cloud::VerifiedCloudSnapshot) -> SnapshotInfo {
    SnapshotInfo {
        snapshot_id: verified.snapshot_id.clone(),
        game_id: verified.game_id.clone(),
        game_name: verified.manifest.game_name.clone(),
        created_at: verified.manifest.created_at.clone(),
        parent_id: verified.manifest.parent_id.clone(),
        file_count: verified.file_count,
        total_bytes: verified.total_bytes,
        manifest_sha256: verified.manifest_sha256.clone(),
        archive_sha256: verified.archive_sha256.clone(),
        source: "CLOUD".to_owned(),
    }
}

/// Download, independently verify and stage a cloud snapshot entirely inside app data, then
/// compute a read-only diff against locally registered roots. Never writes game files.
fn prepare_cloud_restore(
    data_dir: &Path,
    stored: &StoredGame,
    binding_id: &str,
    snapshot_id: &str,
) -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
    let verified = crate::cloud::download_cloud_snapshot_to_cache(
        data_dir,
        Some(binding_id),
        &stored.game_id,
        snapshot_id,
    )?;
    let info = verified_cloud_to_info(&verified);
    let limits = SaveLimits::default();
    let preview_id = Uuid::new_v4().to_string();
    let staging = staging_dir(data_dir, &preview_id);
    let result = (|| -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
        let staged = stage_package(
            &verified.manifest_bytes,
            &verified.archive_path,
            &verified.manifest_sha256,
            &staging,
            &limits,
        )?;
        if staged.manifest.game_id != stored.game_id {
            return Err(api_error(
                "CLOUD_SNAPSHOT_GAME_MISMATCH",
                "云端快照归属的游戏与本机登记不一致，拒绝恢复",
                "REPLAN",
            ));
        }
        let targets: Vec<RestoreTarget> = stored
            .roots
            .iter()
            .map(|root| {
                RestoreTarget::new(&root.root_id, PathBuf::from(&root.path))
                    .with_directory_strategy(DirectoryStrategy::Merge)
            })
            .collect();
        let preview = preview_restore(&staged, &targets, DirectoryStrategy::Merge)?;
        let previews = previews_dir(data_dir);
        fs::create_dir_all(&previews).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        let bytes = serde_json::to_vec(&preview).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法序列化恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        fs::write(previews.join(format!("{preview_id}.json")), &bytes).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        // The exact verified manifest is kept beside the preview so crash-recovery final
        // fact verification does not trust a mutable cloud cache or a local snapshot.
        fs::write(
            preview_manifest_path(data_dir, &preview_id),
            &verified.manifest_bytes,
        )
        .map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法保存恢复校验用清单: {error}"),
                "CHECK_DISK",
            )
        })?;
        Ok((preview_id.clone(), sha256_bytes(&bytes), preview, info))
    })();
    if result.is_err() {
        cleanup_preview(data_dir, &preview_id);
    }
    result
}

fn plan_cloud_restore_action(
    data_dir: &Path,
    store: &JobStore,
    stored: &StoredGame,
    action: JobAction,
    binding_id: &str,
    snapshot_id: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<PlanActionView> {
    if !matches!(action, JobAction::Restore | JobAction::RestoreAndLaunch) {
        return Err(bad_input("云端恢复只支持 RESTORE 或 RESTORE_AND_LAUNCH"));
    }
    let snapshot_id = snapshot_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            api_error(
                ERR_SNAPSHOT_REQUIRED,
                "从云端快照恢复需要先选择一个 snapshotId",
                "CHOOSE_SNAPSHOT",
            )
        })?
        .to_owned();
    if action == JobAction::RestoreAndLaunch
        && crate::path_policy::canonical_program(Path::new(&stored.program_path)).is_err()
    {
        return Err(api_error(
            "GAME_MISSING",
            "找不到游戏程序，请重新关联或选择仅恢复存档",
            "RELINK_PROGRAM",
        ));
    }
    let (preview_id, digest, preview, info) =
        prepare_cloud_restore(data_dir, stored, binding_id, &snapshot_id)?;
    let mut plan_input = CreatePlanInput::new(&stored.game_id, action);
    plan_input.binding_id = Some(binding_id.to_owned());
    plan_input.snapshot_id = Some(snapshot_id.clone());
    plan_input.options = json!({
        "previewId": preview_id,
        "previewDigest": digest,
        "cloudBindingId": binding_id,
        "cloudSnapshotId": snapshot_id,
        "cloudManifestSha256": info.manifest_sha256,
        "cloudArchiveSha256": info.archive_sha256,
    });
    plan_input.required_confirmations = vec!["REPLACE_LOCAL".to_owned()];
    plan_input.target_fingerprint = Some(digest);
    match store.create_plan(plan_input, now) {
        Ok(plan) => Ok(PlanActionView {
            plan,
            message: "云端备份已通过校验。".to_owned(),
            restore_preview: Some(preview),
            snapshot: Some(info),
            recovery: None,
            delete_preview: None,
        }),
        Err(error) => {
            cleanup_preview(data_dir, &preview_id);
            Err(error)
        }
    }
}

/// 执行和恢复任务只使用预检绑定的归档，重新校验清单、归档和目标差异。
fn ensure_staged_cloud_snapshot(
    data_dir: &Path,
    game_id: &str,
    preview_id: &str,
    preview: &RestorePlan,
    binding_id: &str,
    snapshot_id: &str,
) -> AppResult<StagedSnapshot> {
    let binding = crate::cloud::require_operational_binding(data_dir, None)?;
    if binding.binding_id != binding_id
        || !is_safe_segment(game_id)
        || !is_safe_segment(snapshot_id)
    {
        return Err(preview_error("网盘绑定或快照标识已变化，请重新预检"));
    }
    let manifest_bytes = fs::read(preview_manifest_path(data_dir, preview_id))
        .map_err(|_| preview_error("云端恢复清单不可用，请重新预检"))?;
    let limits = SaveLimits::default();
    let manifest = parse_manifest(&manifest_bytes, &limits)?;
    if sha256_bytes(&manifest_bytes) != preview.manifest_sha256
        || manifest.game_id != game_id
        || manifest.snapshot_id != snapshot_id
        || manifest.snapshot_id != preview.snapshot_id
    {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "云端快照在预检后发生变化（清单摘要或归属不同），请重新预检",
            "REPLAN",
        ));
    }
    let archive = crate::cloud::cloud_cache_root(data_dir)
        .join(&binding.binding_id)
        .join(game_id)
        .join(snapshot_id)
        .join(ARCHIVE_FILE_NAME);
    let staging = staging_dir(data_dir, preview_id);
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|error| {
            api_error(
                "RESTORE_STAGING_IO",
                format!("无法重建恢复 staging 目录: {error}"),
                "CHECK_DISK",
            )
        })?;
    }
    let staged = stage_package(
        &manifest_bytes,
        &archive,
        &preview.manifest_sha256,
        &staging,
        &limits,
    )
    .map_err(|_| preview_error("云端缓存不可用或校验失败，请重新预检"))?;
    let fresh = preview_restore(&staged, &preview.targets, preview.default_strategy)?;
    if fresh != *preview {
        return Err(api_error(
            save_codes::RESTORE_PLAN_STALE,
            "预览后本地存档发生了变化，请重新生成差异预览后再恢复",
            "REPLAN",
        ));
    }
    Ok(staged)
}

// ---------------------------------------------------------------------------------------
// 计划预检：AppService::plan_action
// ---------------------------------------------------------------------------------------

impl AppService {
    pub fn plan_action(&mut self, input: PlanActionInput) -> AppResult<PlanActionView> {
        self.prepare_plan(input)?.run()
    }

    pub(crate) fn prepare_plan(&mut self, input: PlanActionInput) -> AppResult<ActionPreflight> {
        let action = JobAction::parse(&input.action)?;
        // OFFLOAD 已下线：无论是否有网盘连接、本地状态如何，都直接给出业务错误。
        // 这里早于任何读取/写入/占用检查，保证不创建计划、不改动任务或文件。
        if action == JobAction::Offload {
            return Err(offload_removed_error());
        }
        self.reap_processes();
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        if game_id.is_empty() {
            return Err(bad_input("gameId 不能为空"));
        }
        let stored = self.stored_game(&game_id)?;
        let options = input.options.clone().unwrap_or_else(|| json!({}));
        if !options.is_object() {
            return Err(bad_input("options 必须是 JSON 对象"));
        }

        // UNINSTALL 仍需单独授权；CLOUD_BACKUP 在下面只有真实绑定通过只读探针后才可规划。
        if action == JobAction::Uninstall {
            return Err(disabled_action_error(action));
        }
        if action == JobAction::DeleteGame && stored.save_state == SaveState::Unknown {
            return Err(api_error(
                "SAVE_STATE_UNKNOWN",
                "本地进度状态为 UNKNOWN，无法确认删除范围；请先检查存档位置，再重新预检删除游戏",
                "CHECK_PATH",
            ));
        }
        self.ensure_action_process_available(&game_id)?;
        let store = self.job_store()?;
        if let Some(active) = store
            .list_tasks()?
            .into_iter()
            .find(|task| blocks_action(task, &game_id, action, &options))
        {
            return Err(task_busy_error(&active.task_id));
        }
        let others = if action == JobAction::DeleteGame {
            self.all_stored_games()
                .into_iter()
                .filter(|game| game.game_id != game_id)
                .collect()
        } else {
            Vec::new()
        };
        Ok(ActionPreflight {
            data_dir: self.data_dir.clone(),
            store,
            stored,
            others,
            input,
            options,
            action,
        })
    }
}

// Snapshotted under the service lock. Slow hashing/downloads do not block process
// heartbeats. accept_action rechecks the process, job exclusivity and target freshness.
pub(crate) struct ActionPreflight {
    data_dir: PathBuf,
    store: Arc<JobStore>,
    stored: StoredGame,
    others: Vec<StoredGame>,
    input: PlanActionInput,
    options: Value,
    action: JobAction,
}
impl ActionPreflight {
    pub(crate) fn run(self) -> AppResult<PlanActionView> {
        let Self {
            store,
            stored,
            others,
            input,
            options,
            action,
            ..
        } = self;
        let game_id = stored.game_id.clone();
        let now = Utc::now();

        match action {
            JobAction::Backup => {
                ensure_only_options(&options, &[])?;
                ensure_local_progress_state(stored.save_state, "备份本地存档")?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                let snapshot_id = format!("snap-{}", Uuid::new_v4());
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({
                    "snapshotId": snapshot_id,
                    "localOnly": true,
                    "rootsDigest": roots_digest(&stored.roots),
                });
                plan_input.target_fingerprint = Some(scan_fingerprint(&scanned));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将 {} 个文件（{}）备份到本机，不上传网盘。",
                        scanned.files.len(),
                        display_size(scanned.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }
            JobAction::Restore | JobAction::RestoreAndLaunch => {
                ensure_only_options(&options, &[])?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let binding_id = input
                    .binding_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                if let Some(binding_id) = binding_id {
                    return plan_cloud_restore_action(
                        &self.data_dir,
                        &store,
                        &stored,
                        action,
                        &binding_id,
                        input.snapshot_id.as_deref(),
                        now,
                    );
                }
                let snapshot_id = input
                    .snapshot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        api_error(
                            ERR_SNAPSHOT_REQUIRED,
                            "从本地快照恢复需要先选择一个 snapshotId",
                            "CHOOSE_SNAPSHOT",
                        )
                    })?
                    .to_owned();
                if action == JobAction::RestoreAndLaunch
                    && crate::path_policy::canonical_program(Path::new(&stored.program_path))
                        .is_err()
                {
                    return Err(api_error(
                        "GAME_MISSING",
                        "找不到游戏程序，请重新关联或选择仅恢复存档",
                        "RELINK_PROGRAM",
                    ));
                }
                let (preview_id, digest, preview, info) =
                    prepare_restore(&self.data_dir, &stored, &snapshot_id)?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.snapshot_id = Some(snapshot_id);
                plan_input.options = json!({ "previewId": preview_id, "previewDigest": digest });
                plan_input.required_confirmations = vec!["REPLACE_LOCAL".to_owned()];
                plan_input.target_fingerprint = Some(digest);
                match store.create_plan(plan_input, now) {
                    Ok(plan) => Ok(PlanActionView {
                        plan,
                        message: "请核对本地文件变化。".to_owned(),
                        restore_preview: Some(preview),
                        snapshot: Some(info),
                        recovery: None,
                        delete_preview: None,
                    }),
                    Err(error) => {
                        cleanup_preview(&self.data_dir, &preview_id);
                        Err(error)
                    }
                }
            }
            JobAction::ClearLocal => {
                ensure_only_options(&options, &[])?;
                ensure_local_progress_state(stored.save_state, "清空本地存档")?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({ "rootsDigest": roots_digest(&stored.roots) });
                plan_input.required_confirmations = vec!["CLEAR_LOCAL".to_owned()];
                plan_input.target_fingerprint = Some(scan_fingerprint(&scanned));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将清空 {} 个文件（{}）。清空前会在本机保存并校验副本，可撤销。",
                        scanned.files.len(),
                        display_size(scanned.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }
            JobAction::UndoClear => {
                ensure_only_options(&options, &["recoveryId"])?;
                let recovery_id = options
                    .get("recoveryId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        api_error(
                            "RECOVERY_ID_REQUIRED",
                            "撤销清空需要提供 options.recoveryId（来自 listRecoveryItems）",
                            "LIST_RECOVERY",
                        )
                    })?
                    .to_owned();
                ensure_local_progress_state(stored.save_state, "撤销清空")?;
                let token = RecoveryToken::parse(&recovery_id)?;
                let bundle = find_recovery_bundle(&self.data_dir, &game_id, token.as_str())?;
                if bundle.record.undone_at.is_some() {
                    return Err(recovery_already_used());
                }
                if !recovery_roots_match(&bundle.record, &stored.roots) {
                    return Err(recovery_target_changed());
                }
                verify_recovery_bundle_files(&bundle)?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({ "recoveryId": token.as_str() });
                plan_input.target_fingerprint = Some(sha256_bytes(token.as_str().as_bytes()));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: "将本地存档还原到清空前的状态。".to_owned(),
                    restore_preview: None,
                    snapshot: None,
                    recovery: Some(recovery_item(&game_id, &bundle)),
                    delete_preview: None,
                })
            }
            JobAction::CloudBackup => {
                ensure_only_options(&options, &["automatic", "localSnapshotId"])?;
                let automatic = match options.get("automatic") {
                    Some(Value::Bool(value)) => *value,
                    None => false,
                    _ => return Err(bad_input("automatic 必须是布尔值")),
                };
                let local_snapshot_id = match options.get("localSnapshotId") {
                    Some(Value::String(value)) if !value.trim().is_empty() => {
                        Some(value.trim().to_owned())
                    }
                    Some(Value::String(_)) => return Err(bad_input("localSnapshotId 不能为空")),
                    Some(Value::Null) | None => None,
                    Some(_) => return Err(bad_input("localSnapshotId 必须是字符串")),
                };
                if automatic && !crate::auto_backup::get_setting(&self.data_dir, &game_id)?.enabled
                {
                    return Err(bad_input("已关闭退出自动云备份"));
                }
                if input
                    .snapshot_id
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                {
                    return Err(bad_input(
                        "CLOUD_BACKUP 的 snapshotId 由后端生成，不能在预检时指定已有快照",
                    ));
                }
                ensure_local_progress_state(stored.save_state, "上传云备份")?;
                let binding = crate::cloud::require_operational_binding(
                    &self.data_dir,
                    input.binding_id.as_deref(),
                )?;
                let local_snapshot = local_snapshot_id
                    .as_deref()
                    .map(|id| verify_local_snapshot(&self.data_dir, &game_id, id))
                    .transpose()?;
                let scanned = if local_snapshot.is_none() {
                    if stored.roots.is_empty() {
                        return Err(not_configured_error());
                    }
                    let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                    if scanned.files.is_empty() {
                        return Err(api_error(
                            save_codes::SAVE_EMPTY,
                            "当前登记存档没有文件，无法上传云备份",
                            "CHECK_PATH",
                        ));
                    }
                    Some(scanned)
                } else {
                    None
                };
                let source = if automatic { "auto" } else { "manual" };
                let snapshot_id = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.snapshot_id.clone())
                    .unwrap_or_else(|| format!("snap-{source}-{}", Uuid::new_v4()));
                let file_count = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.file_count)
                    .or_else(|| scanned.as_ref().map(|scanned| scanned.files.len()))
                    .unwrap_or(0);
                let total_bytes = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.total_bytes)
                    .or_else(|| scanned.as_ref().map(|scanned| scanned.total_bytes))
                    .unwrap_or(0);
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.binding_id = Some(binding.binding_id.clone());
                plan_input.snapshot_id = Some(snapshot_id.clone());
                let mut plan_options = json!({
                    "snapshotId": snapshot_id,
                    "bindingId": binding.binding_id,
                    "localOnly": false,
                    "automatic": automatic,
                });
                if let Some(local_snapshot) = &local_snapshot {
                    plan_options["localSnapshotId"] = json!(local_snapshot.snapshot_id);
                } else {
                    plan_options["rootsDigest"] = json!(roots_digest(&stored.roots));
                }
                plan_input.options = plan_options;
                // 上传云备份保留本地，不属于危险操作，无需额外确认项。
                plan_input.required_confirmations = Vec::new();
                plan_input.target_fingerprint =
                    Some(if let Some(local_snapshot) = &local_snapshot {
                        local_snapshot.manifest_sha256.clone()
                    } else {
                        scan_fingerprint(scanned.as_ref().expect("root scan exists"))
                    });
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将 {} 个文件（{}）上传至「{}」并校验，保留本地存档。",
                        file_count,
                        display_size(total_bytes),
                        binding.label
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }

            JobAction::DeleteGame => {
                let cloud_count =
                    crate::game_delete::cached_cloud_backup_count(&self.data_dir, &game_id);
                let material = crate::game_delete::build_delete_plan(
                    &self.data_dir,
                    &stored,
                    &others,
                    &options,
                    cloud_count,
                )?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = material.plan_options;
                plan_input.required_confirmations = material.required_confirmations.clone();
                plan_input.target_fingerprint = Some(material.target_fingerprint.clone());
                let preview = material.preview.clone();
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "涉及 {} 个文件（{}），保留云端备份、本地快照和清空前副本。",
                        preview.total_files,
                        display_size(preview.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: Some(preview),
                })
            }
            JobAction::Offload => Err(offload_removed_error()),
            JobAction::Uninstall => Err(disabled_action_error(action)),
        }
    }
}

impl AppService {
    /// 受理 startAction：先做受控动作与互斥检查，再由 `JobStore::accept` 原子地校验
    /// 计划有效期、确认项、幂等键并持久化任务目录 + 索引。这里不做任何文件副作用。
    pub fn accept_action(&mut self, input: StartActionInput) -> AppResult<AcceptResult> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let plan = store.get_plan(&input.plan_id)?;
        // 旧 OFFLOAD 计划（包括已持久化在 jobs/plans 里的）永远不能再被受理。
        if plan.action == JobAction::Offload {
            return Err(offload_removed_error());
        }
        if plan.action == JobAction::Uninstall {
            return Err(disabled_action_error(plan.action));
        }
        let request_exists = store.get_request(&input.request_id).is_ok();
        if !request_exists {
            if let Some(active) = store
                .list_tasks()?
                .into_iter()
                .find(|task| blocks_action(task, &plan.game_id, plan.action, &plan.options))
            {
                return Err(task_busy_error(&active.task_id));
            }
            let _stored = self.stored_game(&plan.game_id)?;
            self.ensure_action_process_available(&plan.game_id)?;
            self.validate_plan_freshness(&plan)?;
        }
        store.accept(
            &input.plan_id,
            &input.request_id,
            &input.confirmations,
            Utc::now(),
        )
    }

    /// 受理前的目标新鲜度检查：预检后若登记或目标已变化，计划必须重新生成，不能被消费。
    /// 已过期的计划留给 `JobStore::accept` 返回权威的 `PLAN_EXPIRED`。
    fn validate_plan_freshness(&self, plan: &JobPlan) -> AppResult<()> {
        if Utc::now() >= plan.expires_at {
            return Ok(());
        }
        let stored = self.stored_game(&plan.game_id)?;
        let changed = || {
            api_error(
                "PLAN_TARGET_CHANGED",
                "预检之后游戏登记或目标发生了变化，请重新预检并确认",
                "REPLAN",
            )
        };
        match plan.action {
            JobAction::CloudBackup
                if plan
                    .options
                    .get("localSnapshotId")
                    .and_then(Value::as_str)
                    .is_some() =>
            {
                let local_snapshot_id = plan
                    .options
                    .get("localSnapshotId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                verify_local_snapshot(&self.data_dir, &plan.game_id, local_snapshot_id)
                    .map_err(|_| changed())?;
                let binding_id = plan
                    .binding_id
                    .as_deref()
                    .or_else(|| plan.options.get("bindingId").and_then(Value::as_str))
                    .ok_or_else(changed)?;
                let binding =
                    crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                        .map_err(|_| changed())?;
                if plan.options.get("automatic").and_then(Value::as_bool) == Some(true)
                    && (!crate::auto_backup::get_setting(&self.data_dir, &plan.game_id)?.enabled
                        || crate::cloud::require_operational_binding(&self.data_dir, None)?
                            .binding_id
                            != binding_id)
                {
                    return Err(changed());
                }
                if binding.binding_id != binding_id {
                    return Err(changed());
                }
            }
            JobAction::Backup | JobAction::ClearLocal | JobAction::CloudBackup => {
                let expected = plan
                    .options
                    .get("rootsDigest")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                if expected != roots_digest(&stored.roots) {
                    return Err(changed());
                }
                if plan.action == JobAction::CloudBackup {
                    let binding_id = plan
                        .binding_id
                        .as_deref()
                        .or_else(|| plan.options.get("bindingId").and_then(Value::as_str))
                        .ok_or_else(changed)?;
                    let binding =
                        crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                            .map_err(|_| changed())?;
                    if plan.options.get("automatic").and_then(Value::as_bool) == Some(true)
                        && (!crate::auto_backup::get_setting(&self.data_dir, &plan.game_id)?
                            .enabled
                            || crate::cloud::require_operational_binding(&self.data_dir, None)?
                                .binding_id
                                != binding_id)
                    {
                        return Err(changed());
                    }
                    if binding.binding_id != binding_id {
                        return Err(changed());
                    }
                }
            }
            JobAction::Offload => return Err(offload_removed_error()),
            JobAction::Restore | JobAction::RestoreAndLaunch => {
                let preview_id = plan
                    .options
                    .get("previewId")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                let digest = plan
                    .options
                    .get("previewDigest")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                let preview = load_restore_preview(&self.data_dir, preview_id, digest)?;
                let preview_targets: BTreeSet<(String, String)> = preview
                    .targets
                    .iter()
                    .map(|target| {
                        (
                            target.root_id.to_lowercase(),
                            normalize_path_key(&target.path.to_string_lossy()),
                        )
                    })
                    .collect();
                let current: BTreeSet<(String, String)> = stored
                    .roots
                    .iter()
                    .map(|root| (root.root_id.to_lowercase(), normalize_path_key(&root.path)))
                    .collect();
                if preview_targets != current {
                    return Err(changed());
                }
                if let Some(binding_id) = plan.options.get("cloudBindingId").and_then(Value::as_str)
                {
                    crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                        .map_err(|_| changed())?;
                }
                if plan.action == JobAction::RestoreAndLaunch
                    && crate::path_policy::canonical_program(Path::new(&stored.program_path))
                        .is_err()
                {
                    return Err(api_error(
                        "GAME_MISSING",
                        "游戏程序已不可用，请重新关联或选择仅恢复存档",
                        "RELINK_PROGRAM",
                    ));
                }
            }
            JobAction::UndoClear => {
                let recovery_id = plan
                    .options
                    .get("recoveryId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let bundle = find_recovery_bundle(&self.data_dir, &plan.game_id, recovery_id)
                    .map_err(|_| changed())?;
                if bundle.record.undone_at.is_some()
                    || !recovery_roots_match(&bundle.record, &stored.roots)
                {
                    return Err(changed());
                }
            }
            JobAction::DeleteGame => {
                let others: Vec<StoredGame> = self
                    .all_stored_games()
                    .into_iter()
                    .filter(|game| game.game_id != plan.game_id)
                    .collect();
                crate::game_delete::verify_delete_plan(
                    &self.data_dir,
                    &stored,
                    &others,
                    &plan.options,
                )?;
            }
            JobAction::Uninstall => {}
        }
        Ok(())
    }

    /// `resumeTask` 的前置检查：只有保守状态（重启后的 CHECKING / WAITING_USER）可恢复核对。
    pub fn prepare_resume(&mut self, input: &TaskIdInput) -> AppResult<TaskView> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let log = store.get_task_log(&input.task_id)?;
        match log.task.state {
            TaskState::Checking | TaskState::WaitingUser => {
                ensure_worker_idle(&store)?;
                Ok(log.task)
            }
            TaskState::Finished => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务已经结束，无需恢复核对",
                "REFRESH",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::Accepted | TaskState::Running => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务仍在执行中，无需恢复核对；请等待任务事件",
                "WAIT_OR_VIEW_TASK",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::RollingBack => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务正在回滚，请等待回滚结果，不要同时执行恢复核对",
                "WAIT_OR_VIEW_TASK",
            )
            .with_task_id(Some(input.task_id.clone()))),
        }
    }

    /// 安全取消：只允许没有任何步骤记录的 CHECKING 任务（重启后还没开始任何步骤）。
    /// `begin_step` 先于任何文件/进程副作用落盘，所以 `steps.is_empty()` 才能证明没有已发生
    /// 的副作用、也没有待写回的业务状态。已有 Completed/Failed 步骤（例如 CLEAR 已清文件但
    /// 还没写 `saveState=NEW_GAME`、RESTORE/UNDO 已应用）必须交给 resumeTask 收尾，不能取消。
    pub fn cancel_task(&mut self, input: TaskIdInput) -> AppResult<TaskView> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let log = store.get_task_log(&input.task_id)?;
        let has_open_step = log
            .steps
            .iter()
            .any(|step| step.status == StepStatus::Intent);
        let cannot_cancel = |message: &str| {
            api_error(ERR_TASK_CANNOT_CANCEL, message, "WAIT_OR_VIEW_TASK")
                .with_task_id(Some(input.task_id.clone()))
        };
        match log.task.state {
            TaskState::Finished => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务已经完成，不能再取消",
                "REFRESH",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::Accepted | TaskState::Running | TaskState::RollingBack => {
                Err(cannot_cancel("任务正在执行，请等待结果"))
            }
            TaskState::WaitingUser => Err(cannot_cancel("本地状态尚未更新完成，请继续核对")),
            TaskState::Checking => {
                if has_open_step {
                    return Err(cannot_cancel("上次操作结果未知，请继续核对"));
                }
                if !log.steps.is_empty() {
                    return Err(cannot_cancel("任务已执行部分步骤，请继续核对"));
                }
                let event =
                    store.finish_task(&input.task_id, TaskOutcome::Cancelled, Utc::now())?;
                Ok(event.task_view())
            }
        }
    }

    /// 列出某游戏的本地受管快照（按创建时间倒序）。只列本机快照，不冒充云端版本。
    pub fn list_snapshots(&mut self, input: ListSnapshotsInput) -> AppResult<ListSnapshotsResult> {
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        self.stored_game(&game_id)?;
        Ok(ListSnapshotsResult {
            snapshots: list_snapshots_for(&self.data_dir, &game_id),
        })
    }

    pub fn list_recovery_items(
        &mut self,
        input: ListRecoveryItemsInput,
    ) -> AppResult<ListRecoveryItemsResult> {
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        if !is_safe_segment(&game_id) {
            return Err(bad_input("gameId 不合法"));
        }
        self.stored_game(&game_id)?;
        let items: Vec<RecoveryItem> =
            scan_recovery_bundles(&recovery_dir(&self.data_dir, &game_id))
                .iter()
                .filter(|bundle| input.include_undone || bundle.record.undone_at.is_none())
                .map(|bundle| recovery_item(&game_id, bundle))
                .collect();
        Ok(ListRecoveryItemsResult { items })
    }
}

// ---------------------------------------------------------------------------------------
// 后台执行入口
// ---------------------------------------------------------------------------------------

/// 后台线程跑一个新受理的任务；`emit` 收到的每个事件都应转发为 `taskChanged`。
pub fn run_action_task(
    service: &Arc<Mutex<AppService>>,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let store = match lock_service(service).and_then(|guard| guard.job_store()) {
        Ok(store) => store,
        Err(_) => return,
    };
    let log = match store.get_task_log(task_id) {
        Ok(log) => log,
        Err(_) => return,
    };
    if log.task.state != TaskState::Accepted {
        return;
    }
    // 原子认领：即便同一个任务被误启动两次，也只有一个线程能把 ACCEPTED 切到 RUNNING。
    match store.transition_state(task_id, TaskState::Running, Utc::now()) {
        Ok(event) => emit(event),
        Err(_) => return,
    }
    let result = execute_action(service, &store, task_id, emit);
    if let Err(error) = result {
        handle_unexpected_error(&store, task_id, error, emit);
    }
    if let Ok(final_log) = store.get_task_log(task_id) {
        if final_log.task.state == TaskState::Finished {
            cleanup_task_assets(service, &store, task_id);
        }
    }
}

/// 后台线程跑 `resumeTask`：先核对在途步骤，再只执行尚未完成的必要安全步骤。
pub fn resume_action_task(
    service: &Arc<Mutex<AppService>>,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let Ok(guard) = lock_service(service) else {
        return;
    };
    let store = match guard.job_store() {
        Ok(store) => store,
        Err(_) => return,
    };
    let log = match store.get_task_log(task_id) {
        Ok(log) => log,
        Err(_) => return,
    };
    if !matches!(log.task.state, TaskState::Checking | TaskState::WaitingUser) {
        return;
    }
    if ensure_worker_idle(&store).is_err() {
        return;
    }
    let Ok(event) = store.transition_state(task_id, TaskState::Running, Utc::now()) else {
        return;
    };
    drop(guard);
    emit(event);
    let result = (|| -> AppResult<()> {
        // 旧 OFFLOAD 任务绝不进入通用核对/执行链（那里会读 OFFLOAD 步骤并可能走向删除）。
        // 直接安全失败：不调用删除、不重发上传、不改动本地存档或云端对象。
        if log.accepted.action == JobAction::Offload {
            return retire_legacy_offload_task(&store, task_id, emit);
        }
        verify_open_steps(service, &store, task_id, emit)?;
        let after = store.get_task_log(task_id)?;
        if after.task.state == TaskState::Finished {
            return Ok(());
        }
        execute_action(service, &store, task_id, emit)
    })();
    if let Err(error) = result {
        handle_unexpected_error(&store, task_id, error, emit);
    }
    if let Ok(final_log) = store.get_task_log(task_id) {
        if final_log.task.state == TaskState::Finished {
            cleanup_task_assets(service, &store, task_id);
        }
    }
}

/// 在独立线程运行新任务；Tauri 命令用它 + `app.emit("taskChanged", ...)`。
pub fn spawn_task_worker<F>(
    service: Arc<Mutex<AppService>>,
    task_id: String,
    emit: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(TaskChangedEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("gamehub-action".to_owned())
        .spawn(move || {
            let mut sink = emit;
            run_action_task(&service, &task_id, &mut sink);
        })
}

/// 在独立线程运行 `resumeTask` 的核对/剩余步骤。
pub fn spawn_resume_worker<F>(
    service: Arc<Mutex<AppService>>,
    task_id: String,
    emit: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(TaskChangedEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("gamehub-resume".to_owned())
        .spawn(move || {
            let mut sink = emit;
            resume_action_task(&service, &task_id, &mut sink);
        })
}

fn handle_unexpected_error(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let Ok(log) = store.get_task_log(task_id) else {
        return;
    };
    if log.task.state == TaskState::Finished {
        return;
    }
    if let Some(step) = log
        .steps
        .iter()
        .find(|step| step.status == StepStatus::Intent)
    {
        let outcome = StepOutcome {
            failed_items: vec!["UNEXPECTED_ERROR".to_owned()],
            ..StepOutcome::default()
        };
        if let Ok(event) = store.fail_step_with(task_id, &step.step_id, outcome, error, Utc::now())
        {
            emit(event);
            if let Ok(event) = store.finish_task(task_id, TaskOutcome::Failed, Utc::now()) {
                emit(event);
            }
        }
    } else if let Ok(event) = store.mark_waiting_user(task_id, error, Utc::now()) {
        emit(event);
    }
}

fn cleanup_task_assets(service: &Arc<Mutex<AppService>>, store: &JobStore, task_id: &str) {
    let Ok(log) = store.get_task_log(task_id) else {
        return;
    };
    // 旧 OFFLOAD 任务即使结束也不清理其本地冻结包（只读保留，可能仍可用于人工恢复核对），
    // 更不会触碰云端对象。
    if log.accepted.action == JobAction::Offload {
        return;
    }
    if log.accepted.action == JobAction::CloudBackup {
        if log.task.state == TaskState::Finished && log.task.error.is_none() {
            let data_dir = match lock_service(service) {
                Ok(guard) => guard.data_dir.clone(),
                Err(_) => return,
            };
            let _ = fs::remove_dir_all(cloud_backup_task_dir(&data_dir, task_id));
        }
        return;
    }
    if !matches!(
        log.accepted.action,
        JobAction::Restore | JobAction::RestoreAndLaunch
    ) {
        return;
    }
    let Some(preview_id) = log
        .accepted
        .options
        .get("previewId")
        .and_then(Value::as_str)
    else {
        return;
    };
    let data_dir = match lock_service(service) {
        Ok(guard) => guard.data_dir.clone(),
        Err(_) => return,
    };
    cleanup_preview(&data_dir, preview_id);
}

fn begin_step(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    kind: &str,
    intent: Value,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.begin_step(task_id, step_id, kind, Some(intent), Utc::now())?;
    emit(event);
    Ok(())
}

fn complete_step(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    outcome: StepOutcome,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.complete_step(task_id, step_id, outcome, Utc::now())?;
    emit(event);
    Ok(())
}

fn finish_succeeded(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.finish_task(task_id, TaskOutcome::Succeeded, Utc::now())?;
    emit(event);
    Ok(())
}

fn finish_failed(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.finish_task(task_id, TaskOutcome::Failed, Utc::now())?;
    emit(event);
    Ok(())
}

fn finish_failed_with(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

fn fail_step_then_finish(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    outcome: StepOutcome,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.fail_step_with(task_id, step_id, outcome, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

fn mark_waiting_user(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    Ok(())
}

fn state_persist_error(error: &ApiError) -> ApiError {
    api_error(
        ERR_STATE_PERSIST_FAILED,
        format!(
            "存档文件已处理，但游戏状态保存失败：{}。请检查磁盘和权限后继续核对。",
            error.message
        ),
        "RETRY_TASK",
    )
}

fn persist_save_state(
    service: &Arc<Mutex<AppService>>,
    game_id: &str,
    save_state: SaveState,
) -> AppResult<()> {
    let mut guard = lock_service(service)?;
    guard.update_save_state(game_id, save_state)?;
    Ok(())
}

fn read_stored_game(service: &Arc<Mutex<AppService>>, game_id: &str) -> AppResult<StoredGame> {
    let guard = lock_service(service)?;
    guard.stored_game(game_id)
}

fn read_data_dir(service: &Arc<Mutex<AppService>>) -> AppResult<PathBuf> {
    Ok(lock_service(service)?.data_dir.clone())
}

fn execute_action(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    match log.accepted.action {
        JobAction::Backup => execute_backup(service, store, task_id, emit),
        JobAction::CloudBackup => execute_cloud_backup(service, store, task_id, emit),
        JobAction::Restore | JobAction::RestoreAndLaunch => {
            execute_restore_action(service, store, task_id, emit)
        }
        JobAction::ClearLocal => execute_clear(service, store, task_id, emit),
        JobAction::UndoClear => execute_undo(service, store, task_id, emit),
        JobAction::Offload => retire_legacy_offload_task(store, task_id, emit),
        JobAction::DeleteGame => execute_delete_game(service, store, task_id, emit),
        JobAction::Uninstall => finish_failed_with(
            store,
            task_id,
            disabled_action_error(log.accepted.action),
            emit,
        ),
    }
}

// ---------------------------------------------------------------------------------------
// CLOUD_BACKUP：冻结打包 -> 流式上传 -> 全新连接完整回读/校验/隔离解包 -> 记录云端快照
//   不删除本地存档、不把 saveState 写成 OFFLOADED，也没有任何 REMOVE 步骤。
// ---------------------------------------------------------------------------------------

struct CloudBackupPackage {
    manifest: SnapshotManifest,
    manifest_bytes: Vec<u8>,
    manifest_sha256: String,
    archive_path: PathBuf,
    archive_sha256: String,
    archive_size: u64,
    file_count: usize,
    total_bytes: u64,
}

fn cloud_backup_binding_ids(options: &Value) -> Option<(String, String)> {
    let binding_id = options
        .get("bindingId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))?
        .to_owned();
    let snapshot_id = options
        .get("snapshotId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))?
        .to_owned();
    Some((binding_id, snapshot_id))
}

fn load_cloud_backup_package(
    data_dir: &Path,
    task_id: &str,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<CloudBackupPackage> {
    let dir = cloud_backup_task_dir(data_dir, task_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本任务的冻结快照清单不可读: {error}"),
            "REPLAN",
        )
    })?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    let archive_path = dir.join(ARCHIVE_FILE_NAME);
    let verified = verify_package(
        &manifest_bytes,
        &archive_path,
        &manifest_sha256,
        &SaveLimits::default(),
    )?;
    if verified.manifest.game_id != game_id || verified.manifest.snapshot_id != snapshot_id {
        return Err(api_error(
            "CLOUD_BACKUP_PACKAGE_MISMATCH",
            "本任务的冻结快照归属与任务计划不一致，拒绝上传或记录",
            "REPLAN",
        ));
    }
    Ok(CloudBackupPackage {
        archive_sha256: verified.archive_sha256,
        archive_size: verified.manifest.archive.size,
        file_count: verified.file_count,
        total_bytes: verified.total_bytes,
        manifest: verified.manifest,
        manifest_bytes,
        manifest_sha256,
        archive_path,
    })
}

fn readback_matches_package(
    verified: &crate::cloud::VerifiedCloudSnapshot,
    package: &CloudBackupPackage,
) -> bool {
    verified.game_id == package.manifest.game_id
        && verified.snapshot_id == package.manifest.snapshot_id
        && verified.manifest_sha256 == package.manifest_sha256
        && verified.archive_sha256 == package.archive_sha256
        && verified.archive_size == package.archive_size
        && verified.file_count == package.file_count
        && verified.total_bytes == package.total_bytes
}

/// 由已完整回读校验的冻结包构造离线索引条目；这些字段与回读实际值逐一相等
/// （`readback_matches_package` 已核对），所以记录后 `cloudState` 变为 `AVAILABLE`。
fn cloud_backup_snapshot_info(
    package: &CloudBackupPackage,
    binding_id: &str,
) -> crate::cloud::CloudSnapshotInfo {
    crate::cloud::CloudSnapshotInfo {
        snapshot_id: package.manifest.snapshot_id.clone(),
        game_id: package.manifest.game_id.clone(),
        game_name: package.manifest.game_name.clone(),
        parent_id: package.manifest.parent_id.clone(),
        created_at: package.manifest.created_at.clone(),
        file_count: package.file_count,
        total_bytes: package.total_bytes,
        archive_size: package.archive_size,
        manifest_sha256: package.manifest_sha256.clone(),
        archive_sha256: package.archive_sha256.clone(),
        binding_id: binding_id.to_owned(),
        source: crate::cloud::CloudSnapshotSource::Cloud,
    }
}

fn cloud_backup_readback_mismatch_error() -> ApiError {
    api_error(
        "CLOUD_READBACK_MISMATCH",
        "云端备份与上传前的副本不一致，本地存档未改动",
        "KEEP_LOCAL",
    )
}

/// 旧 `OFFLOAD` 任务（已受理、被中断或等待恢复）的唯一处理：安全失败。
/// 不调用删除/上传/云端写操作，不改 `saveState`，不删除冻结包或任何云端对象；
/// 只把仍未确认的 Intent 步骤关闭为失败并把任务标成 `FAILED`，避免卡在可重试状态。
fn retire_legacy_offload_task(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    let error = offload_removed_error().with_task_id(Some(task_id.to_owned()));
    let outcome = StepOutcome {
        failed_items: vec![ERR_OFFLOAD_REMOVED.to_owned()],
        detail: Some(json!({
            "legacyOffload": true,
            "localFilesDeleted": 0,
            "cloudObjectsDeleted": 0,
            "uploadResent": false,
        })),
        ..StepOutcome::default()
    };
    let open_steps: Vec<String> = log
        .steps
        .iter()
        .filter(|step| step.status == StepStatus::Intent)
        .map(|step| step.step_id.clone())
        .collect();
    for step_id in open_steps {
        let event = store.fail_step_with(
            task_id,
            &step_id,
            outcome.clone(),
            error.clone(),
            Utc::now(),
        )?;
        emit(event);
    }
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

fn stage_local_snapshot_package(
    data_dir: &Path,
    task_id: &str,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<CloudBackupPackage> {
    verify_local_snapshot(data_dir, game_id, snapshot_id)?;
    let source = snapshot_dir(data_dir, game_id, snapshot_id);
    let target = cloud_backup_task_dir(data_dir, task_id);
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).map_err(|error| {
        api_error(
            "CLOUD_BACKUP_LOCAL_SNAPSHOT",
            &format!("无法准备本地快照上传副本：{error}"),
            "RETRY",
        )
    })?;
    for file in [MANIFEST_FILE_NAME, ARCHIVE_FILE_NAME] {
        fs::copy(source.join(file), target.join(file)).map_err(|error| {
            api_error(
                "CLOUD_BACKUP_LOCAL_SNAPSHOT",
                &format!("无法复制已校验的本地快照：{error}"),
                "RETRY",
            )
        })?;
    }
    load_cloud_backup_package(data_dir, task_id, game_id, snapshot_id)
}

fn execute_cloud_backup(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let initial_log = store.get_task_log(task_id)?;
    if initial_log.task.state == TaskState::Finished {
        return Ok(());
    }
    // 通用 resume 核对若仍留下 Intent（例如只读回读暂时不可达），这里不得绕过它
    // 另开步骤或重发上传；等用户下一次显式 resumeTask。
    if initial_log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Intent)
    {
        return Ok(());
    }
    let game_id = initial_log.accepted.game_id.clone();
    if initial_log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let data_dir = read_data_dir(service)?;
    let (binding_id, snapshot_id) = match cloud_backup_binding_ids(&initial_log.accepted.options) {
        Some(ids) => ids,
        None => {
            return finish_failed_with(
                store,
                task_id,
                bad_input("CLOUD_BACKUP 计划缺少有效的 bindingId 或 snapshotId，请重新预检"),
                emit,
            )
        }
    };
    if let Err(error) = crate::cloud::require_operational_binding(&data_dir, Some(&binding_id)) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let has_completed = |log: &TaskLogView, kind: &str| {
        log.steps
            .iter()
            .any(|step| step.kind == kind && step.status == StepStatus::Completed)
    };

    if !has_completed(&initial_log, KIND_CLOUD_BACKUP_PACKAGE) {
        if has_completed(&initial_log, KIND_CLOUD_BACKUP_UPLOAD)
            || has_completed(&initial_log, KIND_CLOUD_BACKUP_VERIFY)
        {
            return finish_failed_with(
                store,
                task_id,
                api_error(
                    "CLOUD_BACKUP_PACKAGE_MISSING",
                    "找不到上传前的副本，无法核对。未重复上传，本地存档未改动。",
                    "REPLAN",
                ),
                emit,
            );
        }
        let source_local_snapshot = initial_log
            .accepted
            .options
            .get("localSnapshotId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if source_local_snapshot.is_none() && stored.roots.is_empty() {
            return finish_failed_with(store, task_id, not_configured_error(), emit);
        }
        let step_id = next_step_id(&initial_log.steps, "cloud-backup-package");
        let task_dir = cloud_backup_task_dir(&data_dir, task_id);
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
            "keepsLocalFiles": true,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_PACKAGE,
            intent,
            emit,
        )?;
        emit(store.update_progress(task_id, "PACKING", 0, 0, Utc::now())?);
        let meta = SnapshotMeta {
            game_id: game_id.clone(),
            game_name: stored.name.clone(),
            snapshot_id: snapshot_id.clone(),
            parent_id: None,
            created_at: Some(now_local_rfc3339()),
        };
        let package_result = if let Some(local_snapshot_id) = source_local_snapshot.as_deref() {
            stage_local_snapshot_package(&data_dir, task_id, &game_id, local_snapshot_id)
        } else {
            create_snapshot(&stored.roots, &meta, &task_dir, &SaveLimits::default()).map(
                |package| CloudBackupPackage {
                    manifest: package.manifest,
                    manifest_bytes: package.manifest_bytes,
                    manifest_sha256: package.manifest_sha256,
                    archive_path: package.archive_path,
                    archive_sha256: package.archive_sha256,
                    archive_size: package.archive_size,
                    file_count: package.file_count,
                    total_bytes: package.total_bytes,
                },
            )
        };
        match package_result {
            Ok(package) => {
                let outcome = StepOutcome {
                    detail: Some(json!({
                        "snapshotId": snapshot_id,
                        "bindingId": binding_id,
                        "fileCount": package.file_count,
                        "totalBytes": package.total_bytes,
                        "archiveSize": package.archive_size,
                        "archiveSha256": package.archive_sha256,
                        "manifestSha256": package.manifest_sha256,
                        "localStagingOnly": true,
                        "keepsLocalFiles": true,
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Err(error) => {
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_PACKAGE".to_owned()],
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        }
    }

    let package = match load_cloud_backup_package(&data_dir, task_id, &game_id, &snapshot_id) {
        Ok(package) => package,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let after_package = store.get_task_log(task_id)?;
    if !has_completed(&after_package, KIND_CLOUD_BACKUP_UPLOAD) {
        // 只要存在上传步骤记录（无论状态），就不能再次发送 PUT：结果可能未知，
        // 只能由 resume 的只读回读核对。Intent/Failed 已在上方处理，这里防御异常日志。
        if after_package
            .steps
            .iter()
            .any(|step| step.kind == KIND_CLOUD_BACKUP_UPLOAD)
        {
            return finish_failed_with(
                store,
                task_id,
                api_error(
                    "CLOUD_BACKUP_STATE_CONFLICT",
                    "上传结果未知，请核对云端备份。未重复上传，本地存档未改动。",
                    "REPLAN",
                ),
                emit,
            );
        }
        let step_id = next_step_id(&after_package.steps, "cloud-backup-upload");
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "archiveSha256": package.archive_sha256,
            "manifestSha256": package.manifest_sha256,
            "archiveSize": package.archive_size,
            "keepsLocalFiles": true,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_UPLOAD,
            intent,
            emit,
        )?;
        // Approximate upload progress is time-estimated in TaskStrip from the known
        // archive size; completed_bytes stays 0 because OpenList/WebDAV exposes no
        // real Quark upload byte counter.
        emit(store.update_progress(task_id, "UPLOADING", 0, package.archive_size, Utc::now())?);
        match crate::cloud::upload_snapshot_package(
            &data_dir,
            Some(&binding_id),
            &package.archive_path,
            &package.manifest_bytes,
        ) {
            Ok(published) => {
                let outcome = StepOutcome {
                    retained_items: vec![snapshot_id.clone()],
                    detail: Some(json!({
                        "snapshotId": snapshot_id,
                        "bindingId": binding_id,
                        "gameId": game_id,
                        "archiveSize": published.snapshot.archive_size,
                        "archiveSha256": published.snapshot.archive_sha256,
                        "manifestSha256": published.snapshot.manifest_sha256,
                        "uploadSubmitted": true,
                        "independentReadback": "PENDING_CLOUD_BACKUP_VERIFY",
                        "keepsLocalFiles": true,
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Err(error) => {
                // upload_snapshot_package handles lost PUT responses internally with
                // read-only reconciliation and never sends a second PUT. Any error here is
                // final for this attempt; local files are untouched.
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_UPLOAD".to_owned()],
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        }
    }

    let after_upload = store.get_task_log(task_id)?;
    if !has_completed(&after_upload, KIND_CLOUD_BACKUP_VERIFY) {
        let step_id = next_step_id(&after_upload.steps, "cloud-backup-readback");
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "expectedArchiveSha256": package.archive_sha256,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_VERIFY,
            intent,
            emit,
        )?;
        emit(store.update_progress(task_id, "VERIFYING", 0, 0, Utc::now())?);
        match crate::cloud::verify_newly_uploaded_cloud_snapshot(
            &data_dir,
            Some(&binding_id),
            &package.manifest_bytes,
        ) {
            Ok(verified) if readback_matches_package(&verified, &package) => {
                let outcome = StepOutcome {
                    retained_items: vec![snapshot_id.clone(), binding_id.clone()],
                    detail: Some(json!({
                        "snapshotId": snapshot_id,
                        "bindingId": binding_id,
                        "archiveSize": verified.archive_size,
                        "archiveSha256": verified.archive_sha256,
                        "manifestSha256": verified.manifest_sha256,
                        "fileCount": verified.file_count,
                        "totalBytes": verified.total_bytes,
                        "verifiedAt": verified.verified_at,
                        "freshConnection": true,
                        "independentReadback": "VERIFIED",
                        "keepsLocalFiles": true,
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Ok(_) => {
                let error = cloud_backup_readback_mismatch_error();
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_READBACK".to_owned()],
                    detail: Some(json!({ "localFilesDeleted": 0, "keepsLocalFiles": true })),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
            Err(error) => {
                // Read-only verification failure: keep the Intent open and local files intact.
                // A later explicit resumeTask retries only this read-only verification.
                let waiting = api_error(
                    &error.code,
                    format!(
                        "云备份校验未完成：{}。本地存档未改动，继续核对不会重复上传。",
                        error.message
                    ),
                    "RETRY_TASK",
                )
                .with_task_id(Some(task_id.to_owned()));
                return mark_waiting_user(store, task_id, waiting, emit);
            }
        }
    }

    // Verify step is Completed: either in this run or by a prior resume's read-only
    // verification. Record the verified snapshot in the offline cloud index so a restart
    // shows cloudState=AVAILABLE and the snapshot is restorable. No local save state or
    // local file is touched.
    let snapshot_info = cloud_backup_snapshot_info(&package, &binding_id);
    if let Err(error) = crate::cloud::record_verified_cloud_snapshot(&data_dir, &snapshot_info) {
        let waiting = api_error(
            &error.code,
            format!(
                "云备份已校验，本机记录保存失败：{}。继续核对只会补写记录。",
                error.message
            ),
            "RETRY_TASK",
        )
        .with_task_id(Some(task_id.to_owned()));
        return mark_waiting_user(store, task_id, waiting, emit);
    }
    let automatic = initial_log
        .accepted
        .options
        .get("automatic")
        .and_then(Value::as_bool)
        == Some(true);
    // Serialize the small settings write with the user's toggle. No network I/O
    // under the service mutex. A failed receipt must never trigger retention.
    let recorded = {
        let _guard = lock_service(service)?;
        crate::auto_backup::record_upload(&data_dir, &package.manifest, &snapshot_info, automatic)
    };
    if let Err(error) = recorded {
        return mark_waiting_user(
            store,
            task_id,
            error.with_task_id(Some(task_id.to_owned())),
            emit,
        );
    }
    // Retention is a separate best-effort step. Its failure must not replay the upload.
    let cleanup_failed = automatic
        && crate::auto_backup::prune_verified_automatic(&data_dir, &snapshot_info).is_err();
    emit(store.update_progress(
        task_id,
        if cleanup_failed {
            "RETENTION_DEFERRED"
        } else {
            "VERIFYING"
        },
        package.archive_size,
        package.archive_size,
        Utc::now(),
    )?);
    finish_succeeded(store, task_id, emit)
}

// ---------------------------------------------------------------------------------------
// BACKUP
// ---------------------------------------------------------------------------------------

fn execute_backup(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let Some(snapshot_id) = log
        .accepted
        .options
        .get("snapshotId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            bad_input("计划缺少有效的 snapshotId，请重新预检"),
            emit,
        );
    };
    let data_dir = read_data_dir(service)?;
    let completed = log
        .steps
        .iter()
        .rev()
        .find(|step| step.kind == KIND_BACKUP && step.status == StepStatus::Completed);
    if completed.is_some() {
        // 重启后只核对已生成的快照，不重做打包。
        if let Err(error) = verify_local_snapshot(&data_dir, &game_id, &snapshot_id) {
            return finish_failed_with(store, task_id, error, emit);
        }
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        if stored.save_state == SaveState::NewGame {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }

    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "备份本地存档") {
        return finish_failed_with(store, task_id, error, emit);
    }
    if stored.roots.is_empty() {
        return finish_failed_with(store, task_id, not_configured_error(), emit);
    }
    let step_id = next_step_id(&log.steps, "backup-snapshot");
    let intent = json!({
        "snapshotId": snapshot_id,
        "gameId": game_id,
        "localOnly": true,
        "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
    });
    begin_step(store, task_id, &step_id, KIND_BACKUP, intent, emit)?;
    let meta = SnapshotMeta {
        game_id: game_id.clone(),
        game_name: stored.name.clone(),
        snapshot_id: snapshot_id.clone(),
        parent_id: None,
        created_at: Some(now_local_rfc3339()),
    };
    let limits = SaveLimits::default();
    let output_dir = snapshot_dir(&data_dir, &game_id, &snapshot_id);
    match create_snapshot(&stored.roots, &meta, &output_dir, &limits) {
        Ok(package) => {
            let outcome = StepOutcome {
                retained_items: vec![snapshot_id.clone()],
                detail: Some(json!({
                    "localOnly": true,
                    "snapshotId": snapshot_id,
                    "snapshotDir": format!("snapshots/{game_id}/{snapshot_id}"),
                    "fileCount": package.file_count,
                    "totalBytes": package.total_bytes,
                    "archiveSha256": package.archive_sha256,
                    "manifestSha256": package.manifest_sha256,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if stored.save_state == SaveState::NewGame {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                    return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
                }
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["CREATE_SNAPSHOT".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}

// ---------------------------------------------------------------------------------------
// CLEAR_LOCAL
// ---------------------------------------------------------------------------------------

fn execute_clear(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let data_dir = read_data_dir(service)?;
    let completed = log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_CLEAR && step.status == StepStatus::Completed);
    if completed {
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        if stored.save_state != SaveState::NewGame {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::NewGame) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "清空本地存档") {
        return finish_failed_with(store, task_id, error, emit);
    }
    if stored.roots.is_empty() {
        return finish_failed_with(store, task_id, not_configured_error(), emit);
    }
    let limits = SaveLimits::default();
    let scanned = match scan_roots(&stored.roots, &limits) {
        Ok(scanned) => scanned,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if log.accepted.target_fingerprint.as_deref() != Some(scan_fingerprint(&scanned).as_str())
        || log
            .accepted
            .options
            .get("rootsDigest")
            .and_then(Value::as_str)
            != Some(roots_digest(&stored.roots).as_str())
    {
        let error = api_error(
            "PLAN_TARGET_CHANGED",
            "存档已变化，未清空任何文件，请重新预检",
            "REPLAN",
        );
        return finish_failed_with(store, task_id, error, emit);
    }
    let step_id = next_step_id(&log.steps, "clear-local-files");
    let recovery_root = recovery_dir(&data_dir, &game_id);
    let intent = json!({
        "gameId": game_id,
        "recoveryRoot": recovery_root.to_string_lossy(),
        "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
    });
    begin_step(store, task_id, &step_id, KIND_CLEAR, intent, emit)?;
    let mut probe = ExclusiveOpenProbe;
    match clear_scanned(&stored.roots, &recovery_root, &limits, &mut probe, scanned) {
        Ok(result) => {
            let token = result.token.as_str().to_owned();
            // 侧车只是把令牌关联到任务，失败也不影响 recovery.json 记录的撤销能力。
            let _ = write_recovery_sidecar(&result.backup_dir, task_id, &game_id);
            let outcome = StepOutcome {
                retained_items: vec![token.clone()],
                removed_bytes: result.cleared_bytes,
                detail: Some(json!({
                    "recoveryId": token,
                    "gameId": game_id,
                    "clearedFiles": result.cleared_files,
                    "clearedBytes": result.cleared_bytes,
                    "recoveryDir": format!("recovery/{game_id}/{token}"),
                    "restorable": true,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if let Err(error) = persist_save_state(service, &game_id, SaveState::NewGame) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["CLEAR_LOCAL".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}

// ---------------------------------------------------------------------------------------
// UNDO_CLEAR
// ---------------------------------------------------------------------------------------

fn execute_undo(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let data_dir = read_data_dir(service)?;
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let completed = log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_UNDO && step.status == StepStatus::Completed);
    if completed {
        if stored.save_state != SaveState::Local {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }
    let Some(recovery_id) = log
        .accepted
        .options
        .get("recoveryId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            bad_input("计划缺少 options.recoveryId，请重新预检"),
            emit,
        );
    };
    let token = match RecoveryToken::parse(&recovery_id) {
        Ok(token) => token,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "撤销清空") {
        return finish_failed_with(store, task_id, error, emit);
    }
    let bundle = match find_recovery_bundle(&data_dir, &game_id, token.as_str()) {
        Ok(bundle) => bundle,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if bundle.record.undone_at.is_some() {
        return finish_failed_with(store, task_id, recovery_already_used(), emit);
    }
    if !recovery_roots_match(&bundle.record, &stored.roots) {
        return finish_failed_with(store, task_id, recovery_target_changed(), emit);
    }
    if let Err(error) = verify_recovery_bundle_files(&bundle) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let step_id = next_step_id(&log.steps, "undo-clear-restore");
    let recovery_root = recovery_dir(&data_dir, &game_id);
    let intent = json!({
        "recoveryId": token.as_str(),
        "recoveryRoot": recovery_root.to_string_lossy(),
        "gameId": game_id,
    });
    begin_step(store, task_id, &step_id, KIND_UNDO, intent, emit)?;
    match undo_clear(&recovery_root, &token) {
        Ok(result) => {
            let outcome = StepOutcome {
                restored_files: result.restored_files,
                detail: Some(json!({
                    "recoveryId": token.as_str(),
                    "restoredFiles": result.restored_files,
                    "restoredBytes": result.restored_bytes,
                    "alreadyPresentFiles": result.already_present_files,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if stored.save_state != SaveState::Local {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                    return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
                }
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["UNDO_CLEAR".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}

// ---------------------------------------------------------------------------------------
// RESTORE / RESTORE_AND_LAUNCH
// ---------------------------------------------------------------------------------------

fn is_rollback_incomplete(error: &ApiError) -> bool {
    matches!(
        error.code.as_str(),
        code if code == save_codes::RESTORE_ROLLBACK_FAILED
            || code == save_codes::RESTORE_RECOVERY_REQUIRED
            || code == save_codes::RESTORE_JOURNAL_FAILED
    )
}

fn execute_restore_action(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    let action = log.accepted.action;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    if log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_RESTORE && step.status == StepStatus::Completed)
    {
        // 步骤结果已落盘但进程在状态写回前中断：重启后写 saveState 前必须重新核对最终文件事实。
        return finish_restore_remaining(service, store, task_id, action, &game_id, true, emit);
    }

    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let options = log.accepted.options.clone();
    let Some(preview_id) = options
        .get("previewId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            preview_error("计划缺少有效的恢复预览标识，请重新预检"),
            emit,
        );
    };
    let Some(preview_digest) = options
        .get("previewDigest")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            preview_error("计划缺少恢复预览摘要，请重新预检"),
            emit,
        );
    };
    if let Err(error) = read_stored_game(service, &game_id) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let preview = match load_restore_preview(&data_dir, &preview_id, &preview_digest) {
        Ok(preview) => preview,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let staged_result = if let Some(binding_id) = options
        .get("cloudBindingId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        emit(store.update_progress(task_id, "VERIFYING", 0, 0, Utc::now())?);
        let snapshot_id = options
            .get("cloudSnapshotId")
            .and_then(Value::as_str)
            .filter(|value| is_safe_segment(value))
            .map(str::to_owned);
        match snapshot_id {
            Some(snapshot_id) => ensure_staged_cloud_snapshot(
                &data_dir,
                &game_id,
                &preview_id,
                &preview,
                binding_id,
                &snapshot_id,
            ),
            None => Err(preview_error("计划缺少有效的云端快照标识，请重新预检")),
        }
    } else {
        ensure_staged_snapshot(&data_dir, &game_id, &preview_id, &preview)
    };
    let staged = match staged_result {
        Ok(staged) => staged,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    emit(store.update_progress(task_id, "RESTORING", 0, 0, Utc::now())?);
    let step_id = next_step_id(&log.steps, "restore-files");
    let rollback_dir = data_dir.join("rollback").join(task_id);
    let intent = json!({
        "previewId": preview_id,
        "snapshotId": preview.snapshot_id,
        "rollbackDir": rollback_dir.to_string_lossy(),
        "itemCount": preview.items.len(),
    });
    begin_step(store, task_id, &step_id, KIND_RESTORE, intent, emit)?;
    match execute_restore(&preview, &staged, &rollback_dir) {
        Ok(outcome) => {
            let retained: Vec<String> = outcome
                .backups
                .iter()
                .map(|backup| backup.archive_path.clone())
                .collect();
            let step_outcome = StepOutcome {
                retained_items: retained,
                removed_bytes: outcome.removed_bytes,
                restored_files: outcome.restored_files,
                detail: Some(json!({
                    "restoreId": outcome.restore_id,
                    "snapshotId": outcome.snapshot_id,
                    "createdFiles": outcome.created_files,
                    "replacedFiles": outcome.replaced_files,
                    "deletedFiles": outcome.deleted_files,
                    "unchangedFiles": outcome.unchanged_files,
                    "restoredBytes": outcome.restored_bytes,
                    "removedBytes": outcome.removed_bytes,
                    "backupDir": rollback_dir.to_string_lossy(),
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, step_outcome, emit)?;
            // 刚由 execute_restore 内部核对过恢复结果，这里不重复全量哈希；状态写回后即成功。
            finish_restore_remaining(service, store, task_id, action, &game_id, false, emit)
        }
        Err(error) if is_rollback_incomplete(&error) => {
            // 目标可能部分改动或回滚未完成：保留步骤意图与回滚日志，等 resumeTask 先核对/回滚。
            mark_waiting_user(store, task_id, error, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["RESTORE_FILES".to_owned()],
                detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}

fn finish_restore_remaining(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    action: JobAction,
    game_id: &str,
    verify_final: bool,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    if verify_final {
        // 重启后已标记 Completed 的恢复步骤：只读核对目标文件仍等于清单，绝不重放恢复。
        let verified = (|| -> AppResult<()> {
            let data_dir = read_data_dir(service)?;
            let log = store.get_task_log(task_id)?;
            let preview = restore_preview_from_task(&data_dir, &log.accepted.options)?;
            verify_committed_restore_facts(&data_dir, game_id, &preview, &log.accepted.options)
        })();
        if let Err(error) = verified {
            return fail_completed_restore_verification(store, task_id, error, emit);
        }
    }
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if stored.save_state != SaveState::Local {
        if let Err(error) = persist_save_state(service, game_id, SaveState::Local) {
            return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
        }
    }
    if action == JobAction::Restore {
        return finish_succeeded(store, task_id, emit);
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_LAUNCH && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let step_id = next_step_id(&log.steps, "launch-game");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_LAUNCH,
        json!({ "gameId": game_id }),
        emit,
    )?;
    let launched = {
        let mut guard = match lock_service(service) {
            Ok(guard) => guard,
            Err(error) => {
                let outcome = StepOutcome {
                    failed_items: vec!["LAUNCH".to_owned()],
                    launch_state: Some("NOT_LAUNCHED".to_owned()),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        };
        guard.launch_registered(&stored)
    };
    match launched {
        Ok(result) => {
            let outcome = StepOutcome {
                launch_state: Some("LAUNCHED".to_owned()),
                detail: Some(json!({ "pid": result.pid, "processState": "RUNNING" })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let launch_error = api_error(
                ERR_LAUNCH_FAILED,
                format!("存档已恢复，游戏未启动：{}", error.message),
                "RETRY_LAUNCH_ONLY",
            )
            .with_task_id(Some(task_id.to_owned()));
            let outcome = StepOutcome {
                failed_items: vec!["LAUNCH".to_owned()],
                launch_state: Some("NOT_LAUNCHED".to_owned()),
                detail: Some(json!({
                    "restored": true,
                    "launched": false,
                    "retry": "LAUNCH_ONLY",
                })),
                ..StepOutcome::default()
            };
            let event =
                store.fail_step_with(task_id, &step_id, outcome, launch_error, Utc::now())?;
            emit(event);
            let event = store.finish_task(task_id, TaskOutcome::Partial, Utc::now())?;
            emit(event);
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------
// 重启后的核对：只读/必要回滚，绝不盲重放副作用
// ---------------------------------------------------------------------------------------

fn verify_open_steps(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    loop {
        let log = store.get_task_log(task_id)?;
        if log.task.state == TaskState::Finished {
            return Ok(());
        }
        let Some(step) = log
            .steps
            .iter()
            .find(|step| step.status == StepStatus::Intent)
            .cloned()
        else {
            return Ok(());
        };
        verify_open_step(service, store, &log, &step, emit)?;
        let after = store.get_task_log(task_id)?;
        let still_open = after
            .steps
            .iter()
            .any(|item| item.step_id == step.step_id && item.status == StepStatus::Intent);
        if still_open || after.task.state == TaskState::WaitingUser {
            return Ok(());
        }
    }
}

fn fail_open_step_unknown(
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    message: impl Into<String>,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
        format!("{}；不会自动重做这一步", message.into()),
        "REPLAN",
    )
    .with_task_id(Some(log.task.task_id.clone()));
    let outcome = StepOutcome {
        failed_items: vec!["UNVERIFIED".to_owned()],
        ..StepOutcome::default()
    };
    let event =
        store.fail_step_with(&log.task.task_id, &step.step_id, outcome, error, Utc::now())?;
    emit(event);
    finish_failed(store, &log.task.task_id, emit)
}

fn verify_open_step(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let task_id = log.task.task_id.clone();
    let game_id = log.accepted.game_id.clone();
    // 防御：任何旧 OFFLOAD 的步骤核对请求都只做安全失败，不读取其冻结包、不调用回读
    // 之外的任何操作，更不会删除本地文件或写入 saveState=OFFLOADED。
    if log.accepted.action == JobAction::Offload {
        return retire_legacy_offload_task(store, &task_id, emit);
    }
    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => {
            return mark_waiting_user(store, &task_id, error, emit);
        }
    };
    let intent = step.intent.clone().unwrap_or(Value::Null);
    match step.kind.as_str() {
        KIND_BACKUP => {
            let snapshot_id = intent
                .get("snapshotId")
                .and_then(Value::as_str)
                .unwrap_or("");
            match verify_local_snapshot(&data_dir, &game_id, snapshot_id) {
                Ok(info) => {
                    let outcome = StepOutcome {
                        retained_items: vec![info.snapshot_id.clone()],
                        detail: Some(json!({
                            "localOnly": true,
                            "snapshotId": info.snapshot_id,
                            "fileCount": info.file_count,
                            "totalBytes": info.total_bytes,
                            "archiveSha256": info.archive_sha256,
                            "manifestSha256": info.manifest_sha256,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("重启后核对备份快照未通过：{}", error.message),
                    emit,
                ),
            }
        }
        KIND_CLEAR => {
            let recovery_root = intent
                .get("recoveryRoot")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| recovery_dir(&data_dir, &game_id));
            let stored = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取游戏登记：{}", error.message),
                        emit,
                    );
                }
            };
            let bundles = scan_recovery_bundles(&recovery_root);
            let mut bundle = bundles
                .iter()
                .find(|bundle| {
                    bundle
                        .sidecar
                        .as_ref()
                        .map(|sidecar| sidecar.task_id == task_id)
                        .unwrap_or(false)
                })
                .cloned();
            if bundle.is_none() {
                // 先按时间和根集选候选包，关联任务前还须核对预检指纹。
                let since = step.started_at - chrono::Duration::seconds(10);
                bundle = bundles
                    .iter()
                    .filter(|bundle| bundle.sidecar.is_none() && bundle.record.undone_at.is_none())
                    .filter(|bundle| recovery_roots_match(&bundle.record, &stored.roots))
                    .filter(|bundle| {
                        DateTime::parse_from_rfc3339(&bundle.record.created_at)
                            .map(|created| created.with_timezone(&Utc) >= since)
                            .unwrap_or(false)
                    })
                    .max_by(|left, right| left.record.created_at.cmp(&right.record.created_at))
                    .cloned();
            }
            let Some(mut bundle) = bundle else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后找不到这次清空生成的恢复包，无法确认清空是否完成",
                    emit,
                );
            };
            let fingerprint = files_fingerprint(bundle.record.files.iter().map(|file| {
                (
                    file.root_id.as_str(),
                    file.path.as_str(),
                    file.size,
                    file.sha256.as_str(),
                )
            }));
            if !recovery_roots_match(&bundle.record, &stored.roots)
                || log.accepted.target_fingerprint.as_deref() != Some(fingerprint.as_str())
            {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "恢复包与清空前确认的存档不一致，无法确认清空结果",
                    emit,
                );
            }
            if bundle.record.undone_at.is_some() {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "这次清空的恢复包已经被撤销，无法确认清空结果",
                    emit,
                );
            }
            if let Err(error) = verify_recovery_bundle_files(&bundle) {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("重启后恢复包校验失败：{}", error.message),
                    emit,
                );
            }
            let remaining = scan_roots(&stored.roots, &SaveLimits::default());
            let empty = match remaining {
                Err(error) if error.code == save_codes::SAVE_EMPTY => true,
                Ok(_) => false,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法核对登记存档：{}", error.message),
                        emit,
                    );
                }
            };
            if !empty {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "登记存档里仍有文件，无法确认清空已完成（可能清空未执行或已回滚）",
                    emit,
                );
            }
            if bundle.sidecar.is_none() {
                let _ = write_recovery_sidecar(&bundle.dir, &task_id, &game_id);
                bundle.sidecar = Some(RecoveryActionSidecar {
                    task_id: task_id.clone(),
                    game_id: game_id.clone(),
                });
            }
            let outcome = StepOutcome {
                retained_items: vec![bundle.token.clone()],
                removed_bytes: bundle.record.total_bytes,
                detail: Some(json!({
                    "recoveryId": bundle.token,
                    "gameId": game_id,
                    "clearedFiles": bundle.record.files.len(),
                    "clearedBytes": bundle.record.total_bytes,
                    "restorable": true,
                    "verifiedAfterRestart": true,
                })),
                ..StepOutcome::default()
            };
            let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
            emit(event);
            Ok(())
        }
        KIND_RESTORE => {
            let rollback_dir = intent
                .get("rollbackDir")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("rollback").join(&task_id));
            let summary = match inspect_restore_journal(&rollback_dir) {
                Ok(summary) => summary,
                Err(error) if error.code == save_codes::RESTORE_JOURNAL_NOT_FOUND => {
                    // WAL 的 Begin 在任何目标写入之前落盘；没有日志视为该步骤没有触碰目标。
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        "重启后没有找到恢复日志；恢复尚未开始写入目标文件",
                        emit,
                    );
                }
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取恢复日志：{}", error.message),
                        emit,
                    );
                }
            };
            match summary.state {
                RestoreJournalState::Committed => complete_committed_restore_from_journal(
                    store,
                    log,
                    step,
                    &rollback_dir,
                    &data_dir,
                    &game_id,
                    emit,
                ),
                RestoreJournalState::RolledBack => {
                    let error = api_error(
                        jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                        "中断的恢复已按日志回滚到操作前状态，不会自动重试恢复",
                        "REPLAN",
                    )
                    .with_task_id(Some(task_id.clone()));
                    let outcome = StepOutcome {
                        failed_items: vec!["RESTORE_FILES".to_owned()],
                        detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                        ..StepOutcome::default()
                    };
                    fail_step_then_finish(store, &task_id, &step.step_id, outcome, error, emit)
                }
                RestoreJournalState::Applying | RestoreJournalState::RollbackIncomplete => {
                    match recover_restore(&rollback_dir) {
                        Ok(recovery) if recovery.already_committed => {
                            complete_committed_restore_from_journal(
                                store,
                                log,
                                step,
                                &rollback_dir,
                                &data_dir,
                                &game_id,
                                emit,
                            )
                        }
                        Ok(_) => {
                            let error = api_error(
                                jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                                "中断的恢复未能确认提交，已按日志回滚到操作前状态；不会自动重试恢复",
                                "REPLAN",
                            )
                            .with_task_id(Some(task_id.clone()));
                            let outcome = StepOutcome {
                                failed_items: vec!["RESTORE_FILES".to_owned()],
                                detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                                ..StepOutcome::default()
                            };
                            fail_step_then_finish(
                                store,
                                &task_id,
                                &step.step_id,
                                outcome,
                                error,
                                emit,
                            )
                        }
                        Err(error) => {
                            let waiting = api_error(
                                &error.code,
                                format!(
                                    "回滚未完成：{}。已保留原件和副本，请继续核对。",
                                    error.message
                                ),
                                "RETRY_TASK",
                            )
                            .with_task_id(Some(task_id.clone()));
                            // 保持步骤意图不关闭，下一次 resumeTask 会再次先做核对/回滚。
                            mark_waiting_user(store, &task_id, waiting, emit)
                        }
                    }
                }
            }
        }
        KIND_LAUNCH => {
            let error = api_error(
                jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                "重启时“启动游戏”步骤的意图已记录但结果未落盘，无法确认游戏是否已启动；不会自动再次启动。存档进度已恢复，请检查游戏是否正在运行，再按需手动启动",
                "CHECK_GAME_THEN_LAUNCH",
            )
            .with_task_id(Some(task_id.clone()));
            let outcome = StepOutcome {
                failed_items: vec!["LAUNCH_OUTCOME_UNKNOWN".to_owned()],
                launch_state: Some("UNKNOWN".to_owned()),
                ..StepOutcome::default()
            };
            let event =
                store.fail_step_with(&task_id, &step.step_id, outcome, error, Utc::now())?;
            emit(event);
            finish_failed(store, &task_id, emit)
        }
        KIND_UNDO => {
            let recovery_root = intent
                .get("recoveryRoot")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| recovery_dir(&data_dir, &game_id));
            let recovery_id = log
                .accepted
                .options
                .get("recoveryId")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let token = match RecoveryToken::parse(recovery_id) {
                Ok(token) => token,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后恢复标识无效：{}", error.message),
                        emit,
                    );
                }
            };
            // undo_clear 对“目标缺失或已经是完全相同的旧内容”是幂等的，重跑不会覆盖新进度。
            match undo_clear(&recovery_root, &token) {
                Ok(result) => {
                    let outcome = StepOutcome {
                        restored_files: result.restored_files,
                        detail: Some(json!({
                            "recoveryId": token.as_str(),
                            "restoredFiles": result.restored_files,
                            "restoredBytes": result.restored_bytes,
                            "alreadyPresentFiles": result.already_present_files,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => {
                    let outcome = StepOutcome {
                        failed_items: vec!["UNDO_CLEAR".to_owned()],
                        ..StepOutcome::default()
                    };
                    fail_step_then_finish(store, &task_id, &step.step_id, outcome, error, emit)
                }
            }
        }
        KIND_CLOUD_BACKUP_PACKAGE => {
            let Some((_binding_id, snapshot_id)) = cloud_backup_binding_ids(&log.accepted.options)
            else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后 CLOUD_BACKUP 任务缺少有效的 bindingId/snapshotId",
                    emit,
                );
            };
            match load_cloud_backup_package(&data_dir, &task_id, &game_id, &snapshot_id) {
                Ok(package) => {
                    let outcome = StepOutcome {
                        detail: Some(json!({
                            "snapshotId": snapshot_id,
                            "fileCount": package.file_count,
                            "totalBytes": package.total_bytes,
                            "archiveSize": package.archive_size,
                            "archiveSha256": package.archive_sha256,
                            "manifestSha256": package.manifest_sha256,
                            "localStagingOnly": true,
                            "keepsLocalFiles": true,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("无法核对上传前的副本：{}", error.message),
                    emit,
                ),
            }
        }
        KIND_CLOUD_BACKUP_UPLOAD | KIND_CLOUD_BACKUP_VERIFY => {
            let Some((binding_id, snapshot_id)) = cloud_backup_binding_ids(&log.accepted.options)
            else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后 CLOUD_BACKUP 任务缺少有效的 bindingId/snapshotId",
                    emit,
                );
            };
            let package =
                match load_cloud_backup_package(&data_dir, &task_id, &game_id, &snapshot_id) {
                    Ok(package) => package,
                    Err(error) => {
                        return fail_open_step_unknown(
                            store,
                            log,
                            step,
                            format!("重启后无法读取本任务冻结快照：{}", error.message),
                            emit,
                        )
                    }
                };
            // Read-only reconcile first. Never resend save.zip. If the archive is fully
            // readable and identical but manifest.json is absent (e.g. the manifest PUT
            // was rate-limited just before the app restarted), repair only the tiny
            // create-only manifest after that full archive verification.
            let mut verified_result = crate::cloud::verify_newly_uploaded_cloud_snapshot(
                &data_dir,
                Some(&binding_id),
                &package.manifest_bytes,
            );
            let mut repaired_manifest = false;
            if let Err(error) = &verified_result {
                if error.code == "CLOUD_SNAPSHOT_INCOMPLETE" {
                    repaired_manifest = true;
                    match crate::cloud::ensure_interrupted_cloud_manifest(
                        &data_dir,
                        Some(&binding_id),
                        &package.manifest_bytes,
                    ) {
                        Ok(()) => {
                            verified_result = crate::cloud::verify_newly_uploaded_cloud_snapshot(
                                &data_dir,
                                Some(&binding_id),
                                &package.manifest_bytes,
                            );
                        }
                        Err(repair_error) => {
                            if matches!(
                                repair_error.code.as_str(),
                                "CLOUD_UNREACHABLE"
                                    | "CLOUD_RATE_LIMITED"
                                    | "CLOUD_AUTH_REQUIRED"
                                    | "CLOUD_CREDENTIAL_UNREADABLE"
                                    | "CLOUD_CREDENTIAL_MISSING"
                                    | "CLOUD_OUTCOME_UNKNOWN"
                            ) {
                                let waiting = api_error(
                                    &repair_error.code,
                                    format!(
                                        "存档已上传，备份清单写入失败：{}。稍后继续核对，不会重复上传存档。",
                                        repair_error.message
                                    ),
                                    "RETRY_TASK",
                                )
                                .with_task_id(Some(task_id.clone()));
                                return mark_waiting_user(store, &task_id, waiting, emit);
                            }
                            return fail_open_step_unknown(
                                store,
                                log,
                                step,
                                format!(
                                    "存档已上传，备份清单补写失败：{}。未重复上传存档，本地存档未改动。",
                                    repair_error.message
                                ),
                                emit,
                            );
                        }
                    }
                }
            }
            match verified_result {
                Ok(verified) if readback_matches_package(&verified, &package) => {
                    let outcome = StepOutcome {
                        retained_items: vec![snapshot_id.clone()],
                        detail: Some(json!({
                            "snapshotId": snapshot_id,
                            "bindingId": binding_id,
                            "archiveSize": verified.archive_size,
                            "archiveSha256": verified.archive_sha256,
                            "manifestSha256": verified.manifest_sha256,
                            "fileCount": verified.file_count,
                            "totalBytes": verified.total_bytes,
                            "verifiedAt": verified.verified_at,
                            "freshConnection": true,
                            "independentReadback": "VERIFIED",
                            "keepsLocalFiles": true,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Ok(_) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "云端备份与上传前的副本不一致。未重复上传，本地存档未改动。",
                    emit,
                ),
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "CLOUD_UNREACHABLE"
                            | "CLOUD_RATE_LIMITED"
                            | "CLOUD_AUTH_REQUIRED"
                            | "CLOUD_CREDENTIAL_UNREADABLE"
                            | "CLOUD_CREDENTIAL_MISSING"
                    ) || (repaired_manifest && error.code == "CLOUD_SNAPSHOT_INCOMPLETE") =>
                {
                    let waiting = api_error(
                        &error.code,
                        format!(
                            "云端校验暂未完成：{}。连接恢复后请继续核对，不会重复上传或改动本地存档。",
                            error.message
                        ),
                        "RETRY_TASK",
                    )
                    .with_task_id(Some(task_id.clone()));
                    mark_waiting_user(store, &task_id, waiting, emit)
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!(
                        "云端校验失败（{}）：{}。未重复上传，本地存档未改动。",
                        error.code, error.message
                    ),
                    emit,
                ),
            }
        }
        KIND_DELETE_FILES => {
            let candidates: Vec<DeleteCandidate> = intent
                .get("candidates")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or_default();
            let stored = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) if error.code == "GAME_NOT_FOUND" => {
                    let outcome = StepOutcome {
                        detail: Some(json!({
                            "mode": "PORTABLE",
                            "cardRemoved": true,
                            "verifiedAfterRestart": true,
                            "remainingFiles": 0,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    return Ok(());
                }
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取游戏登记：{}", error.message),
                        emit,
                    )
                }
            };
            let planned_save = candidates
                .iter()
                .filter(|candidate| candidate.scope == DeleteScope::Save)
                .count();
            let install_dir = log
                .accepted
                .options
                .get("installDirectory")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let data_dir = read_data_dir(service)?;
            let others = stored_others(service, &game_id)?;
            let remaining = crate::game_delete::remaining_candidates(&candidates);
            if !remaining.is_empty() {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!(
                        "中断的 PORTABLE 删除只完成了一部分（{} 个候选仍存在）；不会自动继续删除，卡片保留",
                        remaining.len()
                    ),
                    emit,
                );
            }
            if crate::game_delete::program_presence(&stored) != ProgramPresence::Absent {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "候选文件已不存在，但仍能定位到游戏程序；不会自动继续删除，卡片保留",
                    emit,
                );
            }
            if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Missing) {
                    return mark_waiting_user(store, &task_id, state_persist_error(&error), emit);
                }
            }
            let removed_bytes: u64 = candidates.iter().map(|candidate| candidate.size).sum();
            let outcome = StepOutcome {
                removed_bytes,
                detail: Some(json!({
                    "mode": "PORTABLE",
                    "cardRemoved": false,
                    "verifiedAfterRestart": true,
                    "remainingFiles": 0,
                    "alreadyRemovedFiles": candidates.len(),
                })),
                ..StepOutcome::default()
            };
            let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
            emit(event);
            Ok(())
        }
        KIND_DELETE_UNINSTALL => match read_stored_game(service, &game_id) {
            Err(error) if error.code == "GAME_NOT_FOUND" => {
                let outcome = StepOutcome {
                    launch_state: Some("ALREADY_FINALIZED".to_owned()),
                    detail: Some(json!({
                        "mode": "OFFICIAL",
                        "cardRemoved": true,
                        "verifiedAfterRestart": true,
                        "uninstallerRunCount": 0,
                    })),
                    ..StepOutcome::default()
                };
                let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                emit(event);
                Ok(())
            }
            Ok(stored) => {
                let data_dir = read_data_dir(service)?;
                let others = stored_others(service, &game_id)?;
                let planned_save = log
                    .accepted
                    .options
                    .get("deleteCandidates")
                    .and_then(|value| {
                        serde_json::from_value::<Vec<DeleteCandidate>>(value.clone()).ok()
                    })
                    .map(|items| {
                        items
                            .iter()
                            .filter(|candidate| candidate.scope == DeleteScope::Save)
                            .count()
                    })
                    .unwrap_or(0);
                let install_dir = log
                    .accepted
                    .options
                    .get("installDirectory")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "官方卸载器可能已经在上次运行中启动，但没有记录到结果；为避免自动重调第二次，GameHub 不会再次调用卸载器。卡片保留，请核对卸载结果后重新预检",
                    emit,
                )
            }
            Err(error) => fail_open_step_unknown(
                store,
                log,
                step,
                format!("重启后无法读取游戏登记：{}", error.message),
                emit,
            ),
        },
        KIND_DELETE_FINALIZE => {
            let mode = declared_delete_mode(&log.accepted.options).unwrap_or(DeleteMode::Portable);
            close_delete_finalize(
                service,
                store,
                &task_id,
                &step.step_id,
                &game_id,
                mode,
                emit,
            )
        }
        other => fail_open_step_unknown(
            store,
            log,
            step,
            format!("重启后遇到未知步骤类型 {other}，无法核对结果"),
            emit,
        ),
    }
}

/// 从已受理任务的 options 中取回不可变差异预览（previewId + previewDigest 仍须一致）。
fn restore_preview_from_task(data_dir: &Path, options: &Value) -> AppResult<RestorePlan> {
    let preview_id = options
        .get("previewId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .ok_or_else(|| preview_error("任务缺少有效的恢复预览标识，无法核对该恢复结果"))?;
    let preview_digest = options
        .get("previewDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| preview_error("任务缺少恢复预览摘要，无法核对该恢复结果"))?;
    load_restore_preview(data_dir, preview_id, preview_digest)
}

/// 读取恢复来源的本地快照清单，并确认它没有被替换（摘要必须等于计划/预览记录的 manifestSha256）。
fn load_restore_manifest(
    data_dir: &Path,
    game_id: &str,
    preview: &RestorePlan,
    options: &Value,
) -> AppResult<SnapshotManifest> {
    if options
        .get("cloudBindingId")
        .and_then(Value::as_str)
        .is_some()
    {
        let preview_id = options
            .get("previewId")
            .and_then(Value::as_str)
            .filter(|value| is_safe_segment(value))
            .ok_or_else(|| preview_error("任务缺少有效的恢复预览标识，无法核对云端恢复结果"))?;
        let manifest_path = preview_manifest_path(data_dir, preview_id);
        let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
            api_error(
                ERR_SNAPSHOT_NOT_FOUND,
                format!("无法读取云端恢复的已校验清单快照: {error}"),
                "REPLAN",
            )
        })?;
        if sha256_bytes(&manifest_bytes) != preview.manifest_sha256 {
            return Err(api_error(
                save_codes::RESTORE_PLAN_MISMATCH,
                "云端恢复的校验清单与预检摘要不一致，无法核对恢复结果",
                "REPLAN",
            ));
        }
        let manifest = parse_manifest(&manifest_bytes, &SaveLimits::default())?;
        if manifest.game_id != game_id || manifest.snapshot_id != preview.snapshot_id {
            return Err(api_error(
                save_codes::RESTORE_PLAN_MISMATCH,
                "恢复计划与云端清单归属不一致，无法核对恢复结果",
                "REPLAN",
            ));
        }
        return Ok(manifest);
    }
    let dir = snapshot_dir(data_dir, game_id, &preview.snapshot_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照清单: {error}"),
            "REPLAN",
        )
    })?;
    if sha256_bytes(&manifest_bytes) != preview.manifest_sha256 {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "本地快照清单在预检后发生变化（摘要不同），无法核对恢复结果",
            "REPLAN",
        ));
    }
    let manifest = parse_manifest(&manifest_bytes, &SaveLimits::default())?;
    if manifest.game_id != game_id || manifest.snapshot_id != preview.snapshot_id {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "恢复计划与本地快照清单不一致，无法核对恢复结果",
            "REPLAN",
        ));
    }
    Ok(manifest)
}

/// 只读最终事实核验：按清单/计划的目标映射逐文件核对，绝不写文件、绝不重放恢复。
fn verify_committed_restore_facts(
    data_dir: &Path,
    game_id: &str,
    preview: &RestorePlan,
    options: &Value,
) -> AppResult<()> {
    let manifest = load_restore_manifest(data_dir, game_id, preview, options)?;
    verify_restore_result(preview, &manifest)
}

/// 在途步骤（Intent）已提交 WAL 但最终事实不再等于快照：关闭步骤并结束为失败（可查询）。
fn fail_restore_intent_verification(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        error.code.as_str(),
        format!(
            "恢复结果核对失败：{}。未重复写入文件，请重新预检。",
            error.message
        ),
        "REPLAN",
    )
    .with_task_id(Some(task_id.to_owned()));
    let outcome = StepOutcome {
        failed_items: vec!["RESTORE_VERIFY_FINAL".to_owned()],
        detail: Some(json!({
            "finalVerification": "FAILED",
            "restoredFiles": 0,
            "rolledBack": false,
            "stateWritten": false,
        })),
        ..StepOutcome::default()
    };
    fail_step_then_finish(store, task_id, step_id, outcome, error, emit)
}

/// 已记录的 Completed 恢复步骤在重启后核对失败：不写 saveState，结束为失败并保留原错误信息。
fn fail_completed_restore_verification(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        error.code.as_str(),
        format!(
            "恢复结果核对失败：{}。未重复写入文件，请重新预检。",
            error.message
        ),
        "REPLAN",
    )
    .with_task_id(Some(task_id.to_owned()));
    mark_waiting_user(store, task_id, error, emit)?;
    finish_failed(store, task_id, emit)
}

/// WAL 状态为 Committed（或恢复流程确认已提交）时，先只读核对目标文件仍是清单内容，
/// 通过后才补记步骤完成；不通过则失败结束且不写 saveState、不重放恢复。
fn complete_committed_restore_from_journal(
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    rollback_dir: &Path,
    data_dir: &Path,
    game_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let task_id = log.task.task_id.as_str();
    let verified = (|| -> AppResult<()> {
        let preview = restore_preview_from_task(data_dir, &log.accepted.options)?;
        verify_committed_restore_facts(data_dir, game_id, &preview, &log.accepted.options)
    })();
    if let Err(error) = verified {
        return fail_restore_intent_verification(store, task_id, &step.step_id, error, emit);
    }
    complete_restored_step_from_journal(store, task_id, &step.step_id, rollback_dir, emit)
}

fn complete_restored_step_from_journal(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    rollback_dir: &Path,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let records = read_restore_journal(rollback_dir)?;
    let mut intents: HashMap<usize, (RestoreAction, Option<u64>, Option<u64>)> = HashMap::new();
    let mut applied: Vec<usize> = Vec::new();
    for record in &records {
        match record {
            JournalRecord::Intent {
                index,
                action,
                new_size,
                previous_size,
                ..
            } => {
                intents.insert(*index, (*action, *new_size, *previous_size));
            }
            JournalRecord::Applied { index } => applied.push(*index),
            _ => {}
        }
    }
    let mut restored_files = 0u64;
    let mut removed_bytes = 0u64;
    let mut replaced_or_created_bytes = 0u64;
    for index in &applied {
        if let Some((action, new_size, previous_size)) = intents.get(index) {
            match action {
                RestoreAction::Create | RestoreAction::Replace => {
                    restored_files = restored_files.saturating_add(1);
                    replaced_or_created_bytes =
                        replaced_or_created_bytes.saturating_add(new_size.unwrap_or(0));
                }
                RestoreAction::Delete => {
                    removed_bytes = removed_bytes.saturating_add(previous_size.unwrap_or(0));
                }
            }
        }
    }
    let outcome = StepOutcome {
        restored_files,
        removed_bytes,
        detail: Some(json!({
            "restoredFiles": restored_files,
            "restoredBytes": replaced_or_created_bytes,
            "removedBytes": removed_bytes,
            "verifiedAfterRestart": true,
            "committed": true,
            "backupDir": rollback_dir.to_string_lossy(),
        })),
        ..StepOutcome::default()
    };
    let event = store.complete_step(task_id, step_id, outcome, Utc::now())?;
    emit(event);
    Ok(())
}

// ---------------------------------------------------------------------------------------
// DELETE_GAME：PORTABLE 自删 / OFFICIAL 官方卸载器 -> 清理登记存档 -> 移除卡片
// ---------------------------------------------------------------------------------------

fn declared_delete_mode(options: &Value) -> AppResult<DeleteMode> {
    Ok(crate::game_delete::parse_request(options, false)?.mode)
}

fn stored_others(service: &Arc<Mutex<AppService>>, game_id: &str) -> AppResult<Vec<StoredGame>> {
    let guard = lock_service(service)?;
    Ok(guard
        .all_stored_games()
        .into_iter()
        .filter(|game| game.game_id != game_id)
        .collect())
}

/// 删除失败/中断后依据当前文件事实给出如实的 saveState（缺失→MISSING；部分→UNKNOWN）。
fn refresh_save_state_after_delete(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    planned_save_count: usize,
    install_directory: Option<&Path>,
) -> Option<SaveState> {
    match crate::game_delete::scan_save_candidates(
        data_dir,
        stored,
        others,
        Path::new(&stored.program_path),
        install_directory,
    ) {
        Ok(remaining) => {
            crate::game_delete::save_state_after_delete(stored, planned_save_count, remaining.len())
        }
        Err(_) => {
            if stored.save_state == SaveState::Unknown {
                None
            } else {
                Some(SaveState::Unknown)
            }
        }
    }
}

fn execute_delete_game(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let mode = match declared_delete_mode(&log.accepted.options) {
        Ok(mode) => mode,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    match mode {
        DeleteMode::Portable => execute_delete_portable(service, store, task_id, emit),
        DeleteMode::Official => execute_delete_official(service, store, task_id, emit),
    }
}

fn execute_delete_portable(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    let files_done = log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FILES && step.status == StepStatus::Completed);
    if !files_done {
        let data_dir = match read_data_dir(service) {
            Ok(dir) => dir,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let others = match stored_others(service, &game_id) {
            Ok(others) => others,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let analysis = match crate::game_delete::verify_delete_plan(
            &data_dir,
            &stored,
            &others,
            &log.accepted.options,
        ) {
            Ok(analysis) => analysis,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let step_id = next_step_id(&log.steps, "delete-game-files");
        let intent = json!({
            "mode": "PORTABLE",
            "gameId": game_id,
            "installDirectory": analysis.preview.install_directory,
            "deleteDigest": analysis.delete_digest,
            "candidates": analysis.candidates,
        });
        begin_step(store, task_id, &step_id, KIND_DELETE_FILES, intent, emit)?;
        let report =
            crate::game_delete::delete_candidates(&analysis.candidates, &analysis.prune_roots);
        let planned_save = analysis
            .candidates
            .iter()
            .filter(|candidate| candidate.scope == DeleteScope::Save)
            .count();
        if !report.all_removed() {
            if let Some(state) = refresh_save_state_after_delete(
                &data_dir,
                &stored,
                &others,
                planned_save,
                analysis.install_directory.as_deref(),
            ) {
                let _ = persist_save_state(service, &game_id, state);
            }
            let error = api_error(
                crate::game_delete::ERR_FILES_INCOMPLETE,
                format!(
                    "删除只完成了一部分：已删除 {} 个文件，仍有 {} 个文件（失败 {} 个）。卡片与登记保留，失败的删除不会自动重试",
                    report.deleted_files, report.remaining_files, report.failed.len()
                ),
                "CHECK_PERMISSIONS_THEN_REPLAN",
            );
            let outcome = StepOutcome {
                removed_bytes: report.deleted_bytes,
                failed_items: report
                    .failed
                    .iter()
                    .map(|failure| failure.path.clone())
                    .collect(),
                detail: Some(json!({
                    "mode": "PORTABLE",
                    "cardRemoved": false,
                    "plannedFiles": report.planned_files,
                    "plannedBytes": report.planned_bytes,
                    "deletedFiles": report.deleted_files,
                    "deletedBytes": report.deleted_bytes,
                    "remainingFiles": report.remaining_files,
                    "remainingBytes": report.remaining_bytes,
                    "failedFiles": report.failed,
                    "prunedDirs": report.pruned_dirs,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
        }
        if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Missing) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        let outcome = StepOutcome {
            removed_bytes: report.deleted_bytes,
            detail: Some(json!({
                "mode": "PORTABLE",
                "cardRemoved": false,
                "plannedFiles": report.planned_files,
                "plannedBytes": report.planned_bytes,
                "deletedFiles": report.deleted_files,
                "deletedBytes": report.deleted_bytes,
                "remainingFiles": report.remaining_files,
                "remainingBytes": report.remaining_bytes,
                "failedFiles": report.failed,
                "prunedDirs": report.pruned_dirs,
                "verified": true,
            })),
            ..StepOutcome::default()
        };
        complete_step(store, task_id, &step_id, outcome, emit)?;
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let step_id = next_step_id(&log.steps, "delete-game-finalize");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_DELETE_FINALIZE,
        json!({ "mode": "PORTABLE", "gameId": game_id }),
        emit,
    )?;
    close_delete_finalize(
        service,
        store,
        task_id,
        &step_id,
        &game_id,
        DeleteMode::Portable,
        emit,
    )
}

fn execute_delete_official(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    let uninstall_done = log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_UNINSTALL && step.status == StepStatus::Completed);
    if !uninstall_done {
        if log
            .steps
            .iter()
            .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
        {
            return finish_succeeded(store, task_id, emit);
        }
        let data_dir = match read_data_dir(service) {
            Ok(dir) => dir,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let others = match stored_others(service, &game_id) {
            Ok(others) => others,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let analysis = match crate::game_delete::verify_delete_plan(
            &data_dir,
            &stored,
            &others,
            &log.accepted.options,
        ) {
            Ok(analysis) => analysis,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let Some(uninstaller) = analysis.uninstaller_path.clone() else {
            return finish_failed_with(
                store,
                task_id,
                bad_input("OFFICIAL 计划缺少 uninstallerPath，请重新预检"),
                emit,
            );
        };
        let planned_save = analysis
            .candidates
            .iter()
            .filter(|candidate| candidate.scope == DeleteScope::Save)
            .count();
        let step_id = next_step_id(&log.steps, "delete-game-uninstall");
        let intent = json!({
            "mode": "OFFICIAL",
            "gameId": game_id,
            "uninstallerPath": analysis.preview.uninstaller_path,
            "installDirectory": analysis.preview.install_directory,
            "programPath": analysis.preview.program_path,
            "deleteDigest": analysis.delete_digest,
            "candidates": analysis.candidates,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_DELETE_UNINSTALL,
            intent,
            emit,
        )?;
        let runner = lock_service(service)?.official_runner.clone();
        // 只调用这一次。失败、启动失败、等待失败都直接失败收尾；不重试、不隐藏窗口。
        let result = runner.run(&uninstaller);
        if result.success() {
            let stored_after = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) => return finish_failed_with(store, task_id, error, emit),
            };
            let presence = crate::game_delete::program_presence(&stored_after);
            if presence != ProgramPresence::Absent {
                let error = api_error(
                    crate::game_delete::ERR_PROGRAM_REMAINS,
                    if presence == ProgramPresence::Present {
                        "官方卸载器已退出（即使退出码为 0），但游戏程序仍然存在；卡片、登记与本地存档全部保留，请检查卸载器是否真的完成卸载后重新预检"
                    } else {
                        "官方卸载器已退出，但无法确认游戏程序是否已消失；卡片、登记与本地存档全部保留，不会宣称已完全删除"
                    },
                    "CHECK_INSTALLATION",
                );
                let outcome = StepOutcome {
                    failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
                    launch_state: Some(
                        if presence == ProgramPresence::Present {
                            "EXITED_OK_PROGRAM_REMAINS"
                        } else {
                            "EXITED_OK_PROGRAM_STATE_UNKNOWN"
                        }
                        .to_owned(),
                    ),
                    detail: Some(json!({
                        "mode": "OFFICIAL",
                        "cardRemoved": false,
                        "saveFilesDeleted": false,
                        "programExists": presence == ProgramPresence::Present,
                        "programStateUnknown": presence == ProgramPresence::Unknown,
                        "uninstaller": result.detail(),
                        "uninstallerRunCount": 1,
                    })),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
            let outcome = StepOutcome {
                launch_state: Some("EXITED_OK".to_owned()),
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "programExists": false,
                    "uninstaller": result.detail(),
                    "uninstallerRunCount": 1,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
        } else {
            if let Ok(stored_after) = read_stored_game(service, &game_id) {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored_after,
                    &others,
                    planned_save,
                    analysis.install_directory.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
            }
            let (code, next, message) = match result.outcome {
                OfficialOutcome::ExitedNonZero => (
                    crate::game_delete::ERR_UNINSTALLER_FAILED,
                    "CHECK_INSTALLATION",
                    format!(
                        "官方卸载器以非零退出码 {:?} 结束；卡片与登记保留，GameHub 不会自动重新调用卸载器",
                        result.exit_code
                    ),
                ),
                OfficialOutcome::LaunchFailed => (
                    crate::game_delete::ERR_UNINSTALLER_NOT_STARTED,
                    "CHECK_UNINSTALLER",
                    "无法启动官方卸载器；卡片与登记保留，GameHub 不会自动重试".to_owned(),
                ),
                OfficialOutcome::WaitFailed => (
                    crate::game_delete::ERR_UNINSTALLER_UNKNOWN,
                    "CHECK_INSTALLATION",
                    "等待官方卸载器退出失败，卸载结果未知；卡片与登记保留，GameHub 不会自动重调第二次"
                        .to_owned(),
                ),
                OfficialOutcome::ExitedZero => unreachable!("handled as success"),
            };
            let message = match &result.message {
                Some(detail) => format!("{message}（{detail}）"),
                None => message,
            };
            let error = api_error(code, message, next);
            let outcome = StepOutcome {
                failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
                launch_state: Some(
                    match result.outcome {
                        OfficialOutcome::ExitedNonZero => "EXITED_NONZERO",
                        OfficialOutcome::LaunchFailed => "LAUNCH_FAILED",
                        OfficialOutcome::WaitFailed => "WAIT_FAILED",
                        OfficialOutcome::ExitedZero => "EXITED_ZERO",
                    }
                    .to_owned(),
                ),
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "uninstaller": result.detail(),
                    "uninstallerRunCount": 1,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
        }
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let step_id = next_step_id(&log.steps, "delete-game-finalize");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_DELETE_FINALIZE,
        json!({ "mode": "OFFICIAL", "gameId": game_id }),
        emit,
    )?;
    close_delete_finalize(
        service,
        store,
        task_id,
        &step_id,
        &game_id,
        DeleteMode::Official,
        emit,
    )
}

/// 收尾步骤（`KIND_DELETE_FINALIZE`）：移除卡片；OFFICIAL 还会先重新核对程序确实消失，
/// 重新扫描并删除登记的本地存档（卸载器可能已经删了一部分），写回如实的 saveState。
/// 本函数可被 `resumeTask` 的 `verify_open_step` 安全重入：卸载器步骤在此之前必须已完成，
/// 因此这里不会再次调用卸载器。
fn close_delete_finalize(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    game_id: &str,
    mode: DeleteMode,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => Some(stored),
        Err(error) if error.code == "GAME_NOT_FOUND" => None,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let Some(stored) = stored else {
        let outcome = StepOutcome {
            detail: Some(json!({
                "cardRemoved": true,
                "alreadyRemoved": true,
                "verifiedAfterRestart": true,
            })),
            ..StepOutcome::default()
        };
        complete_step(store, task_id, step_id, outcome, emit)?;
        return finish_succeeded(store, task_id, emit);
    };
    if mode == DeleteMode::Portable {
        // 文件已在上一步全部删除且 saveState 已写回；这里只移除卡片。写盘失败则保持 Intent
        // 并进入 WAITING_USER，resumeTask 只重试移除卡片，不重删任何文件。
        return match lock_service(service).and_then(|mut guard| guard.remove_game_record(game_id)) {
            Ok(()) => {
                let outcome = StepOutcome {
                    detail: Some(json!({ "mode": "PORTABLE", "cardRemoved": true })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, step_id, outcome, emit)?;
                finish_succeeded(store, task_id, emit)
            }
            Err(error) => mark_waiting_user(store, task_id, error, emit),
        };
    }
    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let others = match stored_others(service, game_id) {
        Ok(others) => others,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let process_check =
        lock_service(service).and_then(|mut guard| guard.ensure_action_process_available(game_id));
    if let Err(error) = process_check {
        let outcome = StepOutcome {
            failed_items: vec!["DELETE_GAME_FINALIZE".to_owned()],
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "saveFilesDeleted": false,
                "processStateCheck": error.code,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    let presence = crate::game_delete::program_presence(&stored);
    if presence != ProgramPresence::Absent {
        let error = api_error(
            crate::game_delete::ERR_PROGRAM_REMAINS,
            if presence == ProgramPresence::Present {
                "官方卸载器已退出（即使退出码为 0），但游戏程序仍然存在；卡片、登记与本地存档全部保留，不会宣称已完全删除"
            } else {
                "无法确认游戏程序是否已消失；卡片、登记与本地存档全部保留，不会宣称已完全删除"
            },
            "CHECK_INSTALLATION",
        );
        let outcome = StepOutcome {
            failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
            launch_state: Some(
                if presence == ProgramPresence::Present {
                    "PROGRAM_REMAINS"
                } else {
                    "PROGRAM_STATE_UNKNOWN"
                }
                .to_owned(),
            ),
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "saveFilesDeleted": false,
                "programExists": presence == ProgramPresence::Present,
                "programStateUnknown": presence == ProgramPresence::Unknown,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    let install_dir = log
        .accepted
        .options
        .get("installDirectory")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let fresh = match crate::game_delete::scan_save_candidates(
        &data_dir,
        &stored,
        &others,
        Path::new(&stored.program_path),
        install_dir.as_deref(),
    ) {
        Ok(files) => files,
        Err(error) => {
            let _ = persist_save_state(service, game_id, SaveState::Unknown);
            let outcome = StepOutcome {
                failed_items: vec!["OFFICIAL_SAVE_CLEANUP".to_owned()],
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "saveFilesDeleted": false,
                    "scanError": error.code,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
        }
    };
    let prune_roots = crate::game_delete::save_directory_prune_roots(&stored);
    let report = crate::game_delete::delete_candidates(&fresh, &prune_roots);
    if !report.all_removed() {
        if let Some(state) =
            crate::game_delete::save_state_for_remaining_files(&stored, report.remaining_files)
        {
            let _ = persist_save_state(service, game_id, state);
        }
        let error = api_error(
            crate::game_delete::ERR_FILES_INCOMPLETE,
            format!(
                "官方卸载器已退出且游戏程序已消失，但清理登记存档未完全成功：已删除 {} 个文件，仍有 {} 个文件（失败 {} 个）；卡片保留，失败的删除不会自动重试",
                report.deleted_files, report.remaining_files, report.failed.len()
            ),
            "CHECK_PERMISSIONS_THEN_REPLAN",
        );
        let outcome = StepOutcome {
            removed_bytes: report.deleted_bytes,
            failed_items: report
                .failed
                .iter()
                .map(|failure| failure.path.clone())
                .collect(),
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "programExists": false,
                "saveFilesDeleted": false,
                "plannedFiles": report.planned_files,
                "plannedBytes": report.planned_bytes,
                "deletedFiles": report.deleted_files,
                "deletedBytes": report.deleted_bytes,
                "remainingFiles": report.remaining_files,
                "remainingBytes": report.remaining_bytes,
                "failedFiles": report.failed,
                "prunedDirs": report.pruned_dirs,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
        if let Err(error) = persist_save_state(service, game_id, SaveState::Missing) {
            return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
        }
    }
    match lock_service(service).and_then(|mut guard| guard.remove_game_record(game_id)) {
        Ok(()) => {
            let outcome = StepOutcome {
                removed_bytes: report.deleted_bytes,
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": true,
                    "programExists": false,
                    "saveFilesDeleted": report.deleted_files,
                    "deletedBytes": report.deleted_bytes,
                    "remainingFiles": report.remaining_files,
                    "failedFiles": report.failed,
                    "prunedDirs": report.pruned_dirs,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, step_id, outcome, emit)?;
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => mark_waiting_user(store, task_id, error, emit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::CreatePlanInput;
    use crate::models::{LibraryFile, StoredAppearance, StoredGame, SCHEMA_VERSION};
    use tempfile::TempDir;

    #[test]
    fn automatic_backup_only_bypasses_another_games_pending_upload() {
        let mut task = TaskView {
            task_id: "pending".into(),
            game_id: "other".into(),
            request_id: "original".into(),
            binding_id: None,
            snapshot_id: None,
            action: "CLOUD_BACKUP".into(),
            state: TaskState::WaitingUser,
            seq: 1,
            progress: None,
            error: None,
            result: None,
        };
        let automatic = json!({"automatic": true});
        for state in [TaskState::Checking, TaskState::WaitingUser] {
            task.state = state;
            assert!(!blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &automatic
            ));
            assert!(blocks_action(
                &task,
                "other",
                JobAction::CloudBackup,
                &automatic
            ));
            assert!(blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &json!({})
            ));
            assert!(blocks_action(
                &task,
                "game",
                JobAction::DeleteGame,
                &automatic
            ));
        }
        for state in [
            TaskState::Accepted,
            TaskState::Running,
            TaskState::RollingBack,
        ] {
            task.state = state;
            assert!(blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &automatic
            ));
        }
        task.action = "DELETE_GAME".into();
        task.state = TaskState::WaitingUser;
        assert!(blocks_action(
            &task,
            "game",
            JobAction::CloudBackup,
            &automatic
        ));
        task.state = TaskState::Finished;
        assert!(!blocks_action(
            &task,
            "game",
            JobAction::CloudBackup,
            &automatic
        ));
    }

    struct Fixture {
        _tmp: TempDir,
        data_dir: PathBuf,
        saves: PathBuf,
        program: PathBuf,
        game_id: String,
        service: Arc<Mutex<AppService>>,
    }

    fn write_file(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    impl Fixture {
        fn new(save_files: &[(&str, &[u8])]) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            // Windows 的进程临时目录可能是 8.3 短名（C:\Users\RUNNER~1），业务侧会把
            // 路径展开成长名（C:\Users\runneradmin），两种写法指向同一目录却字符串不等。
            // 先把测试根目录展开成长名，跟真实机器上的行为保持一致。
            let root = dunce::canonicalize(tmp.path()).unwrap_or_else(|_| tmp.path().to_path_buf());
            let saves = root.join("Saves");
            fs::create_dir_all(&saves).unwrap();
            for (name, bytes) in save_files {
                write_file(&saves, name, bytes);
            }
            let program = root.join("Game").join("Demo.exe");
            write_file(&root, "Game/Demo.exe", b"MZ-gamehub-actions-test");
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let game_id = "game-test-fixture".to_owned();
            let stamp = "2026-12-25T12:00:00+08:00".to_owned();
            let library = LibraryFile {
                schema_version: SCHEMA_VERSION.to_owned(),
                next_sequence: 2,
                games: vec![StoredGame {
                    game_id: game_id.clone(),
                    revision: 1,
                    name: "夹具游戏".to_owned(),
                    program_path: program.to_string_lossy().into_owned(),
                    roots: vec![SaveRoot {
                        root_id: "root-1".to_owned(),
                        kind: RootKind::Directory,
                        path: saves.to_string_lossy().into_owned(),
                    }],
                    appearance: StoredAppearance::default(),
                    rules_version: 1,
                    save_state: SaveState::Local,
                    created_at: stamp.clone(),
                    updated_at: stamp,
                }],
            };
            crate::persistence::save_library(&data_dir, &library).unwrap();
            let service = Arc::new(Mutex::new(AppService::open_at(data_dir.clone())));
            Fixture {
                _tmp: tmp,
                data_dir,
                saves,
                program,
                game_id,
                service,
            }
        }

        fn reopen(&self) -> Arc<Mutex<AppService>> {
            Arc::new(Mutex::new(AppService::open_at(self.data_dir.clone())))
        }

        fn plan(
            &self,
            action: &str,
            snapshot_id: Option<&str>,
            options: Option<Value>,
        ) -> AppResult<PlanActionView> {
            let mut service = self.service.lock().unwrap();
            service.plan_action(PlanActionInput {
                game_id: self.game_id.clone(),
                action: action.to_owned(),
                binding_id: None,
                snapshot_id: snapshot_id.map(str::to_owned),
                options,
            })
        }

        fn accept(
            &self,
            plan: &PlanActionView,
            request_id: &str,
            confirmations: &[&str],
        ) -> AppResult<AcceptResult> {
            let mut service = self.service.lock().unwrap();
            service.accept_action(StartActionInput {
                plan_id: plan.plan.plan_id.clone(),
                request_id: request_id.to_owned(),
                confirmations: confirmations
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
            })
        }

        fn run_on(
            service: &Arc<Mutex<AppService>>,
            plan: &PlanActionView,
            request_id: &str,
            confirmations: &[&str],
        ) -> TaskView {
            let accepted = {
                let mut guard = service.lock().unwrap();
                guard
                    .accept_action(StartActionInput {
                        plan_id: plan.plan.plan_id.clone(),
                        request_id: request_id.to_owned(),
                        confirmations: confirmations
                            .iter()
                            .map(|value| (*value).to_owned())
                            .collect(),
                    })
                    .expect("accept action")
            };
            let mut events = Vec::new();
            run_action_task(service, &accepted.task.task_id, &mut |event| {
                events.push(event)
            });
            get_task_view(service, &accepted.task.task_id)
        }

        fn run(&self, plan: &PlanActionView, request_id: &str, confirmations: &[&str]) -> TaskView {
            Self::run_on(&self.service, plan, request_id, confirmations)
        }

        fn view(&self, task_id: &str) -> TaskView {
            get_task_view(&self.service, task_id)
        }

        fn tasks(&self) -> Vec<TaskView> {
            let guard = self.service.lock().unwrap();
            guard.job_store().unwrap().list_tasks().unwrap()
        }

        fn log(&self, task_id: &str) -> TaskLogView {
            let guard = self.service.lock().unwrap();
            guard.job_store().unwrap().get_task_log(task_id).unwrap()
        }

        fn backup_now(&self) -> (String, TaskView) {
            let plan = self.plan("BACKUP", None, None).expect("backup plan");
            let snapshot_id = plan
                .plan
                .options
                .get("snapshotId")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let task = self.run(&plan, &format!("req-backup-{}", Uuid::new_v4()), &[]);
            (snapshot_id, task)
        }
    }

    fn get_task_view(service: &Arc<Mutex<AppService>>, task_id: &str) -> TaskView {
        let mut guard = service.lock().unwrap();
        guard
            .get_task(GetTaskInput {
                task_id: task_id.to_owned(),
            })
            .unwrap()
    }

    fn detail(service: &Arc<Mutex<AppService>>, game_id: &str) -> GameDetail {
        let mut guard = service.lock().unwrap();
        guard
            .get_game(GetGameInput {
                game_id: game_id.to_owned(),
            })
            .unwrap()
            .game
    }

    fn list_summary(service: &Arc<Mutex<AppService>>, game_id: &str) -> GameSummary {
        let mut guard = service.lock().unwrap();
        guard
            .list_games()
            .unwrap()
            .games
            .into_iter()
            .find(|game| game.game_id == game_id)
            .unwrap()
    }

    #[test]
    fn plan_sizes_use_readable_binary_units() {
        assert_eq!(display_size(0), "0 B");
        assert_eq!(display_size(1023), "1023 B");
        assert_eq!(display_size(1024), "1.00 KiB");
        assert_eq!(display_size(1536), "1.50 KiB");
        assert_eq!(display_size(300 * 1024 * 1024), "300 MiB");
    }

    #[test]
    fn backup_creates_verified_local_snapshot_and_lists_it() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        assert_eq!(plan.plan.action, JobAction::Backup);
        assert_eq!(plan.message, "将 2 个文件（8 B）备份到本机，不上传网盘。");
        assert!(plan.plan.required_confirmations.is_empty());
        assert!(plan.plan.options.get("localOnly").and_then(Value::as_bool) == Some(true));
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, "req-backup-1", &[]).unwrap();
        assert!(accepted.created);
        assert_eq!(accepted.task.state, TaskState::Accepted);

        let mut events: Vec<TaskChangedEvent> = Vec::new();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        assert!(!events.is_empty());
        let mut last_seq = 0;
        for event in &events {
            assert!(event.seq > last_seq, "taskChanged seq must increase");
            last_seq = event.seq;
            assert_eq!(event.task_id, accepted.task.task_id);
            assert_eq!(event.action, "BACKUP");
        }
        let final_event = events.last().unwrap();
        assert_eq!(final_event.state, TaskState::Finished);
        assert_eq!(final_event.recoverable_error_code, None);

        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none());
        let result = task.result.unwrap();
        assert_eq!(result.completed_steps, vec!["backup-snapshot-1".to_owned()]);
        assert_eq!(result.retained_items, vec![snapshot_id.clone()]);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(result.removed_bytes, 0);

        let snapshot_dir = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id);
        assert!(snapshot_dir.join("save.zip").is_file());
        assert!(snapshot_dir.join("manifest.json").is_file());
        let info = verify_local_snapshot(&fx.data_dir, &fx.game_id, &snapshot_id).unwrap();
        assert_eq!(info.file_count, 2);
        assert_eq!(info.total_bytes, 8);
        assert_eq!(info.source, "LOCAL");

        let listed = fx
            .service
            .lock()
            .unwrap()
            .list_snapshots(ListSnapshotsInput {
                game_id: fx.game_id.clone(),
                binding_id: None,
            })
            .unwrap();
        assert_eq!(listed.snapshots.len(), 1);
        assert_eq!(listed.snapshots[0].snapshot_id, snapshot_id);
        assert_eq!(listed.snapshots[0].source, "LOCAL");

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::Local);
        assert_eq!(summary.cloud_state, CloudState::Disconnected);
        assert!(summary.allowed_actions.contains(&GameAction::Backup));
        assert!(summary.allowed_actions.contains(&GameAction::ClearLocal));
        assert!(summary.allowed_actions.contains(&GameAction::Restore));
        assert!(!summary.allowed_actions.contains(&GameAction::Offload));
        let game_detail = detail(&fx.service, &fx.game_id);
        assert_eq!(game_detail.allowed_actions, summary.allowed_actions);
        assert_eq!(game_detail.save_state, summary.save_state);

        // 原始存档没有被备份动作改动。
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"AAAA");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("slot2.dat")).unwrap(),
            b"BBBB"
        );

        // 同一个 requestId 重放返回原任务，不会创建第二个任务。
        let replay = fx.accept(&plan, "req-backup-1", &[]).unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task.task_id);
        assert_eq!(replay.task.state, TaskState::Finished);
        run_action_task(&fx.service, &task.task_id, &mut |_| {});
        assert_eq!(fx.tasks().len(), 1);
        assert_eq!(fx.tasks()[0].task_id, task.task_id);

        // 不同 requestId 重复提交同一个已受理计划：返回原任务并记录别名。
        let alias = fx.accept(&plan, "req-backup-alias", &[]).unwrap();
        assert!(!alias.created);
        assert_eq!(alias.task.task_id, task.task_id);
        assert_eq!(alias.original_request_id, "req-backup-1");
        let alias_request = fx
            .service
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_request("req-backup-alias")
            .unwrap();
        assert_eq!(alias_request.task_id, task.task_id);
        assert_eq!(alias_request.original_request_id, "req-backup-1");
        assert_eq!(fx.tasks().len(), 1);
    }

    #[test]
    fn backup_rejects_empty_save_without_creating_plan_or_task() {
        let fx = Fixture::new(&[]);
        let error = fx.plan("BACKUP", None, None).unwrap_err();
        assert_eq!(error.code, save_codes::SAVE_EMPTY);
        assert!(fx.tasks().is_empty());
        assert!(!fx.data_dir.join("snapshots").exists());
        let plans_dir = fx.data_dir.join("jobs").join("plans");
        let plan_count = fs::read_dir(&plans_dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        assert_eq!(plan_count, 0, "预检失败不能留下可用的计划");
    }

    #[test]
    fn clear_local_snapshots_recovery_and_undo_restores_local_state() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        assert!(plan.message.contains("在本机保存并校验副本，可撤销"));
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["CLEAR_LOCAL".to_owned()]
        );

        // 确认项不符必须被后端拒绝，而且不能产生任务。
        let wrong = fx.accept(&plan, "req-clear-1", &[]).unwrap_err();
        assert_eq!(wrong.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().is_empty());

        let clear_task = fx.run(&plan, "req-clear-1", &["CLEAR_LOCAL"]);
        assert_eq!(clear_task.state, TaskState::Finished);
        assert!(
            clear_task.error.is_none(),
            "clear should succeed: {:?}",
            clear_task.error
        );
        let result = clear_task.result.clone().unwrap();
        assert_eq!(
            result.completed_steps,
            vec!["clear-local-files-1".to_owned()]
        );
        assert_eq!(result.removed_bytes, 8);
        assert_eq!(result.failed_items, Vec::<String>::new());
        let recovery_id = result.retained_items[0].clone();
        assert!(recovery_id.starts_with("ghrec-"));
        assert!(!fx.saves.join("slot1.dat").exists());
        assert!(!fx.saves.join("nested").join("slot2.dat").exists());

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::NewGame);
        assert_eq!(summary.primary_action, PrimaryAction::StartNew);
        let game_detail = detail(&fx.service, &fx.game_id);
        assert_eq!(game_detail.save_state, SaveState::NewGame);
        assert_eq!(game_detail.primary_action, summary.primary_action);
        assert!(summary.allowed_actions.contains(&GameAction::StartNew));
        assert!(summary.allowed_actions.contains(&GameAction::UndoClear));
        assert!(summary.allowed_actions.contains(&GameAction::Backup));
        assert!(!summary.allowed_actions.contains(&GameAction::Launch));

        // 重启后 NEW_GAME 不会被普通刷新/重开降级成 LOCAL。
        let reopened = fx.reopen();
        let after_reopen = list_summary(&reopened, &fx.game_id);
        assert_eq!(after_reopen.save_state, SaveState::NewGame);
        assert_eq!(after_reopen.primary_action, PrimaryAction::StartNew);
        let reopened_clear = get_task_view(&reopened, &clear_task.task_id);
        assert_eq!(reopened_clear.state, TaskState::Finished);
        assert!(reopened_clear.error.is_none());

        let items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: false,
            })
            .unwrap();
        assert_eq!(items.items.len(), 1);
        assert_eq!(items.items[0].recovery_id, recovery_id);
        assert_eq!(
            items.items[0].task_id.as_deref(),
            Some(clear_task.task_id.as_str())
        );
        assert_eq!(items.items[0].file_count, 2);
        assert_eq!(items.items[0].total_bytes, 8);
        assert_eq!(items.items[0].status, RecoveryStatus::Available);

        // UNDO_CLEAR 必须带 recoveryId。
        let missing_id = fx.plan("UNDO_CLEAR", None, Some(json!({}))).unwrap_err();
        assert_eq!(missing_id.code, "RECOVERY_ID_REQUIRED");
        let undo_plan = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap();
        assert_eq!(
            undo_plan
                .plan
                .options
                .get("recoveryId")
                .and_then(Value::as_str),
            Some(recovery_id.as_str())
        );
        assert!(undo_plan.recovery.is_some());
        let undo_task = fx.run(&undo_plan, "req-undo-1", &[]);
        assert_eq!(undo_task.state, TaskState::Finished);
        assert!(
            undo_task.error.is_none(),
            "undo should succeed: {:?}",
            undo_task.error
        );
        let undo_result = undo_task.result.clone().unwrap();
        assert_eq!(undo_result.restored_files, 2);
        assert_eq!(
            undo_result.completed_steps,
            vec!["undo-clear-restore-1".to_owned()]
        );
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"AAAA");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("slot2.dat")).unwrap(),
            b"BBBB"
        );

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::Local);
        assert_eq!(summary.primary_action, PrimaryAction::Launch);
        assert!(summary.allowed_actions.contains(&GameAction::Launch));
        assert!(!summary.allowed_actions.contains(&GameAction::UndoClear));
        assert_eq!(
            detail(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );

        let items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: false,
            })
            .unwrap();
        assert!(
            items.items.is_empty(),
            "已撤销的恢复项不能再作为可恢复项列出"
        );
        let all_items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: true,
            })
            .unwrap();
        assert_eq!(all_items.items.len(), 1);
        assert_eq!(all_items.items[0].status, RecoveryStatus::Undone);

        // 已使用的令牌不能再次生成撤销计划。
        let reused = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap_err();
        assert_eq!(reused.code, ERR_RECOVERY_ALREADY_USED);
    }

    #[test]
    fn restore_previews_then_restores_only_snapshot_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("dir/b.dat", b"two")]);
        let (snapshot_id, _backup_task) = fx.backup_now();

        // 本地出现新进度、额外文件，并缺少一个快照文件。
        write_file(&fx.saves, "a.dat", b"ONE-new");
        write_file(&fx.saves, "extra.dat", b"extra");
        fs::remove_file(fx.saves.join("dir").join("b.dat")).unwrap();

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["REPLACE_LOCAL".to_owned()]
        );
        let preview = plan.restore_preview.clone().expect("preview");
        assert_eq!(preview.create_files, 1);
        assert_eq!(preview.replace_files, 1);
        assert_eq!(preview.delete_files, 0, "MERGE 策略不删除根内其它文件");
        assert_eq!(preview.items.len(), 2);
        assert_eq!(plan.snapshot.as_ref().unwrap().snapshot_id, snapshot_id);
        // 计划阶段不写目标存档。
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"ONE-new");
        assert_eq!(fs::read(fx.saves.join("extra.dat")).unwrap(), b"extra");

        let wrong = fx.accept(&plan, "req-restore-1", &[]).unwrap_err();
        assert_eq!(wrong.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().iter().all(|task| task.action == "BACKUP"));

        let task = fx.run(&plan, "req-restore-1", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "restore should succeed: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.completed_steps, vec!["restore-files-1".to_owned()]);
        assert_eq!(result.restored_files, 2);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("dir").join("b.dat")).unwrap(),
            b"two"
        );
        assert_eq!(fs::read(fx.saves.join("extra.dat")).unwrap(), b"extra");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // staging 与预览文件在任务结束后清理。
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap();
        assert!(!fx.data_dir.join("staging").join(preview_id).exists());

        // 旧进度被保留在回滚副本里（result.retainedItems 记录归档路径）。
        assert_eq!(result.retained_items, vec!["root-1/a.dat".to_owned()]);
    }

    #[test]
    fn restore_with_stale_preview_rejects_without_touching_local_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        // 预览之后用户又玩了一次：目标内容发生变化。
        write_file(&fx.saves, "a.dat", b"after-preview");
        write_file(&fx.saves, "new-local.dat", b"new-local");

        let task = fx.run(&plan, "req-restore-stale", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("stale restore must fail");
        assert_eq!(error.code, save_codes::RESTORE_PLAN_STALE);
        let result = task.result.clone().unwrap();
        // 预览在写入步骤开始前就被发现过期：没有步骤意图、没有写入目标。
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(result.restored_files, 0);
        assert_eq!(result.completed_steps, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"after-preview");
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        assert_eq!(
            fs::read(fx.saves.join("new-local.dat")).unwrap(),
            b"new-local"
        );

        // 过期/stale 之后重新预检可以得到新的计划并成功恢复。
        let fresh = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let task = fx.run(&fresh, "req-restore-fresh", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none(), "{:?}", task.error);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("new-local.dat")).unwrap(),
            b"new-local"
        );
    }

    #[test]
    fn restore_rejects_corrupt_snapshot_or_tampered_staging_before_writing() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        // 1) 篡改 staging：开始执行前再次校验 staging 必须失败且不碰目标。
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let staged_file = fx
            .data_dir
            .join("staging")
            .join(&preview_id)
            .join("root-1")
            .join("a.dat");
        fs::write(&staged_file, b"tampered").unwrap();
        let task = fx.run(&plan, "req-restore-tampered", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("tampered staging must fail");
        assert!(
            matches!(error.code.as_str(), "STAGING_CHANGED" | "STAGING_FAILED"),
            "unexpected code {}",
            error.code
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"local-new");
        assert_eq!(task.result.unwrap().restored_files, 0);

        // 2) 篡改本地快照归档：预检完整校验失败，不生成计划。
        let archive = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id)
            .join("save.zip");
        let mut bytes = fs::read(&archive).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&archive, &bytes).unwrap();
        let error = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap_err();
        assert!(
            error.code.contains("ARCHIVE")
                || error.code.contains("MANIFEST")
                || error.code.contains("SNAPSHOT"),
            "unexpected code {}",
            error.code
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"local-new");
    }

    #[test]
    fn restore_and_launch_launch_failure_reports_restored_not_launched() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        let plan = fx
            .plan("RESTORE_AND_LAUNCH", Some(&snapshot_id), None)
            .unwrap();
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["REPLACE_LOCAL".to_owned()]
        );
        let task = fx.run(&plan, "req-ral-1", &["REPLACE_LOCAL"]);
        // 夹具 exe 不是真实可执行程序：恢复必须完成，但启动失败必须如实结束。
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("launch failure must be visible");
        assert_eq!(error.code, ERR_LAUNCH_FAILED);
        assert_eq!(error.next, "RETRY_LAUNCH_ONLY");
        assert!(
            error.message.contains("已恢复") && error.message.contains("未启动"),
            "{}",
            error.message
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.launch_state, "NOT_LAUNCHED");
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.contains(&"LAUNCH".to_owned()));
        assert_eq!(result.completed_steps, vec!["restore-files-1".to_owned()]);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // 已经终态：resumeTask 不会重新恢复或再次启动。
        let resume_error = fx
            .service
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: task.task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(resume_error.code, jobs::ERR_TASK_STATE_CONFLICT);
        assert_eq!(fx.tasks().len(), 2, "backup + restore-and-launch");

        // 仅重试启动：调用 launchGame 不会再次执行恢复（存档内容保持已恢复内容）。
        write_file(&fx.saves, "a.dat", b"already-restored-and-playing");
        let launch_error = fx
            .service
            .lock()
            .unwrap()
            .launch_game(RequestInput {
                game_id: fx.game_id.clone(),
                request_id: "req-launch-retry".to_owned(),
            })
            .unwrap_err();
        assert_eq!(launch_error.code, "LAUNCH_FAILED");
        assert_eq!(
            fs::read(fx.saves.join("a.dat")).unwrap(),
            b"already-restored-and-playing",
            "重试启动不能再次覆盖已恢复/新产生的存档"
        );
    }

    #[test]
    fn offload_is_removed_and_uninstall_is_rejected_with_zero_side_effects() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let before: Vec<(PathBuf, Vec<u8>)> = vec![
            (
                fx.saves.join("a.dat"),
                fs::read(fx.saves.join("a.dat")).unwrap(),
            ),
            (
                fx.saves.join("b.dat"),
                fs::read(fx.saves.join("b.dat")).unwrap(),
            ),
        ];
        let jobs_dir = fx.data_dir.join("jobs");

        let offload = fx.plan("OFFLOAD", None, None).unwrap_err();
        assert_eq!(offload.code, ERR_OFFLOAD_REMOVED);
        assert_eq!(offload.next, "REPLAN");
        // 无绑定/未连接时 CLOUD_BACKUP 必须拒绝，且不留下计划、任务或文件副作用。
        let cloud_backup = fx.plan("CLOUD_BACKUP", None, None).unwrap_err();
        assert_eq!(cloud_backup.code, ERR_CLOUD_NOT_CONNECTED);
        assert_eq!(cloud_backup.next, "CONNECT_STORAGE");
        let uninstall = fx
            .plan("UNINSTALL", None, Some(json!({ "mode": "PORTABLE" })))
            .unwrap_err();
        assert_eq!(uninstall.code, ERR_UNINSTALL_NOT_AUTHORIZED);
        assert!(fx.tasks().is_empty());
        assert!(!fx.data_dir.join("snapshots").exists());
        assert!(!fx.data_dir.join("recovery").exists());
        let plan_count = fs::read_dir(jobs_dir.join("plans"))
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        assert_eq!(plan_count, 0);
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        assert!(fx.program.is_file());

        // 即使有人绕过 planAction 直接往 JobStore 塞入受控计划，accept_action 也拒绝受理。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        for action in [JobAction::Offload, JobAction::Uninstall] {
            let forged = store
                .create_plan(CreatePlanInput::new(&fx.game_id, action), Utc::now())
                .unwrap();
            let error = fx
                .service
                .lock()
                .unwrap()
                .accept_action(StartActionInput {
                    plan_id: forged.plan_id,
                    request_id: format!("req-forged-{}", action.as_str()),
                    confirmations: vec![],
                })
                .unwrap_err();
            let acceptable = match action {
                JobAction::Offload => error.code == ERR_OFFLOAD_REMOVED,
                JobAction::Uninstall => error.code == ERR_UNINSTALL_NOT_AUTHORIZED,
                _ => false,
            };
            assert!(
                acceptable,
                "unexpected code {} for {}",
                error.code,
                action.as_str()
            );
        }
        assert!(fx.tasks().is_empty());
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn legacy_offload_tasks_and_resume_never_delete_local_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("nested/b.dat", b"two")]);
        let before: Vec<(PathBuf, Vec<u8>)> = vec![
            (
                fx.saves.join("a.dat"),
                fs::read(fx.saves.join("a.dat")).unwrap(),
            ),
            (
                fx.saves.join("nested").join("b.dat"),
                fs::read(fx.saves.join("nested").join("b.dat")).unwrap(),
            ),
        ];
        let assert_local_untouched = |fx: &Fixture, before: &[(PathBuf, Vec<u8>)]| {
            for (path, bytes) in before {
                assert_eq!(&fs::read(path).unwrap(), bytes);
            }
            assert_eq!(
                list_summary(&fx.service, &fx.game_id).save_state,
                SaveState::Local
            );
            assert!(fx.program.is_file());
        };

        // 1) 旧版本已受理但尚未执行的 OFFLOAD 任务（绕过新 planAction/acceptAction 直接
        //    构造持久化记录）。直接 run_action_task 也绝不能调用删除。
        let accepted_task = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            let plan = store
                .create_plan(
                    CreatePlanInput::new(&fx.game_id, JobAction::Offload),
                    Utc::now(),
                )
                .unwrap();
            store
                .accept(
                    &plan.plan_id,
                    "req-legacy-accepted",
                    &[] as &[&str],
                    Utc::now(),
                )
                .unwrap()
                .task
                .task_id
        };
        let mut events = Vec::new();
        run_action_task(&fx.service, &accepted_task, &mut |event| events.push(event));
        let task = fx.view(&accepted_task);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().expect("legacy task must fail").code,
            ERR_OFFLOAD_REMOVED
        );
        assert!(task.result.unwrap().completed_steps.is_empty());
        assert_local_untouched(&fx, &before);

        // 2) 旧版本中断在“删除本地”步骤（Intent 已持久化）的 OFFLOAD 任务：模拟重启后
        //    走 resume_action_task，仍然只安全失败，不继续删除。
        let interrupted_task = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            let plan = store
                .create_plan(
                    CreatePlanInput::new(&fx.game_id, JobAction::Offload),
                    Utc::now(),
                )
                .unwrap();
            let task_id = store
                .accept(
                    &plan.plan_id,
                    "req-legacy-interrupted",
                    &[] as &[&str],
                    Utc::now(),
                )
                .unwrap()
                .task
                .task_id;
            store
                .transition_state(&task_id, TaskState::Running, Utc::now())
                .unwrap();
            store
                .begin_step(
                    &task_id,
                    "offload-remove-local-1",
                    "OFFLOAD_REMOVE",
                    Some(json!({ "gameId": fx.game_id, "source": "fresh-readback-evidence" })),
                    Utc::now(),
                )
                .unwrap();
            task_id
        };
        let reopened = fx.reopen();
        let mut events = Vec::new();
        resume_action_task(&reopened, &interrupted_task, &mut |event| {
            events.push(event)
        });
        let task = get_task_view(&reopened, &interrupted_task);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().expect("legacy resume must fail").code,
            ERR_OFFLOAD_REMOVED
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&interrupted_task)
            .unwrap();
        assert!(
            log.steps
                .iter()
                .any(|step| step.kind == "OFFLOAD_REMOVE" && step.status == StepStatus::Failed),
            "旧删除步骤只能被标记为失败，不能完成或重放"
        );
        assert_local_untouched(&fx, &before);
        // 再次 resume 已完成任务不会再执行任何步骤。
        let steps_before = log.steps.len();
        let mut events = Vec::new();
        resume_action_task(&reopened, &interrupted_task, &mut |event| {
            events.push(event)
        });
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&interrupted_task)
            .unwrap();
        assert_eq!(log.steps.len(), steps_before);
        assert_local_untouched(&fx, &before);
    }

    #[test]
    fn cloud_backup_plan_has_no_confirmations_and_failed_upload_keeps_local() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("nested/b.dat", b"two")]);
        // 隔离的可验证绑定记录：只指向回环地址，不读取/接触任何真实 OpenList。
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let binding_id = "binding-cloud-backup-test";
        let stamp = "2026-12-25T12:00:00+08:00";
        let binding = crate::cloud::StorageBindingRecord {
            binding_id: binding_id.to_owned(),
            provider: crate::cloud::BINDING_PROVIDER_ID.to_owned(),
            base_url: format!("http://127.0.0.1:{port}/dav"),
            test_prefix: "runs".to_owned(),
            label: "回环测试绑定".to_owned(),
            username: "gamehub-test".to_owned(),
            credential_file: format!("{binding_id}.dpapi"),
            created_at: stamp.to_owned(),
            verified_at: Some(stamp.to_owned()),
            last_checked_at: Some(stamp.to_owned()),
            last_error: None,
        };
        crate::cloud::save_bindings(
            &fx.data_dir,
            &crate::cloud::StorageBindingsFile {
                schema_version: crate::cloud::BINDINGS_SCHEMA_VERSION.to_owned(),
                active_binding_id: Some(binding_id.to_owned()),
                bindings: vec![binding],
            },
        )
        .unwrap();

        let policy = list_summary(&fx.service, &fx.game_id);
        assert!(policy.allowed_actions.contains(&GameAction::CloudBackup));
        assert!(!policy.allowed_actions.contains(&GameAction::Offload));

        let plan = fx.plan("CLOUD_BACKUP", None, None).unwrap();
        assert_eq!(plan.plan.action, JobAction::CloudBackup);
        assert!(plan
            .message
            .contains("上传至「回环测试绑定」并校验，保留本地存档"));
        assert!(plan.plan.required_confirmations.is_empty());
        assert_eq!(plan.plan.binding_id.as_deref(), Some(binding_id));
        assert_eq!(plan.plan.options["localOnly"], json!(false));
        assert!(plan.plan.options["snapshotId"].as_str().is_some());
        let accepted = fx.accept(&plan, "req-cloud-backup-test", &[]).unwrap();
        assert!(accepted.created);

        // 没有隔离凭据文件时上传必须失败，不能把任务标成成功；本地文件/状态保持不变。
        let mut events = Vec::new();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_some(),
            "未准备隔离凭据的上传不能成功: {:?}",
            task.result
        );
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("b.dat")).unwrap(),
            b"two"
        );
        let log = fx.log(&accepted.task.task_id);
        assert!(
            log.steps.iter().all(|step| !step.kind.contains("REMOVE")),
            "CLOUD_BACKUP 执行链里不应存在任何 REMOVE 步骤"
        );
    }

    #[test]
    fn plan_expiry_confirmation_mismatch_and_request_conflict_are_backend_enforced() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        // 过期计划：直接指向 1 秒前的过期时间；从未被受理过。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        let expired = store
            .create_plan(
                CreatePlanInput {
                    game_id: fx.game_id.clone(),
                    action: JobAction::Backup,
                    binding_id: None,
                    snapshot_id: None,
                    options: json!({ "snapshotId": format!("snap-{}", Uuid::new_v4()), "localOnly": true }),
                    required_confirmations: vec![],
                    allowed_cleanup: vec![],
                    expires_at: Some(Utc::now() - chrono::Duration::seconds(1)),
                    target_fingerprint: None,
                },
                Utc::now(),
            )
            .unwrap();
        drop(store);
        let error = fx
            .service
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: expired.plan_id,
                request_id: "req-expired".to_owned(),
                confirmations: vec![],
            })
            .unwrap_err();
        assert_eq!(error.code, jobs::ERR_PLAN_EXPIRED);
        assert!(fx.tasks().is_empty());

        // 计划有效期之外，确认项 / requestId 冲突都由后端强制。
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let conflict_plan = fx.plan("BACKUP", None, None).unwrap();
        assert!(conflict_plan.plan.plan_id != plan.plan.plan_id);
        let first = fx.run(&plan, "req-idem-1", &[]);
        assert_eq!(first.state, TaskState::Finished);
        assert!(first.error.is_none());

        // 同一个 requestId 换参数（换了计划）必须被拒绝，原任务不受影响。
        let conflict = fx.accept(&conflict_plan, "req-idem-1", &[]).unwrap_err();
        assert_eq!(conflict.code, jobs::ERR_REQUEST_CONFLICT);
        assert_eq!(conflict.task_id.as_deref(), Some(first.task_id.as_str()));
        assert_eq!(fx.tasks().len(), 1);
        assert_eq!(
            fx.view(&first.task_id).result.unwrap().completed_steps,
            first.result.unwrap().completed_steps
        );
    }

    #[test]
    fn failed_backup_is_not_reported_as_success() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        // 预先把输出目录占成非空，模拟快照写出阶段失败。
        let output = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id);
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("junk.txt"), b"occupied").unwrap();

        let task = fx.run(&plan, "req-backup-fail", &[]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("failed backup must carry error");
        assert_eq!(error.code, save_codes::SNAPSHOT_OUTPUT_NOT_EMPTY);
        let result = task.result.clone().unwrap();
        assert!(result.completed_steps.is_empty());
        assert!(result.failed_items.contains(&"CREATE_SNAPSHOT".to_owned()));
        let log = fx.log(&task.task_id);
        assert!(log
            .steps
            .iter()
            .any(|step| step.status == StepStatus::Failed));
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // 失败后可以重新预检并成功备份。
        fs::remove_dir_all(&output).unwrap();
        let retry = fx.plan("BACKUP", None, None).unwrap();
        let retry_task = fx.run(&retry, "req-backup-retry", &[]);
        assert_eq!(retry_task.state, TaskState::Finished);
        assert!(retry_task.error.is_none());
    }

    #[test]
    fn cancel_task_refuses_open_intent_and_cancels_only_safe_conservative_tasks() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx.accept(&plan, "req-cancel-1", &["CLEAR_LOCAL"]).unwrap();
        let task_id = accepted.task.task_id.clone();
        // 直接写入步骤意图，模拟进程在步骤开始后崩溃。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        store
            .begin_step(
                &task_id,
                "clear-local-files-1",
                KIND_CLEAR,
                Some(json!({ "gameId": fx.game_id, "recoveryRoot": recovery_dir(&fx.data_dir, &fx.game_id).to_string_lossy() })),
                Utc::now(),
            )
            .unwrap();
        // 运行中的任务不能安全取消。
        let running_cancel = fx
            .service
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(running_cancel.code, ERR_TASK_CANNOT_CANCEL);

        // 重启后：带未确认步骤的任务转 CHECKING，取消必须被拒绝且不能谎报已取消。
        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let open_cancel = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(open_cancel.code, ERR_TASK_CANNOT_CANCEL);
        let still = get_task_view(&reopened, &task_id);
        assert_eq!(still.state, TaskState::Checking);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        // resumeTask 只做核对：没有清空恢复包 → 判定未完成并结束失败，绝不重放删除。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let resumed = get_task_view(&reopened, &task_id);
        assert_eq!(resumed.state, TaskState::Finished);
        let error = resumed
            .error
            .clone()
            .expect("unknown clear outcome must fail");
        assert_eq!(error.code, jobs::RECOVERY_STEP_OUTCOME_UNKNOWN);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert!(!fx.data_dir.join("recovery").exists());
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // 无步骤、重启后转 CHECKING 的任务：取消是安全的，且不产生任何副作用。
        let plan2 = {
            let mut guard = reopened.lock().unwrap();
            guard
                .plan_action(PlanActionInput {
                    game_id: fx.game_id.clone(),
                    action: "BACKUP".to_owned(),
                    binding_id: None,
                    snapshot_id: None,
                    options: None,
                })
                .unwrap()
        };
        let accepted2 = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: plan2.plan.plan_id.clone(),
                request_id: "req-cancel-safe".to_owned(),
                confirmations: vec![],
            })
            .unwrap();
        let reopened2 = fx.reopen();
        let checking2 = get_task_view(&reopened2, &accepted2.task.task_id);
        assert_eq!(checking2.state, TaskState::Checking);
        let cancelled = reopened2
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: accepted2.task.task_id.clone(),
            })
            .unwrap();
        assert_eq!(cancelled.state, TaskState::Finished);
        assert_eq!(cancelled.error.unwrap().code, "TASK_CANCELLED");
        let snapshot_id = plan2
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap();
        assert!(!fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(snapshot_id)
            .exists());
    }

    #[test]
    fn restart_resume_verifies_committed_restore_and_finishes_without_replaying() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx
            .accept(&plan, "req-restore-resume", &["REPLACE_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();

        // 模拟 worker 已经完成文件恢复并写坏在“步骤结果落盘之前”，随后进程崩溃。
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": fx.data_dir.join("rollback").join(&task_id).to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        execute_restore(&preview, &staged, &rollback_dir).unwrap();
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let mut prepare = reopened.lock().unwrap();
        let prepared = prepare
            .prepare_resume(&TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap();
        assert_eq!(prepared.state, TaskState::Checking);
        drop(prepare);
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "resume after committed restore should succeed: {:?}",
            finished.error
        );
        let result = finished.result.clone().unwrap();
        assert_eq!(result.restored_files, 1);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        // 只有恢复步骤一次，没有生成“重放恢复”的第二个步骤。
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(
            log.steps
                .iter()
                .filter(|step| step.kind == KIND_RESTORE)
                .count(),
            1
        );
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    #[test]
    fn restart_resume_completes_pending_state_persist_only() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx
            .accept(&plan, "req-clear-resume", &["CLEAR_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        // 模拟：清空已经成功、恢复令牌已记录，但在把 saveState 写回 library.json 前崩溃。
        let stored = fx.service.lock().unwrap().stored_game(&fx.game_id).unwrap();
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        let result = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(&task_id, "clear-local-files-1", KIND_CLEAR, Some(json!({ "gameId": fx.game_id, "recoveryRoot": recovery_root.to_string_lossy() })), Utc::now())
                .unwrap();
            let mut probe = ExclusiveOpenProbe;
            clear_local(
                &stored.roots,
                &recovery_root,
                &SaveLimits::default(),
                &mut probe,
            )
            .unwrap()
        };
        write_recovery_sidecar(&result.backup_dir, &task_id, &fx.game_id).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "clear-local-files-1",
                    StepOutcome {
                        retained_items: vec![result.token.as_str().to_owned()],
                        removed_bytes: result.cleared_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
            store
                .mark_waiting_user(
                    &task_id,
                    api_error(ERR_STATE_PERSIST_FAILED, "模拟状态写回失败", "RETRY_TASK"),
                    Utc::now(),
                )
                .unwrap();
        }
        assert!(!fx.saves.join("a.dat").exists());

        let reopened = fx.reopen();
        let waiting = get_task_view(&reopened, &task_id);
        assert_eq!(waiting.state, TaskState::WaitingUser);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "state-only resume must succeed: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(
            log.steps
                .iter()
                .filter(|step| step.kind == KIND_CLEAR)
                .count(),
            1
        );
        assert!(
            !fx.saves.join("a.dat").exists(),
            "resume 不能再次清空或重放文件操作"
        );
        assert!(fx
            .data_dir
            .join("recovery")
            .join(&fx.game_id)
            .join(result.token.as_str())
            .exists());
    }

    #[test]
    fn restart_resume_with_no_steps_runs_remaining_safe_backup_once() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, "req-backup-resume", &[]).unwrap();
        // 没来得及写任何步骤意图就崩溃。
        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &accepted.task.task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let mut events = Vec::new();
        resume_action_task(&reopened, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        let finished = get_task_view(&reopened, &accepted.task.task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "resume should complete the not-yet-started backup: {:?}",
            finished.error
        );
        assert!(fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id)
            .join("save.zip")
            .is_file());
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&accepted.task.task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
        // 再调用一次 resumeTask：已完成任务被拒绝，不会重复执行。
        let err = reopened
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: accepted.task.task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(err.code, jobs::ERR_TASK_STATE_CONFLICT);
    }

    #[test]
    fn spawned_worker_emits_task_changed_events_until_finished() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let accepted = fx.accept(&plan, "req-spawn-1", &[]).unwrap();
        let events: Arc<Mutex<Vec<TaskChangedEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let handle = spawn_task_worker(
            Arc::clone(&fx.service),
            accepted.task.task_id.clone(),
            move |event| {
                sink.lock().unwrap().push(event);
            },
        )
        .expect("spawn worker");
        handle.join().expect("worker thread joins");
        let events = events.lock().unwrap().clone();
        assert!(
            events.len() >= 2,
            "accept -> running -> finished events expected"
        );
        assert_eq!(events.first().unwrap().state, TaskState::Running);
        assert_eq!(events.last().unwrap().state, TaskState::Finished);
        for pair in events.windows(2) {
            assert!(pair[1].seq > pair[0].seq);
        }
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none());
    }

    #[test]
    fn restore_failure_midway_rolls_back_already_replaced_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"A-new");
        write_file(&fx.saves, "b.dat", b"B-new");
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        // b.dat 只读，让它在 a.dat 已被替换之后失败，触发 saves::restore 的逆序回滚。
        let blocked = fx.saves.join("b.dat");
        let mut permissions = fs::metadata(&blocked).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&blocked, permissions).unwrap();
        let task = fx.run(&plan, "req-restore-rollback", &["REPLACE_LOCAL"]);
        let mut permissions = fs::metadata(&blocked).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&blocked, permissions).unwrap();

        let error = task
            .error
            .clone()
            .expect("mid-restore failure must be visible");
        assert!(
            error.code == save_codes::RESTORE_APPLY_FAILED
                || error.code == save_codes::RESTORE_VERIFY_FAILED
                || error.code == save_codes::RESTORE_ROLLBACK_FAILED,
            "unexpected code {}",
            error.code
        );
        if error.code == save_codes::RESTORE_ROLLBACK_FAILED {
            // 回滚未完成时任务必须停在等待用户，保留步骤意图与回滚日志供 resumeTask 继续。
            assert_eq!(task.state, TaskState::WaitingUser);
            assert!(task.result.is_none());
        } else {
            assert_eq!(task.state, TaskState::Finished);
            let result = task.result.clone().unwrap();
            assert_eq!(result.restored_files, 0, "失败的任务不能统计为已恢复");
            // 回滚完成：两个目标都应回到恢复前的内容。
            assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"A-new");
            assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"B-new");
            assert!(result.failed_items.contains(&"RESTORE_FILES".to_owned()));
        }
        let log = fx.log(&task.task_id);
        assert!(log.steps.iter().any(|step| step.kind == KIND_RESTORE));
    }

    #[cfg(windows)]
    #[test]
    fn restore_and_launch_spawns_registered_program_only_after_restore() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");
        // 用一个仓库外的系统小工具当“可执行程序”的临时副本（只放在 tempfile 夹具里，不接触真实游戏）。
        let system_root = std::env::var_os("SystemRoot").map(PathBuf::from);
        let Some(system_root) = system_root else {
            return;
        };
        let source = system_root.join("System32").join("where.exe");
        if !source.is_file() {
            return;
        }
        fs::copy(&source, &fx.program).unwrap();

        let plan = fx
            .plan("RESTORE_AND_LAUNCH", Some(&snapshot_id), None)
            .unwrap();
        let task = fx.run(&plan, "req-ral-ok", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "restore-and-launch should succeed: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.launch_state, "LAUNCHED");
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.is_empty());
        assert_eq!(
            result.completed_steps,
            vec!["restore-files-1".to_owned(), "launch-game-1".to_owned()]
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let log = fx.log(&task.task_id);
        assert_eq!(log.steps.len(), 2);
        assert_eq!(log.steps[0].kind, KIND_RESTORE);
        assert_eq!(log.steps[1].kind, KIND_LAUNCH);
        assert!(log
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed));
    }

    #[test]
    fn action_contracts_round_trip_with_camel_case_json() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let value = serde_json::to_value(&plan).unwrap();
        for key in [
            "planId",
            "gameId",
            "action",
            "options",
            "requiredConfirmations",
            "allowedCleanup",
            "createdAt",
            "expiresAt",
            "restorePreview",
            "message",
        ] {
            assert!(
                value.get(key).is_some(),
                "plan view is missing {key}: {value}"
            );
        }
        assert_eq!(value["action"], json!("BACKUP"));
        assert_eq!(value["restorePreview"], json!(null));
        assert_eq!(value["snapshot"], json!(null));
        assert_eq!(value["recovery"], json!(null));
        assert!(value["requiredConfirmations"].is_array());
        assert!(value["allowedCleanup"].is_array());

        // TS 侧传来的 camelCase 输入能按契约反序列化。
        let parsed: PlanActionInput = serde_json::from_value(json!({
            "gameId": "g1",
            "action": "CLEAR_LOCAL",
            "bindingId": null,
            "snapshotId": null,
            "options": {},
        }))
        .unwrap();
        assert_eq!(parsed.game_id, "g1");
        assert_eq!(parsed.action, "CLEAR_LOCAL");
        let start: StartActionInput = serde_json::from_value(json!({
            "requestId": "request-1",
            "planId": "plan-1",
            "confirmations": ["CLEAR_LOCAL"],
        }))
        .unwrap();
        assert_eq!(start.request_id, "request-1");
        assert_eq!(start.confirmations, vec!["CLEAR_LOCAL".to_owned()]);

        // 任务事件依然带齐 taskChanged 所需字段（含 recoverableErrorCode）。
        let accepted = fx.accept(&plan, "req-contract-1", &[]).unwrap();
        let event = TaskChangedEvent::from_task_view(&accepted.task);
        let event_value = serde_json::to_value(&event).unwrap();
        for key in [
            "taskId",
            "gameId",
            "bindingId",
            "snapshotId",
            "seq",
            "recoverableErrorCode",
            "action",
            "state",
        ] {
            assert!(event_value.get(key).is_some(), "taskChanged missing {key}");
        }
        assert_eq!(event_value["action"], json!("BACKUP"));
        assert_eq!(event_value["state"], json!("ACCEPTED"));
    }

    #[test]
    fn a_second_request_is_busy_while_a_task_is_active_and_launch_is_blocked() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan_a = fx.plan("BACKUP", None, None).unwrap();
        let plan_b = fx.plan("BACKUP", None, None).unwrap();
        let first = fx.accept(&plan_a, "req-active-a", &[]).unwrap();
        assert!(first.created);
        assert_eq!(first.task.state, TaskState::Accepted);

        // 新请求（包括另一个游戏的入口）在首版全局互斥下必须得到忙碌，而不是悄悄受理。
        let busy = fx.accept(&plan_b, "req-active-b", &[]).unwrap_err();
        assert_eq!(busy.code, jobs::ERR_TASK_BUSY);
        assert_eq!(busy.task_id.as_deref(), Some(first.task.task_id.as_str()));
        let plan_while_busy = fx.plan("CLEAR_LOCAL", None, None).unwrap_err();
        assert_eq!(plan_while_busy.code, jobs::ERR_TASK_BUSY);
        assert_eq!(fx.tasks().len(), 1);

        // 同一 requestId 的重放仍然返回原任务（不会被忙碌误伤）。
        let replay = fx.accept(&plan_a, "req-active-a", &[]).unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, first.task.task_id);

        // 有未结束任务时不能直接启动游戏。
        let launch_error = fx
            .service
            .lock()
            .unwrap()
            .launch_game(RequestInput {
                game_id: fx.game_id.clone(),
                request_id: "req-launch-busy".to_owned(),
            })
            .unwrap_err();
        assert_eq!(launch_error.code, jobs::ERR_TASK_BUSY);

        // 让第一个任务结束后，先前已预检的第二个计划才能被受理。
        let mut events = Vec::new();
        run_action_task(&fx.service, &first.task.task_id, &mut |event| {
            events.push(event)
        });
        assert_eq!(fx.view(&first.task.task_id).state, TaskState::Finished);
        let second = fx.accept(&plan_b, "req-active-b", &[]).unwrap();
        assert!(second.created);
        assert_ne!(second.task.task_id, first.task.task_id);
    }

    #[test]
    fn plan_for_old_roots_is_rejected_after_registration_changes() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let extra = fx._tmp.path().join("ExtraSaves");
        fs::create_dir_all(&extra).unwrap();
        fs::write(extra.join("x.dat"), b"x").unwrap();
        let mut library = crate::persistence::load_library(&fx.data_dir).unwrap();
        library.games[0].revision += 1;
        library.games[0].roots.push(SaveRoot {
            root_id: "root-2".to_owned(),
            kind: RootKind::Directory,
            path: extra.to_string_lossy().into_owned(),
        });
        crate::persistence::save_library(&fx.data_dir, &library).unwrap();

        let reopened = fx.reopen();
        let error = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: plan.plan.plan_id.clone(),
                request_id: "req-stale-target".to_owned(),
                confirmations: vec![],
            })
            .unwrap_err();
        assert_eq!(error.code, "PLAN_TARGET_CHANGED");
        assert!(!reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .list_tasks()
            .unwrap()
            .iter()
            .any(|task| task.request_id == "req-stale-target"));
        // 新预检按新的登记根集生成计划，可以正常受理。
        let fresh = {
            let mut guard = reopened.lock().unwrap();
            guard
                .plan_action(PlanActionInput {
                    game_id: fx.game_id.clone(),
                    action: "BACKUP".to_owned(),
                    binding_id: None,
                    snapshot_id: None,
                    options: None,
                })
                .unwrap()
        };
        let accepted = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: fresh.plan.plan_id.clone(),
                request_id: "req-fresh-target".to_owned(),
                confirmations: vec![],
            })
            .unwrap();
        assert!(accepted.created);
    }

    /// 造出“清空后从快照恢复、WAL 已 Committed、步骤仍为 Intent、重启后可用 resumeTask 核对”的现场。
    fn setup_committed_restore_after_clear(
        fx: &Fixture,
        request_id: &str,
    ) -> (String, String, PathBuf) {
        let (snapshot_id, backup_task) = fx.backup_now();
        assert!(backup_task.error.is_none());
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(
            &clear_plan,
            &format!("req-clear-setup-{}", Uuid::new_v4()),
            &["CLEAR_LOCAL"],
        );
        assert!(
            clear_task.error.is_none(),
            "setup clear failed: {:?}",
            clear_task.error
        );
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, request_id, &["REPLACE_LOCAL"]).unwrap();
        let task_id = accepted.task.task_id.clone();
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": rollback_dir.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        execute_restore(&preview, &staged, &rollback_dir).unwrap();
        (task_id, snapshot_id, rollback_dir)
    }

    #[test]
    fn cancel_refuses_checking_clear_with_completed_step_and_resume_only_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx
            .accept(&plan, "req-cancel-completed-clear", &["CLEAR_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        // 模拟 worker：清空成功且 complete_step 已落盘，但在写 saveState=NEW_GAME 前进程崩溃。
        let stored = {
            let mut guard = fx.service.lock().unwrap();
            guard.reap_processes();
            guard.stored_game(&fx.game_id).unwrap()
        };
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        let result = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "clear-local-files-1",
                    KIND_CLEAR,
                    Some(json!({
                        "gameId": fx.game_id,
                        "recoveryRoot": recovery_root.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
            let mut probe = ExclusiveOpenProbe;
            clear_local(
                &stored.roots,
                &recovery_root,
                &SaveLimits::default(),
                &mut probe,
            )
            .unwrap()
        };
        write_recovery_sidecar(&result.backup_dir, &task_id, &fx.game_id).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "clear-local-files-1",
                    StepOutcome {
                        retained_items: vec![result.token.as_str().to_owned()],
                        removed_bytes: result.cleared_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert!(!fx.saves.join("a.dat").exists());

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let log_before = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log_before.steps.len(), 1);
        assert_eq!(log_before.steps[0].status, StepStatus::Completed);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // 已有 Completed 副作用步骤：取消必须被拒，任务保持 CHECKING，状态不被误写。
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // resume 只把 saveState 写回 NEW_GAME 并结束，不再次清空/生成第二份恢复包。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "state-only resume must succeed: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(!fx.saves.join("a.dat").exists());
        assert!(!fx.saves.join("b.dat").exists());
        let bundles = scan_recovery_bundles(&recovery_root);
        assert_eq!(bundles.len(), 1, "resume 不能再次清空生成第二份恢复包");
        let log_after = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log_after.steps.len(), 1);
        assert_eq!(log_after.steps[0].status, StepStatus::Completed);
        let result = finished.result.clone().unwrap();
        assert_eq!(
            result.completed_steps,
            vec!["clear-local-files-1".to_owned()]
        );
        assert_eq!(result.removed_bytes, 6);
    }

    #[test]
    fn cancel_refuses_checking_restore_with_completed_step_and_resume_verifies_then_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(
            &clear_plan,
            &format!("req-clear-{}", Uuid::new_v4()),
            &["CLEAR_LOCAL"],
        );
        assert!(clear_task.error.is_none());
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx
            .accept(&plan, "req-completed-restore", &["REPLACE_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": rollback_dir.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let outcome = execute_restore(&preview, &staged, &rollback_dir).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "restore-files-1",
                    StepOutcome {
                        restored_files: outcome.restored_files,
                        removed_bytes: outcome.removed_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );

        // resume 先只读核对最终文件事实，再写 LOCAL 并成功；不重放恢复。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "completed restore resume must succeed after verification: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let journal = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "不能出现第二次恢复的 WAL"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    #[test]
    fn cancel_refuses_checking_undo_with_completed_step_and_resume_only_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(&clear_plan, "req-clear-undo", &["CLEAR_LOCAL"]);
        assert!(clear_task.error.is_none());
        let recovery_id = clear_task.result.clone().unwrap().retained_items[0].clone();
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let undo_plan = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap();
        let accepted = fx.accept(&undo_plan, "req-undo-completed", &[]).unwrap();
        let task_id = accepted.task.task_id.clone();
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "undo-clear-restore-1",
                    KIND_UNDO,
                    Some(json!({
                        "recoveryId": recovery_id,
                        "recoveryRoot": recovery_root.to_string_lossy(),
                        "gameId": fx.game_id,
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let token = RecoveryToken::parse(&recovery_id).unwrap();
        let undo_result = undo_clear(&recovery_root, &token).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "undo-clear-restore-1",
                    StepOutcome {
                        restored_files: undo_result.restored_files,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "undo resume must succeed after verification: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
        assert!(recovery_root.join(&recovery_id).exists());
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_was_deleted_after_commit() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-deleted");
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        let journal_before = read_restore_journal(&rollback_dir).unwrap();
        assert!(journal_before
            .iter()
            .any(|record| matches!(record, JournalRecord::Committed { .. })));
        // WAL 已提交之后，目标文件被删除（普通文件变化，不需要伪造快照）。
        fs::remove_file(fx.saves.join("a.dat")).unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("deleted restored file must fail final verification");
        assert_eq!(error.code, save_codes::RESTORE_VERIFY_FAILED);
        assert_eq!(error.next, "REPLAN");
        let result = finished.result.clone().unwrap();
        assert!(result
            .failed_items
            .contains(&"RESTORE_VERIFY_FINAL".to_owned()));
        assert_eq!(result.completed_steps, Vec::<String>::new());
        assert_eq!(result.restored_files, 0);

        // 不得写 LOCAL、不得重写用户文件、不得重放恢复。
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(!fx.saves.join("a.dat").exists());
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        let journal_after = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal_after
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "失败核对后不能再次执行恢复"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Failed);
        assert_eq!(
            log.steps[0].outcome.as_ref().unwrap().failed_items,
            vec!["RESTORE_VERIFY_FINAL".to_owned()]
        );
        // 终态之后 resumeTask 不能再重跑。
        let again = reopened
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(again.code, jobs::ERR_TASK_STATE_CONFLICT);
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_was_modified_after_commit() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-modified");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        // WAL 已提交之后，用户/游戏写入了另一版内容（长度与摘要都不同）。
        write_file(&fx.saves, "a.dat", b"user-new-progress");
        let expected_bytes = fs::read(fx.saves.join("a.dat")).unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("modified restored file must fail final verification");
        assert_eq!(error.code, save_codes::RESTORE_VERIFY_FAILED);
        assert!(error.message.contains("指纹不匹配"), "{}", error.message);
        let result = finished.result.clone().unwrap();
        assert!(result
            .failed_items
            .contains(&"RESTORE_VERIFY_FINAL".to_owned()));
        assert_eq!(result.completed_steps, Vec::<String>::new());
        // 不覆盖用户新内容、不写 LOCAL、不重放恢复。
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), expected_bytes);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        let journal_after = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal_after
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_became_a_directory() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (task_id, _snapshot_id, _rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-type-change");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        // 类型变化：已恢复文件的位置被替换成同名目录。
        fs::remove_file(fx.saves.join("a.dat")).unwrap();
        fs::create_dir(fx.saves.join("a.dat")).unwrap();
        fs::write(fx.saves.join("a.dat").join("junk.txt"), b"junk").unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("type change must fail final verification");
        assert!(
            error.code == save_codes::RESTORE_TARGET_KIND_MISMATCH
                || error.code == save_codes::RESTORE_TARGET_CONFLICT
                || error.code == save_codes::RESTORE_VERIFY_FAILED,
            "unexpected code {}",
            error.code
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(fx.saves.join("a.dat").is_dir());
        assert_eq!(
            fs::read(fx.saves.join("a.dat").join("junk.txt")).unwrap(),
            b"junk"
        );
    }

    #[test]
    fn resume_accepts_committed_restore_when_targets_still_match_after_clear() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-ok");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "unchanged committed restore must still succeed: {:?}",
            finished.error
        );
        let result = finished.result.clone().unwrap();
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.is_empty());
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let journal = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "正例也只能执行一次恢复"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    // -----------------------------------------------------------------------------------
    // DELETE_GAME（全部只在 tempfile 夹具目录内操作；不启动真实卸载器/真实游戏）
    // -----------------------------------------------------------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeOfficialRunner {
        calls: Arc<AtomicUsize>,
        behavior:
            Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync + 'static>,
    }

    impl crate::game_delete::OfficialUninstaller for FakeOfficialRunner {
        fn run(&self, uninstaller: &Path) -> crate::game_delete::OfficialRunResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.behavior)(uninstaller)
        }
    }

    fn official_fixture() -> (Fixture, PathBuf) {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        let uninstaller = fx.program.parent().unwrap().join("unins000.exe");
        fs::write(&uninstaller, b"MZ-fake-official-uninstaller").unwrap();
        (fx, uninstaller)
    }

    fn seed_cloud_backup(data_dir: &Path, game_id: &str) {
        use crate::cloud::{
            record_cloud_snapshots, save_bindings, CloudSnapshotInfo, CloudSnapshotSource,
            StorageBindingRecord, StorageBindingsFile, BINDINGS_SCHEMA_VERSION,
        };
        let binding_id = "binding-delete-test";
        let stamp = "2026-12-25T20:00:00+08:00".to_owned();
        let record = StorageBindingRecord {
            binding_id: binding_id.to_owned(),
            provider: "webdav-loopback".to_owned(),
            base_url: "http://127.0.0.1:5244/dav".to_owned(),
            test_prefix: "runs".to_owned(),
            label: "删除测试绑定".to_owned(),
            username: "gamehub-t01".to_owned(),
            credential_file: format!("{binding_id}.dpapi"),
            created_at: stamp.clone(),
            verified_at: Some(stamp.clone()),
            last_checked_at: Some(stamp),
            last_error: None,
        };
        save_bindings(
            data_dir,
            &StorageBindingsFile {
                schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
                active_binding_id: Some(binding_id.to_owned()),
                bindings: vec![record],
            },
        )
        .unwrap();
        let snapshot = CloudSnapshotInfo {
            snapshot_id: "snap-cloud-1".to_owned(),
            game_id: game_id.to_owned(),
            game_name: "夹具游戏".to_owned(),
            parent_id: None,
            created_at: "2026-12-25T12:00:00Z".to_owned(),
            file_count: 1,
            total_bytes: 4,
            archive_size: 64,
            manifest_sha256: "a".repeat(64),
            archive_sha256: "b".repeat(64),
            binding_id: binding_id.to_owned(),
            source: CloudSnapshotSource::Cloud,
        };
        record_cloud_snapshots(data_dir, binding_id, game_id, None, vec![snapshot]).unwrap();
    }

    fn portable_delete_options(fx: &Fixture) -> Value {
        json!({
            "mode": "PORTABLE",
            "installDirectory": fx.program.parent().unwrap().to_string_lossy(),
        })
    }

    fn official_delete_options(uninstaller: &Path) -> Value {
        json!({
            "mode": "OFFICIAL",
            "uninstallerPath": uninstaller.to_string_lossy(),
        })
    }

    #[test]
    fn delete_game_portable_removes_install_and_saves_but_keeps_backups_and_replays() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let game_dir = fx.program.parent().unwrap().to_path_buf();
        let program_len = fs::metadata(&fx.program).unwrap().len();
        write_file(&game_dir, "data.bin", b"asset");
        write_file(&game_dir, "nested/config.ini", b"setting");
        let snapshot_marker = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join("snap-keep")
            .join("save.zip");
        fs::create_dir_all(snapshot_marker.parent().unwrap()).unwrap();
        fs::write(&snapshot_marker, b"LOCAL-SNAPSHOT").unwrap();
        let recovery_marker = fx
            .data_dir
            .join("recovery")
            .join(&fx.game_id)
            .join("ghrec-keep")
            .join("recovery.json");
        fs::create_dir_all(recovery_marker.parent().unwrap()).unwrap();
        fs::write(&recovery_marker, b"LOCAL-RECOVERY").unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let preview = plan
            .delete_preview
            .clone()
            .expect("deletePreview must be present");
        assert_eq!(preview.mode, DeleteMode::Portable);
        assert_eq!(preview.install_handled_by, "GAMEHUB");
        assert_eq!(
            preview.required_confirmations,
            vec![
                "DELETE_GAME".to_owned(),
                "DELETE_WITHOUT_CLOUD_BACKUP".to_owned()
            ]
        );
        assert!(!preview.has_cloud_backup);
        assert_eq!(preview.install_candidates.len(), 3);
        assert_eq!(preview.save_candidates.len(), 2);
        assert_eq!(preview.total_files, 5);
        assert_eq!(
            preview.total_bytes,
            program_len + 5 + 7 + 4 + 4,
            "program + data.bin + config.ini + two save files"
        );
        assert!(preview.blockers.is_empty());
        assert!(preview
            .warnings
            .iter()
            .any(|warning| warning.code == crate::game_delete::WARN_NO_CLOUD_BACKUP));
        assert!(preview
            .install_candidates
            .iter()
            .all(
                |candidate| candidate.scope == DeleteScope::Install && candidate.root_id.is_none()
            ));
        assert!(preview
            .save_candidates
            .iter()
            .all(|candidate| candidate.scope == DeleteScope::Save && candidate.root_id.is_some()));

        // 计划阶段无任何副作用。
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        assert!(fx.tasks().is_empty());
        assert_eq!(fs::read(&snapshot_marker).unwrap(), b"LOCAL-SNAPSHOT");
        assert_eq!(
            fx.service.lock().unwrap().list_games().unwrap().games.len(),
            1
        );

        let missing = fx
            .accept(&plan, "req-delete-missing-confirm", &["DELETE_GAME"])
            .unwrap_err();
        assert_eq!(missing.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().is_empty());

        let task = fx.run(
            &plan,
            "req-delete-portable",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.removed_bytes, preview.total_bytes);
        assert!(result.failed_items.is_empty());
        assert!(!fx.program.exists());
        assert!(!game_dir.exists());
        assert!(!fx.saves.exists());
        assert_eq!(fs::read(&snapshot_marker).unwrap(), b"LOCAL-SNAPSHOT");
        assert_eq!(fs::read(&recovery_marker).unwrap(), b"LOCAL-RECOVERY");
        assert!(fx.data_dir.join("library.json").is_file());
        let listed = fx.service.lock().unwrap().list_games().unwrap();
        assert!(listed.games.is_empty());
        let gone = fx
            .service
            .lock()
            .unwrap()
            .get_game(GetGameInput {
                game_id: fx.game_id.clone(),
            })
            .unwrap_err();
        assert_eq!(gone.code, "GAME_NOT_FOUND");

        // 原 requestId 重放：同一个已完成任务，不产生第二个任务或副作用。
        let replay = fx
            .accept(
                &plan,
                "req-delete-portable",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task.task_id);
        assert_eq!(replay.task.state, TaskState::Finished);
        run_action_task(&fx.service, &task.task_id, &mut |_| {});
        assert_eq!(fx.tasks().len(), 1);
        // 卡片已移除后，同一个计划换新的 requestId 不能再次删除。
        let again = fx
            .accept(
                &plan,
                "req-delete-portable-new",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(again.code, "GAME_NOT_FOUND");
    }

    #[test]
    fn delete_game_with_confirmed_cloud_backup_only_requires_delete_game() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        seed_cloud_backup(&fx.data_dir, &fx.game_id);
        let cloud_index = fx.data_dir.join("storage").join("cloud_index.json");
        let cloud_before = fs::read(&cloud_index).unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let preview = plan.delete_preview.clone().unwrap();
        assert!(preview.has_cloud_backup);
        assert_eq!(preview.cloud_backup_snapshot_count, 1);
        assert_eq!(
            preview.required_confirmations,
            vec!["DELETE_GAME".to_owned()]
        );
        assert!(preview
            .warnings
            .iter()
            .all(|warning| warning.code != crate::game_delete::WARN_NO_CLOUD_BACKUP));

        let extra = fx
            .accept(
                &plan,
                "req-delete-extra-confirm",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(extra.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        let task = fx.run(&plan, "req-delete-with-cloud", &["DELETE_GAME"]);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        assert_eq!(fs::read(&cloud_index).unwrap(), cloud_before);
        assert!(fx
            .service
            .lock()
            .unwrap()
            .list_games()
            .unwrap()
            .games
            .is_empty());
    }

    #[test]
    fn delete_game_portable_plan_is_stale_after_any_candidate_change() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        let game_dir = fx.program.parent().unwrap().to_path_buf();
        let options = portable_delete_options(&fx);
        let plan = fx.plan("DELETE_GAME", None, Some(options.clone())).unwrap();
        write_file(&game_dir, "added.bin", b"NEW");
        let error = fx
            .accept(
                &plan,
                "req-delete-stale-plan",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(error.code, crate::game_delete::ERR_PLAN_STALE);
        assert!(fx.tasks().is_empty());
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());

        let fresh = fx.plan("DELETE_GAME", None, Some(options)).unwrap();
        let accepted = fx
            .accept(
                &fresh,
                "req-delete-stale-run",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        fs::write(fx.saves.join("slot1.dat"), b"CHANGED").unwrap();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |_| {});
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_PLAN_STALE)
        );
        assert!(fx.program.is_file());
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"CHANGED");
        assert_eq!(
            fx.service.lock().unwrap().list_games().unwrap().games.len(),
            1
        );
    }

    #[test]
    fn delete_game_portable_partial_failure_keeps_card_and_reports_truth() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("slot2.dat", b"BBBB")]);
        let program_len = fs::metadata(&fx.program).unwrap().len();
        let locked = fx.saves.join("slot2.dat");
        // Keep an exclusive (no sharing) handle open so Windows refuses to delete this file
        // with a sharing violation while the rest of the candidates can be deleted.
        use std::os::windows::fs::OpenOptionsExt;
        let lock_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-partial",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_FILES_INCOMPLETE)
        );
        assert!(!fx.program.exists(), "deletable program file was removed");
        assert!(!fx.saves.join("slot1.dat").exists());
        assert!(locked.is_file(), "read-only save file must remain");
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Missing);
        assert_eq!(
            game.save_state,
            SaveState::Unknown,
            "partially deleted saves must not still claim LOCAL"
        );
        let result = task.result.clone().unwrap();
        assert!(result
            .failed_items
            .iter()
            .any(|item| item.ends_with("slot2.dat")));
        assert_eq!(result.removed_bytes, program_len + 4);

        drop(lock_handle);
    }

    #[test]
    fn delete_game_official_success_runs_once_then_clears_saves_and_card() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|exe: &Path| {
                let dir = exe.parent().unwrap().to_path_buf();
                fs::remove_file(dir.join("Demo.exe")).unwrap();
                crate::game_delete::OfficialRunResult {
                    outcome: OfficialOutcome::ExitedZero,
                    exit_code: Some(0),
                    message: None,
                    duration_ms: 1,
                }
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });

        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let preview = plan.delete_preview.clone().unwrap();
        assert_eq!(preview.mode, DeleteMode::Official);
        assert_eq!(preview.install_handled_by, "OFFICIAL_UNINSTALLER");
        assert_eq!(
            preview.uninstaller_path.as_deref(),
            Some(uninstaller.to_string_lossy().as_ref())
        );
        assert_eq!(preview.install_candidates.len(), 2);
        assert_eq!(preview.save_candidates.len(), 1);
        assert!(preview.blockers.is_empty());

        let task = fx.run(
            &plan,
            "req-delete-official-ok",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "official runner called exactly once"
        );
        assert!(!fx.program.exists());
        assert!(!fx.saves.exists());
        assert!(
            uninstaller.is_file(),
            "GameHub must not delete the uninstaller itself"
        );
        assert!(fx
            .service
            .lock()
            .unwrap()
            .list_games()
            .unwrap()
            .games
            .is_empty());
        let log = fx.log(&task.task_id);
        assert!(log
            .steps
            .iter()
            .any(|step| step.kind == KIND_DELETE_UNINSTALL));
        assert!(log
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed));
    }

    #[test]
    fn delete_game_official_failure_keeps_card_and_never_retries() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| crate::game_delete::OfficialRunResult {
                outcome: OfficialOutcome::ExitedNonZero,
                exit_code: Some(5),
                message: None,
                duration_ms: 1,
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-official-fail",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_UNINSTALLER_FAILED)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(fx.program.is_file());
        assert!(uninstaller.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        // 重放原 request 不重调卸载器。
        let replay = fx
            .accept(
                &plan,
                "req-delete-official-fail",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        assert!(!replay.created);
        run_action_task(&fx.service, &replay.task.task_id, &mut |_| {});
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(fx.tasks().len(), 1);
    }

    #[test]
    fn delete_game_official_exit_zero_but_program_remains_keeps_card_and_saves() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| crate::game_delete::OfficialRunResult {
                outcome: OfficialOutcome::ExitedZero,
                exit_code: Some(0),
                message: None,
                duration_ms: 1,
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-official-remains",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_PROGRAM_REMAINS)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        assert_eq!(
            task.result.unwrap().launch_state,
            "EXITED_OK_PROGRAM_REMAINS"
        );
    }

    #[test]
    fn delete_game_official_interrupted_intent_never_reinvokes_uninstaller() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| {
                panic!("fake official runner must not be invoked after an interrupted intent")
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let accepted = fx
            .accept(
                &plan,
                "req-delete-official-interrupted",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        let options = plan.plan.options.clone();
        {
            let guard = fx.service.lock().unwrap();
            let store = guard.job_store().unwrap();
            let intent = json!({
                "mode": "OFFICIAL",
                "gameId": fx.game_id,
                "uninstallerPath": options["uninstallerPath"],
                "installDirectory": options["installDirectory"],
                "programPath": options["programPath"],
                "deleteDigest": options["deleteDigest"],
                "candidates": options["deleteCandidates"],
            });
            store
                .begin_step(
                    &task_id,
                    "delete-game-uninstall-1",
                    KIND_DELETE_UNINSTALL,
                    Some(intent),
                    Utc::now(),
                )
                .unwrap();
            store
                .mark_waiting_user(
                    &task_id,
                    api_error("SIMULATED_CRASH", "模拟卸载器调用中断", "RETRY_TASK"),
                    Utc::now(),
                )
                .unwrap();
        }
        let reopened = fx.reopen();
        resume_action_task(&reopened, &task_id, &mut |_| {});
        let task = get_task_view(&reopened, &task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(jobs::RECOVERY_STEP_OUTCOME_UNKNOWN)
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "an unrecorded official uninstaller outcome must never be retried automatically"
        );
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&reopened, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Failed);
    }
}
