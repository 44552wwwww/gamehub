//! T10 本地原语：`clear_local` / `undo_clear` / `remove_local_after_verified`。
//!
//! 三个入口相互独立，不共享“无条件删除器”：
//! * `clear_local`：先完整备份并核验，再逐文件复核指纹/占用后删除，返回恢复令牌与备份位置。
//! * `undo_clear`：只接受 `clear_local` 生成且与恢复包记录匹配的令牌；不会覆盖新进度。
//! * `remove_local_after_verified`：只接受外部完整回读验证证据结构，并重新核对本地文件指纹
//!   和占用假设；任何不一致/失败都保留原件（预检通过前不删除任何文件）。

use crate::error::{ApiError, AppResult};
use crate::models::{RootKind, SaveRoot};
use crate::saves::codes;
use crate::saves::manifest::SnapshotFile;
use crate::saves::scan::{scan_roots, ScannedSave};
use crate::saves::util::{
    copy_regular_file_verified, ensure_directory, fail, hash_file, is_link_like,
    is_safe_relative_path, is_sha256_hex, is_valid_root_id, join_relative_path,
    normalize_absolute_path, write_new_file_atomic, SaveLimits,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const CLEAR_RECORD_SCHEMA_VERSION: &str = "1.0";
const CLEAR_RECORD_FILE: &str = "recovery.json";
const CLEAR_FILES_SUBDIR: &str = "files";

fn now_rfc3339() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

/// 清空时生成的恢复令牌（不透明字符串，`ghrec-<uuid>`）。只能通过 `clear_local` 生成或
/// `RecoveryToken::parse` 校验格式；`undo_clear` 还要求它与恢复包内记录完全一致。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecoveryToken(String);

impl RecoveryToken {
    pub fn generate() -> Self {
        Self(format!("ghrec-{}", Uuid::new_v4()))
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        let Some(rest) = value.strip_prefix("ghrec-") else {
            return fail(
                codes::RECOVERY_TOKEN_INVALID,
                "恢复令牌格式无效",
                "CHECK_RECOVERY",
            );
        };
        if rest.len() != 36
            || !rest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            || Uuid::parse_str(rest).is_err()
        {
            return fail(
                codes::RECOVERY_TOKEN_INVALID,
                "恢复令牌格式无效",
                "CHECK_RECOVERY",
            );
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RecoveryToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::str::FromStr for RecoveryToken {
    type Err = ApiError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

/// 文件占用探测。`Ok(true)` 仅当可以确认当前未被其他程序占用；`Ok(false)` 或 `Err`
/// 都表示“占用或无法确认”，调用方必须保留原件。可在测试/服务层注入。
pub trait OccupancyProbe {
    fn is_unoccupied(&mut self, path: &Path) -> AppResult<bool>;
}

/// 最保守默认：永远回答“占用/无法确认”，在未接入真实探测前禁止删除。
pub struct DenyAllOccupancyProbe;

impl OccupancyProbe for DenyAllOccupancyProbe {
    fn is_unoccupied(&mut self, _path: &Path) -> AppResult<bool> {
        Ok(false)
    }
}

/// 独占打开探测：能独占打开则视为未占用；任何打开失败都视为占用/无法确认。
pub struct ExclusiveOpenProbe;

impl OccupancyProbe for ExclusiveOpenProbe {
    fn is_unoccupied(&mut self, path: &Path) -> AppResult<bool> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let opened = fs::OpenOptions::new().read(true).share_mode(0).open(path);
            Ok(opened.is_ok())
        }
        #[cfg(not(windows))]
        {
            let opened = fs::OpenOptions::new().read(true).write(true).open(path);
            Ok(opened.is_ok())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClearRootRecord {
    root_id: String,
    kind: RootKind,
    path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClearBundleRecord {
    schema_version: String,
    token: String,
    created_at: String,
    roots: Vec<ClearRootRecord>,
    files: Vec<SnapshotFile>,
    total_bytes: u64,
    undone_at: Option<String>,
}

/// `clear_local` 成功后的结果：恢复令牌 + 备份位置。
#[derive(Debug, Clone)]
pub struct ClearResult {
    pub token: RecoveryToken,
    /// 调用方传入的恢复根目录（规范化后），令牌是其下子目录名。
    pub recovery_root: PathBuf,
    /// 本事务的备份/恢复包目录：`recovery_root/{token}`，内含 `recovery.json` 与 `files/`。
    pub backup_dir: PathBuf,
    pub cleared_files: u64,
    pub cleared_bytes: u64,
    pub files: Vec<SnapshotFile>,
}

/// `undo_clear` 成功后的结果。
#[derive(Debug, Clone)]
pub struct UndoClearResult {
    pub token: RecoveryToken,
    pub restored_files: u64,
    pub restored_bytes: u64,
    pub already_present_files: u64,
    pub backup_dir: PathBuf,
}

fn backup_path_for(files_root: &Path, root_id: &str, path: &str) -> PathBuf {
    join_relative_path(&files_root.join(root_id), path)
}

fn backup_path(files_root: &Path, file: &SnapshotFile) -> PathBuf {
    backup_path_for(files_root, &file.root_id, &file.path)
}

fn write_clear_record(bundle_dir: &Path, record: &ClearBundleRecord) -> AppResult<()> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|error| {
        ApiError::new(
            codes::CLEAR_RECOVERY_FAILED,
            format!("无法序列化恢复记录: {error}"),
            "KEEP_LOCAL",
        )
    })?;
    write_new_file_atomic(&bundle_dir.join(CLEAR_RECORD_FILE), &bytes).map_err(|error| {
        ApiError::new(
            codes::CLEAR_RECOVERY_FAILED,
            format!("无法写入恢复记录: {error}"),
            "KEEP_LOCAL",
        )
    })
}

fn read_clear_record(bundle_dir: &Path) -> AppResult<ClearBundleRecord> {
    let path = bundle_dir.join(CLEAR_RECORD_FILE);
    let bytes = fs::read(&path).map_err(|error| {
        ApiError::new(
            codes::RECOVERY_BUNDLE_INVALID,
            format!("无法读取恢复记录 {}: {error}", path.display()),
            "CHECK_RECOVERY",
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        ApiError::new(
            codes::RECOVERY_BUNDLE_INVALID,
            format!("恢复记录损坏: {error}"),
            "CHECK_RECOVERY",
        )
    })
}

fn validate_clear_record(record: &ClearBundleRecord, token: &RecoveryToken) -> AppResult<()> {
    let invalid =
        |message: &str| ApiError::new(codes::RECOVERY_BUNDLE_INVALID, message, "CHECK_RECOVERY");
    if record.schema_version != CLEAR_RECORD_SCHEMA_VERSION {
        return Err(invalid("不支持的恢复记录版本"));
    }
    if record.token != token.as_str() {
        return Err(ApiError::new(
            codes::RECOVERY_TOKEN_INVALID,
            "恢复令牌与恢复包不匹配",
            "CHECK_RECOVERY",
        ));
    }
    if record.roots.is_empty() || record.files.is_empty() {
        return Err(invalid("恢复记录为空"));
    }
    let mut roots: HashMap<&str, &ClearRootRecord> = HashMap::new();
    let mut root_ids_lower: HashSet<String> = HashSet::new();
    for root in &record.roots {
        if !is_valid_root_id(&root.root_id) || !root_ids_lower.insert(root.root_id.to_lowercase()) {
            return Err(invalid("恢复记录的 rootId 重复或不合法"));
        }
        let path = Path::new(&root.path);
        if !path.is_absolute() || root.path.to_lowercase().contains("..") {
            return Err(invalid("恢复记录的原始根路径不合法"));
        }
        roots.insert(root.root_id.as_str(), root);
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    let mut file_root_counts: HashMap<&str, u64> = HashMap::new();
    for file in &record.files {
        let Some(root) = roots.get(file.root_id.as_str()) else {
            return Err(invalid("恢复记录引用了未登记的根"));
        };
        if !is_safe_relative_path(&file.path) || !is_sha256_hex(&file.sha256) {
            return Err(invalid("恢复记录的文件路径或摘要不合法"));
        }
        if root.kind == RootKind::File {
            if file.path != "content" {
                return Err(invalid("单文件根的恢复路径必须为 content"));
            }
            *file_root_counts.entry(file.root_id.as_str()).or_insert(0) += 1;
        }
        if !seen.insert(format!("{}/{}", file.root_id, file.path).to_lowercase()) {
            return Err(invalid("恢复记录存在重复文件条目"));
        }
        total = total
            .checked_add(file.size)
            .ok_or_else(|| invalid("恢复记录字节数溢出"))?;
    }
    if total != record.total_bytes {
        return Err(invalid("恢复记录总字节数不自洽"));
    }
    for root in &record.roots {
        if root.kind == RootKind::File
            && file_root_counts
                .get(root.root_id.as_str())
                .copied()
                .unwrap_or(0)
                != 1
        {
            return Err(invalid("单文件根必须且只能有一条文件记录"));
        }
    }
    Ok(())
}

/// 清空本地登记根：先完整备份并核验（记录 + 每个备份文件），再重新扫描/探测占用，
/// 最后逐文件复核指纹后删除。任何一步失败都不会删除未通过预检的文件；若删除中途失败，
/// 会尝试用备份把已删文件放回，失败时返回 `CLEAR_ROLLBACK_FAILED` 并保留恢复令牌。
pub fn clear_local(
    roots: &[SaveRoot],
    recovery_root: &Path,
    limits: &SaveLimits,
    probe: &mut dyn OccupancyProbe,
) -> AppResult<ClearResult> {
    let scanned = scan_roots(roots, limits)?;
    clear_scanned(roots, recovery_root, limits, probe, scanned)
}

pub(crate) fn clear_scanned(
    roots: &[SaveRoot],
    recovery_root: &Path,
    limits: &SaveLimits,
    probe: &mut dyn OccupancyProbe,
    scanned: ScannedSave,
) -> AppResult<ClearResult> {
    let recovery = normalize_absolute_path(recovery_root).map_err(|_| {
        ApiError::new(
            codes::CLEAR_RECOVERY_FAILED,
            format!(
                "恢复根目录必须是本机绝对路径、UTF-8 且不经过链接: {}",
                recovery_root.display()
            ),
            "KEEP_LOCAL",
        )
    })?;
    for root in &scanned.roots {
        if crate::path_policy::paths_overlap(&recovery, &root.path) {
            return fail(
                codes::CLEAR_RECOVERY_OVERLAP,
                "恢复备份目录不能位于存档根内，也不能包含存档根",
                "CHECK_PATH",
            );
        }
    }
    ensure_directory(&recovery).map_err(|error| {
        ApiError::new(
            codes::CLEAR_RECOVERY_FAILED,
            format!("无法准备恢复根目录 {}: {error}", recovery.display()),
            "KEEP_LOCAL",
        )
    })?;
    let token = RecoveryToken::generate();
    let backup_dir = recovery.join(token.as_str());
    fs::create_dir(&backup_dir).map_err(|error| {
        ApiError::new(
            codes::CLEAR_RECOVERY_FAILED,
            format!("无法创建恢复包目录 {}: {error}", backup_dir.display()),
            "KEEP_LOCAL",
        )
    })?;
    let files_root = backup_dir.join(CLEAR_FILES_SUBDIR);
    let manifest_files: Vec<SnapshotFile> = scanned
        .files
        .iter()
        .map(|file| SnapshotFile {
            root_id: file.root_id.clone(),
            path: file.path.clone(),
            size: file.size,
            sha256: file.sha256.clone(),
        })
        .collect();
    let mut record = ClearBundleRecord {
        schema_version: CLEAR_RECORD_SCHEMA_VERSION.to_owned(),
        token: token.as_str().to_owned(),
        created_at: now_rfc3339(),
        roots: scanned
            .roots
            .iter()
            .map(|root| ClearRootRecord {
                root_id: root.root_id.clone(),
                kind: root.kind,
                path: root.path.to_string_lossy().into_owned(),
            })
            .collect(),
        files: manifest_files.clone(),
        total_bytes: scanned.total_bytes,
        undone_at: None,
    };

    // 阶段 A：完整备份 + 写恢复记录。失败时尚未删除任何东西，清理恢复包即可。
    let backup_phase = (|| -> AppResult<()> {
        fs::create_dir(&files_root).map_err(|error| {
            ApiError::new(
                codes::CLEAR_RECOVERY_FAILED,
                format!("无法创建备份文件目录: {error}"),
                "KEEP_LOCAL",
            )
        })?;
        for file in &scanned.files {
            let source_file = scanned
                .files
                .iter()
                .find(|item| item.root_id == file.root_id && item.path == file.path)
                .map(|item| item.source.clone())
                .ok_or_else(|| {
                    ApiError::new(
                        codes::CLEAR_RECOVERY_FAILED,
                        "恢复记录与扫描结果不一致",
                        "KEEP_LOCAL",
                    )
                })?;
            let destination = backup_path_for(&files_root, &file.root_id, &file.path);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    ApiError::new(
                        codes::CLEAR_RECOVERY_FAILED,
                        format!("无法创建备份目录 {}: {error}", parent.display()),
                        "KEEP_LOCAL",
                    )
                })?;
            }
            if let Err(message) =
                copy_regular_file_verified(&source_file, &destination, file.size, &file.sha256)
            {
                let _ = fs::remove_file(&destination);
                return fail(
                    codes::CLEAR_SOURCE_CHANGED,
                    format!("备份期间源文件发生变化或无法读取: {message}"),
                    "KEEP_LOCAL",
                );
            }
        }
        write_clear_record(&backup_dir, &record)?;
        // 回读核验每个备份文件（不是只信复制时的摘要）。
        for file in &scanned.files {
            let destination = backup_path_for(&files_root, &file.root_id, &file.path);
            let (size, sha) = hash_file(&destination).map_err(|error| {
                ApiError::new(
                    codes::CLEAR_RECOVERY_FAILED,
                    format!("无法回读备份 {}: {}", destination.display(), error.message),
                    "KEEP_LOCAL",
                )
            })?;
            if size != file.size || sha != file.sha256 {
                return fail(
                    codes::CLEAR_RECOVERY_FAILED,
                    format!("备份回读校验失败: {}", destination.display()),
                    "KEEP_LOCAL",
                );
            }
        }
        Ok(())
    })();
    if let Err(error) = backup_phase {
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(error);
    }

    // 阶段 B：删除前全量复核（本地指纹仍等于备份 + 占用探测全部通过）。不动任何文件。
    let precheck = (|| -> AppResult<()> {
        let rescan = scan_roots(roots, limits).map_err(|error| {
            ApiError::new(
                codes::CLEAR_SOURCE_CHANGED,
                format!("清空前源文件发生变化或不可读: {}", error.message),
                "KEEP_LOCAL",
            )
        })?;
        if !same_scan_files(&scanned, &rescan) {
            return fail(
                codes::CLEAR_SOURCE_CHANGED,
                "清空前源文件指纹与备份时不一致，未删除任何文件",
                "KEEP_LOCAL",
            );
        }
        for file in &scanned.files {
            match probe.is_unoccupied(&file.source) {
                Ok(true) => {}
                Ok(false) => {
                    return fail(
                        codes::CLEAR_FILE_OCCUPIED,
                        format!(
                            "文件正被占用或无法确认未占用，已保留原件: {}",
                            file.source.display()
                        ),
                        "WAIT_OR_EXIT",
                    )
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })();
    if let Err(error) = precheck {
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(error);
    }

    // 阶段 C：逐文件复核指纹/占用后删除；中途失败时用恢复包把已删文件放回。
    let mut deleted: Vec<&crate::saves::scan::ScannedFile> = Vec::new();
    let mut failure: Option<ApiError> = None;
    for file in &scanned.files {
        let step = (|| -> AppResult<()> {
            let meta = fs::symlink_metadata(&file.source).map_err(|error| {
                ApiError::new(
                    codes::CLEAR_SOURCE_CHANGED,
                    format!("清空时源文件不可读: {}: {error}", file.source.display()),
                    "KEEP_LOCAL",
                )
            })?;
            if is_link_like(&meta) || !meta.is_file() {
                return fail(
                    codes::CLEAR_SOURCE_CHANGED,
                    format!("清空时源文件类型发生变化: {}", file.source.display()),
                    "KEEP_LOCAL",
                );
            }
            let (size, sha) = hash_file(&file.source).map_err(|error| {
                ApiError::new(
                    codes::CLEAR_SOURCE_CHANGED,
                    format!("清空时无法读取源文件: {}", error.message),
                    "KEEP_LOCAL",
                )
            })?;
            if size != file.size || sha != file.sha256 {
                return fail(
                    codes::CLEAR_SOURCE_CHANGED,
                    format!(
                        "清空时源文件内容发生变化，已停止: {}",
                        file.source.display()
                    ),
                    "KEEP_LOCAL",
                );
            }
            match probe.is_unoccupied(&file.source) {
                Ok(true) => {}
                Ok(false) => {
                    return fail(
                        codes::CLEAR_FILE_OCCUPIED,
                        format!("文件正被占用，已停止并保留: {}", file.source.display()),
                        "WAIT_OR_EXIT",
                    )
                }
                Err(error) => return Err(error),
            }
            fs::remove_file(&file.source).map_err(|error| {
                ApiError::new(
                    codes::CLEAR_DELETE_FAILED,
                    format!("无法删除 {}: {error}", file.source.display()),
                    "KEEP_LOCAL",
                )
            })?;
            Ok(())
        })();
        match step {
            Ok(()) => deleted.push(file),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if let Some(error) = failure {
        let mut restore_failed: Option<String> = None;
        for file in deleted.iter().rev() {
            let destination = backup_path_for(&files_root, &file.root_id, &file.path);
            let Some(parent) = file.source.parent() else {
                restore_failed = Some("原文件没有父目录".to_owned());
                break;
            };
            if let Err(error) = fs::create_dir_all(parent) {
                restore_failed = Some(format!("无法重建目录 {}: {error}", parent.display()));
                break;
            }
            let temp = parent.join(format!(".ghr-clear-{}.tmp", Uuid::new_v4().simple()));
            match copy_regular_file_verified(&destination, &temp, file.size, &file.sha256)
                .and_then(|_| fs::rename(&temp, &file.source).map_err(|error| error.to_string()))
            {
                Ok(()) => {}
                Err(message) => {
                    let _ = fs::remove_file(&temp);
                    restore_failed = Some(message);
                    break;
                }
            }
        }
        if let Some(message) = restore_failed {
            return fail(
                codes::CLEAR_ROLLBACK_FAILED,
                format!(
                    "清空中途失败（{}）且自动放回失败（{}）。恢复令牌 {} 与备份保留在 {}，可调用 undo_clear 取回原件。",
                    error.message,
                    message,
                    token.as_str(),
                    backup_dir.display()
                ),
                "RETRY_OR_RESTORE",
            );
        }
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(error);
    }

    // 清空完成；备份与恢复记录保留（撤销入口）。
    record.undone_at = None;
    let _ = write_clear_record(&backup_dir, &record);
    Ok(ClearResult {
        token,
        recovery_root: recovery,
        backup_dir,
        cleared_files: scanned.files.len() as u64,
        cleared_bytes: scanned.total_bytes,
        files: manifest_files,
    })
}

fn same_scan_files(before: &ScannedSave, after: &ScannedSave) -> bool {
    before.files.len() == after.files.len()
        && before
            .files
            .iter()
            .zip(after.files.iter())
            .all(|(left, right)| {
                left.root_id == right.root_id
                    && left.path == right.path
                    && left.size == right.size
                    && left.sha256 == right.sha256
            })
}

fn check_undo_ancestors(base: &Path, relative: &str) -> AppResult<()> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = base.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_like(&meta) || !meta.is_dir() {
                    return fail(
                        codes::UNDO_CLEAR_TARGET_CHANGED,
                        format!(
                            "撤销目标的上级路径被改成非目录或链接，已保留现状: {}",
                            current.display()
                        ),
                        "KEEP_LOCAL",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => {
                return fail(
                    codes::UNDO_CLEAR_FAILED,
                    format!("无法读取 {}: {error}", current.display()),
                    "KEEP_LOCAL",
                )
            }
        }
    }
    Ok(())
}

fn create_dirs_tracked(dir: &Path, created: &mut Vec<PathBuf>, code: &str) -> AppResult<()> {
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut current = dir.to_path_buf();
    loop {
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_like(&meta) || !meta.is_dir() {
                    return fail(
                        code,
                        format!("路径 {} 不是普通目录", current.display()),
                        "KEEP_LOCAL",
                    );
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                chain.push(current.clone());
                let Some(next) = current.parent() else {
                    return fail(code, "目标上级路径不存在", "KEEP_LOCAL");
                };
                current = next.to_path_buf();
            }
            Err(error) => {
                return fail(
                    code,
                    format!("无法读取 {}: {error}", current.display()),
                    "KEEP_LOCAL",
                )
            }
        }
    }
    for directory in chain.iter().rev() {
        if created.contains(directory) {
            continue;
        }
        match fs::create_dir(directory) {
            Ok(()) => created.push(directory.clone()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return fail(
                    code,
                    format!("无法创建目录 {}: {error}", directory.display()),
                    "KEEP_LOCAL",
                )
            }
        }
    }
    Ok(())
}

/// 撤销 `clear_local`：只接受与恢复包内 `recovery.json` 完全匹配的令牌。
/// 先校验所有备份的 SHA-256，并确认每个目标位置要么缺失、要么已经是完全相同的旧内容；
/// 若出现新进度（内容不同）则整体拒绝，覆盖数为 0。恢复时先写临时文件再原子放置。
pub fn undo_clear(recovery_root: &Path, token: &RecoveryToken) -> AppResult<UndoClearResult> {
    let root = normalize_absolute_path(recovery_root).map_err(|_| {
        ApiError::new(
            codes::RECOVERY_BUNDLE_NOT_FOUND,
            format!("恢复根目录无效或不存在: {}", recovery_root.display()),
            "CHECK_RECOVERY",
        )
    })?;
    let bundle_dir = root.join(token.as_str());
    match fs::symlink_metadata(&bundle_dir) {
        Ok(meta) if is_link_like(&meta) || !meta.is_dir() => {
            return fail(
                codes::RECOVERY_BUNDLE_INVALID,
                "恢复包路径不是普通目录",
                "CHECK_RECOVERY",
            )
        }
        Ok(_) => {}
        Err(error) => {
            return fail(
                codes::RECOVERY_BUNDLE_NOT_FOUND,
                format!("找不到恢复包 {}: {error}", bundle_dir.display()),
                "CHECK_RECOVERY",
            )
        }
    }
    let record = read_clear_record(&bundle_dir)?;
    validate_clear_record(&record, token)?;
    let files_root = bundle_dir.join(CLEAR_FILES_SUBDIR);

    // 原始根路径映射（本机为清空时规范化保存的路径；撤销时再次规范化并拒绝新出现的链接）。
    let mut root_map: HashMap<String, (RootKind, PathBuf)> = HashMap::new();
    for root_record in &record.roots {
        let Some(kind_path) = normalize_absolute_path(Path::new(&root_record.path)).ok() else {
            return fail(
                codes::UNDO_CLEAR_TARGET_CHANGED,
                format!(
                    "原存档根路径已变为链接/重解析点或无法解析，保留现状: {}",
                    root_record.path
                ),
                "KEEP_LOCAL",
            );
        };
        root_map.insert(root_record.root_id.clone(), (root_record.kind, kind_path));
    }

    // 1) 完整核验备份文件（不写目标）。
    for file in &record.files {
        let backup = backup_path(&files_root, file);
        let meta = fs::symlink_metadata(&backup).map_err(|error| {
            ApiError::new(
                codes::UNDO_CLEAR_BACKUP_CORRUPT,
                format!("备份文件缺失 {}: {error}", backup.display()),
                "KEEP_LOCAL",
            )
        })?;
        if is_link_like(&meta) || !meta.is_file() {
            return fail(
                codes::UNDO_CLEAR_BACKUP_CORRUPT,
                format!("备份文件不是普通文件: {}", backup.display()),
                "KEEP_LOCAL",
            );
        }
        let (size, sha) = hash_file(&backup).map_err(|error| {
            ApiError::new(
                codes::UNDO_CLEAR_BACKUP_CORRUPT,
                format!("无法读取备份 {}: {}", backup.display(), error.message),
                "KEEP_LOCAL",
            )
        })?;
        if size != file.size || sha != file.sha256 {
            return fail(
                codes::UNDO_CLEAR_BACKUP_CORRUPT,
                format!("备份文件指纹不一致，拒绝撤销: {}", backup.display()),
                "KEEP_LOCAL",
            );
        }
    }

    // 2) 预检所有目标位置（不动任何文件）。
    struct UndoEntry {
        file: SnapshotFile,
        backup: PathBuf,
        target: PathBuf,
        needs_restore: bool,
    }
    let mut entries: Vec<UndoEntry> = Vec::with_capacity(record.files.len());
    for file in &record.files {
        let Some((kind, root_path)) = root_map.get(&file.root_id) else {
            return fail(
                codes::RECOVERY_BUNDLE_INVALID,
                "恢复记录引用了未知根",
                "CHECK_RECOVERY",
            );
        };
        let target = match kind {
            RootKind::File => root_path.clone(),
            RootKind::Directory => {
                check_undo_ancestors(root_path, &file.path)?;
                join_relative_path(root_path, &file.path)
            }
        };
        let backup = backup_path(&files_root, file);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if is_link_like(&meta) || !meta.is_file() {
                    return fail(
                        codes::UNDO_CLEAR_TARGET_CHANGED,
                        format!("撤销目标位置出现非普通文件，拒绝覆盖: {}", target.display()),
                        "KEEP_LOCAL",
                    );
                }
                let (size, sha) = hash_file(&target).map_err(|error| {
                    ApiError::new(
                        codes::UNDO_CLEAR_FAILED,
                        format!("无法读取 {}: {}", target.display(), error.message),
                        "KEEP_LOCAL",
                    )
                })?;
                if size == file.size && sha == file.sha256 {
                    entries.push(UndoEntry {
                        file: file.clone(),
                        backup,
                        target,
                        needs_restore: false,
                    });
                } else {
                    return fail(
                        codes::UNDO_CLEAR_TARGET_CHANGED,
                        format!(
                            "目标位置已有不同内容（新进度），拒绝覆盖，未改动任何文件: {}",
                            target.display()
                        ),
                        "KEEP_LOCAL",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                entries.push(UndoEntry {
                    file: file.clone(),
                    backup,
                    target,
                    needs_restore: true,
                });
            }
            Err(error) => {
                return fail(
                    codes::UNDO_CLEAR_FAILED,
                    format!("无法读取目标 {}: {error}", target.display()),
                    "KEEP_LOCAL",
                )
            }
        }
    }

    // 3) 逐个恢复缺失文件（临时文件 + rename）；失败时移除本次创建的文件/目录。
    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut restored_files = 0u64;
    let mut restored_bytes = 0u64;
    let mut already_present = 0u64;
    let mut failure: Option<ApiError> = None;
    for entry in &entries {
        if !entry.needs_restore {
            already_present += 1;
            continue;
        }
        let step = (|| -> AppResult<()> {
            let parent = entry.target.parent().ok_or_else(|| {
                ApiError::new(codes::UNDO_CLEAR_FAILED, "目标没有父目录", "KEEP_LOCAL")
            })?;
            create_dirs_tracked(parent, &mut created_dirs, codes::UNDO_CLEAR_FAILED)?;
            let temp = parent.join(format!(".ghr-undo-{}.tmp", Uuid::new_v4().simple()));
            if let Err(message) = copy_regular_file_verified(
                &entry.backup,
                &temp,
                entry.file.size,
                &entry.file.sha256,
            ) {
                let _ = fs::remove_file(&temp);
                return fail(
                    codes::UNDO_CLEAR_FAILED,
                    format!("撤销时无法放置 {}: {message}", entry.target.display()),
                    "KEEP_LOCAL",
                );
            }
            match fs::rename(&temp, &entry.target) {
                Ok(()) => Ok(()),
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    fail(
                        codes::UNDO_CLEAR_FAILED,
                        format!("无法恢复目标 {}: {error}", entry.target.display()),
                        "KEEP_LOCAL",
                    )
                }
            }
        })();
        match step {
            Ok(()) => {
                created_files.push(entry.target.clone());
                restored_files += 1;
                restored_bytes += entry.file.size;
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if let Some(error) = failure {
        let mut cleanup_failed = false;
        for path in created_files.iter().rev() {
            if fs::remove_file(path).is_err() && path.exists() {
                cleanup_failed = true;
            }
        }
        for dir in created_dirs.iter().rev() {
            if fs::remove_dir(dir).is_err() && dir.exists() {
                cleanup_failed = true;
            }
        }
        if cleanup_failed {
            return fail(
                codes::UNDO_CLEAR_ROLLBACK_FAILED,
                format!(
                    "撤销失败（{}）且清理本次写入不完整；恢复令牌 {} 与备份仍保留在 {}，可重试 undo_clear。",
                    error.message,
                    token.as_str(),
                    bundle_dir.display()
                ),
                "RETRY_OR_RESTORE",
            );
        }
        return Err(error);
    }

    let mut updated = record.clone();
    updated.undone_at = Some(now_rfc3339());
    let _ = write_clear_record(&bundle_dir, &updated);
    Ok(UndoClearResult {
        token: token.clone(),
        restored_files,
        restored_bytes,
        already_present_files: already_present,
        backup_dir: bundle_dir,
    })
}

/// 外部（网盘适配器/服务层）完整回读验证后的原始事实。调用方必须已经实际完成：
/// 独立回读整个归档、核对清单摘要与归档摘要、逐文件解压 SHA-256 比对。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalReadback {
    pub snapshot_id: String,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    /// 外部回读完成时间，带时区偏移的 ISO 8601。
    pub verified_at: String,
    pub total_bytes: u64,
    pub files: Vec<SnapshotFile>,
}

/// 显式的“远端已完成回读验证”证据。字段私有：只能通过
/// [`VerifiedRemoteEvidence::from_external_readback`] 在调用方完成外部回读后构造。
/// 本引擎无法代替远端验证，也**不会**默认信任；`remove_local_after_verified` 会重新用
/// 本地扫描逐文件核对指纹，并重新用注入的 `OccupancyProbe` 核对占用假设。
#[derive(Debug, Clone)]
pub struct VerifiedRemoteEvidence {
    snapshot_id: String,
    manifest_sha256: String,
    archive_sha256: String,
    verified_at: String,
    total_bytes: u64,
    files: Vec<SnapshotFile>,
}

impl VerifiedRemoteEvidence {
    /// 只有外部完整回读验证完成后才允许调用。本函数只做证据结构自洽校验（SHA 形状、
    /// 路径安全、唯一性、总字节数），不联网、不访问远端。
    pub fn from_external_readback(readback: ExternalReadback) -> AppResult<Self> {
        let evidence = Self {
            snapshot_id: readback.snapshot_id,
            manifest_sha256: readback.manifest_sha256,
            archive_sha256: readback.archive_sha256,
            verified_at: readback.verified_at,
            total_bytes: readback.total_bytes,
            files: readback.files,
        };
        evidence.validate().map(|_| evidence)
    }

    pub fn validate(&self) -> AppResult<()> {
        let invalid =
            |message: &str| ApiError::new(codes::REMOVE_EVIDENCE_MISMATCH, message, "KEEP_LOCAL");
        if self.snapshot_id.trim().is_empty() {
            return Err(invalid("证据缺少 snapshotId"));
        }
        if !is_sha256_hex(&self.manifest_sha256) || !is_sha256_hex(&self.archive_sha256) {
            return Err(invalid("证据的清单/归档摘要不是 64 位小写 SHA-256"));
        }
        if chrono::DateTime::parse_from_rfc3339(&self.verified_at).is_err() {
            return Err(invalid("证据的 verifiedAt 不是带时区的 ISO 8601"));
        }
        if self.files.is_empty() {
            return Err(invalid("证据没有任何文件（空存档不允许释放）"));
        }
        let defaults = SaveLimits::default();
        if self.files.len() as u64 > defaults.max_files {
            return Err(invalid("证据文件数超过默认上限"));
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut total: u64 = 0;
        for file in &self.files {
            if !is_valid_root_id(&file.root_id)
                || !is_safe_relative_path(&file.path)
                || !is_sha256_hex(&file.sha256)
            {
                return Err(invalid("证据文件条目不合法"));
            }
            if !seen.insert(format!("{}/{}", file.root_id, file.path).to_lowercase()) {
                return Err(invalid("证据存在重复文件条目"));
            }
            total = total
                .checked_add(file.size)
                .ok_or_else(|| invalid("证据总字节数溢出"))?;
            if total > defaults.max_total_bytes {
                return Err(invalid("证据总字节数超过默认上限"));
            }
        }
        if total != self.total_bytes {
            return Err(invalid("证据 totalBytes 与文件列表不自洽"));
        }
        Ok(())
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }
    pub fn archive_sha256(&self) -> &str {
        &self.archive_sha256
    }
    pub fn verified_at(&self) -> &str {
        &self.verified_at
    }
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
    pub fn files(&self) -> &[SnapshotFile] {
        &self.files
    }
}

/// `remove_local_after_verified` 成功后的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveResult {
    pub removed_files: u64,
    pub removed_bytes: u64,
    pub matched_files: u64,
}

/// 验证后释放本地副本：只接受显式的 [`VerifiedRemoteEvidence`]。
///
/// 先完整扫描本地登记根，要求本地文件集合与证据**逐项完全相等**（数量、rootId/path、
/// 大小、SHA-256）；再对所有文件调用注入的占用探测；任一不一致/占用/失败都直接返回错误且
/// 删除数为 0。全部通过后才逐文件再次复核指纹/占用后删除；删除过程中发现变化立即停止并保留
/// 该文件与剩余原件。不删除目录、不触碰未登记路径、不跟随链接。
pub fn remove_local_after_verified(
    roots: &[SaveRoot],
    evidence: &VerifiedRemoteEvidence,
    limits: &SaveLimits,
    probe: &mut dyn OccupancyProbe,
) -> AppResult<RemoveResult> {
    evidence.validate()?;
    let scanned = scan_roots(roots, limits)?;
    if scanned.files.len() != evidence.files.len() {
        return fail(
            codes::REMOVE_EVIDENCE_MISMATCH,
            format!(
                "本地文件数 {} 与远端回读证据 {} 不一致，未删除任何文件",
                scanned.files.len(),
                evidence.files.len()
            ),
            "KEEP_LOCAL",
        );
    }
    let mut evidence_by_key: HashMap<(&str, &str), &SnapshotFile> = HashMap::new();
    for file in &evidence.files {
        if evidence_by_key
            .insert((file.root_id.as_str(), file.path.as_str()), file)
            .is_some()
        {
            return fail(
                codes::REMOVE_EVIDENCE_MISMATCH,
                "远端回读证据存在重复条目，未删除任何文件",
                "KEEP_LOCAL",
            );
        }
    }
    for local in &scanned.files {
        let Some(expected) = evidence_by_key.get(&(local.root_id.as_str(), local.path.as_str()))
        else {
            return fail(
                codes::REMOVE_EVIDENCE_MISMATCH,
                format!(
                    "本地文件 {}/{} 不在远端回读证据中（可能是新进度），未删除任何文件",
                    local.root_id, local.path
                ),
                "KEEP_LOCAL",
            );
        };
        if expected.size != local.size || expected.sha256 != local.sha256 {
            return fail(
                codes::REMOVE_EVIDENCE_MISMATCH,
                format!(
                    "本地文件 {}/{} 的指纹与远端回读证据不一致，未删除任何文件",
                    local.root_id, local.path
                ),
                "KEEP_LOCAL",
            );
        }
    }
    // 所有本地文件都能在证据中找到且数量相等，则集合完全一致；仍检查证据根集合与登记根一致。
    let root_ids: HashSet<&str> = scanned
        .roots
        .iter()
        .map(|root| root.root_id.as_str())
        .collect();
    for file in &evidence.files {
        if !root_ids.contains(file.root_id.as_str()) {
            return fail(
                codes::REMOVE_EVIDENCE_MISMATCH,
                format!(
                    "远端回读证据包含未登记的根 {}，未删除任何文件",
                    file.root_id
                ),
                "KEEP_LOCAL",
            );
        }
    }

    // 占用假设：对全部文件预检，任一占用/不确定/错误 → 删除数 0。
    for file in &scanned.files {
        match probe.is_unoccupied(&file.source) {
            Ok(true) => {}
            Ok(false) => {
                return fail(
                    codes::REMOVE_FILE_OCCUPIED,
                    format!(
                        "文件正被占用或无法确认未占用，未删除任何文件: {}",
                        file.source.display()
                    ),
                    "WAIT_OR_EXIT",
                )
            }
            Err(error) => return Err(error),
        }
    }

    // 二次全量指纹复核（在真正删除前，防止预检后变化）。
    for file in &scanned.files {
        let state = match fs::symlink_metadata(&file.source) {
            Ok(meta) => meta,
            Err(error) => {
                return fail(
                    codes::REMOVE_SOURCE_CHANGED,
                    format!(
                        "释放前文件不可读，已停止并保留剩余原件: {}: {error}",
                        file.source.display()
                    ),
                    "KEEP_LOCAL",
                )
            }
        };
        if is_link_like(&state) || !state.is_file() {
            return fail(
                codes::REMOVE_SOURCE_CHANGED,
                format!("释放前文件类型发生变化，已停止: {}", file.source.display()),
                "KEEP_LOCAL",
            );
        }
        let (size, sha) = hash_file(&file.source).map_err(|error| {
            ApiError::new(
                codes::REMOVE_SOURCE_CHANGED,
                format!(
                    "释放前无法读取文件，已停止并保留剩余原件: {}",
                    error.message
                ),
                "KEEP_LOCAL",
            )
        })?;
        if size != file.size || sha != file.sha256 {
            return fail(
                codes::REMOVE_SOURCE_CHANGED,
                format!(
                    "释放前文件内容发生变化，未删除任何文件: {}",
                    file.source.display()
                ),
                "KEEP_LOCAL",
            );
        }
    }

    let mut removed = 0u64;
    let mut removed_bytes = 0u64;
    for file in &scanned.files {
        // 删除紧前最后一次复核指纹与占用；任何变化都保留该文件与剩余原件。
        let (size, sha) = match hash_file(&file.source) {
            Ok(value) => value,
            Err(error) => {
                return fail(
                    codes::REMOVE_SOURCE_CHANGED,
                    format!(
                        "释放前读取失败，已保留该文件与剩余原件（已删除 {} 个）: {}",
                        removed, error.message
                    ),
                    "KEEP_LOCAL",
                )
            }
        };
        if size != file.size || sha != file.sha256 {
            return fail(
                codes::REMOVE_SOURCE_CHANGED,
                format!(
                    "释放前文件发生变化，已保留该文件与剩余原件（已删除 {} 个）: {}",
                    removed,
                    file.source.display()
                ),
                "KEEP_LOCAL",
            );
        }
        match probe.is_unoccupied(&file.source) {
            Ok(true) => {}
            Ok(false) => {
                return fail(
                    codes::REMOVE_FILE_OCCUPIED,
                    format!(
                        "释放前文件被占用，已保留该文件与剩余原件（已删除 {} 个）: {}",
                        removed,
                        file.source.display()
                    ),
                    "WAIT_OR_EXIT",
                )
            }
            Err(error) => return Err(error),
        }
        if let Err(error) = fs::remove_file(&file.source) {
            return fail(
                codes::REMOVE_DELETE_FAILED,
                format!(
                    "删除失败，已保留该文件与剩余原件（已删除 {} 个）: {}: {error}",
                    removed,
                    file.source.display()
                ),
                "KEEP_LOCAL",
            );
        }
        removed += 1;
        removed_bytes += file.size;
    }
    Ok(RemoveResult {
        removed_files: removed,
        removed_bytes,
        matched_files: scanned.files.len() as u64,
    })
}
