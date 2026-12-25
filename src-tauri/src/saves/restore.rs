//! T09 本地恢复事务：差异预览 → 逐项 WAL → 目标卷暂存 → 替换 → 逆序回滚。
//!
//! 多根/多文件不是原子操作：任何一步失败都按日志逆序回滚；回滚失败/被打断时保留
//! 原件与回滚副本，返回 `RESTORE_ROLLBACK_FAILED`，可用 [`recover_restore`] 继续。
//! 只有全部成功才返回 `Ok(RestoreOutcome)`；本引擎不会启动游戏进程，启动由服务层单独处理。

use crate::error::{ApiError, AppResult};
use crate::saves::codes;
use crate::saves::manifest::{ManifestRootKind, SnapshotFile, SnapshotManifest};
use crate::saves::package::{verify_staged, StagedSnapshot};
use crate::saves::util::{
    copy_regular_file_verified, fail, hash_file, is_link_like, is_safe_relative_path,
    join_relative_path, normalize_absolute_path, path_relative_to_slash, prepare_empty_dir,
    walk_regular_files, PathNormError, WalkCodes,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// WAL 日志文件名（位于调用方指定的 rollback_dir 内）。
pub const RESTORE_JOURNAL_FILE: &str = "restore-journal.jsonl";
const BACKUP_SUBDIR: &str = "backup";

/// 目录根的替换策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DirectoryStrategy {
    /// 专用目录：只针对登记根整体替换，根内不在快照里的旧文件也先备份后移除。
    Replace,
    /// 混合目录：只替换快照登记的文件，其它文件不碰。
    Merge,
}

impl Default for DirectoryStrategy {
    fn default() -> Self {
        Self::Replace
    }
}

/// 恢复目标：`rootId -> 本机目标目录/文件`。`directory_strategy` 只对目录根生效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTarget {
    pub root_id: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_strategy: Option<DirectoryStrategy>,
}

impl RestoreTarget {
    pub fn new(root_id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            root_id: root_id.into(),
            path: path.into(),
            directory_strategy: None,
        }
    }

    pub fn with_directory_strategy(mut self, strategy: DirectoryStrategy) -> Self {
        self.directory_strategy = Some(strategy);
        self
    }
}

/// 一项恢复动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RestoreAction {
    Create,
    Replace,
    Delete,
}

/// 差异预览中的一项（也是执行和日志的输入）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreItem {
    /// 0 起始的顺序号；回滚按此逆序。
    pub index: usize,
    pub root_id: String,
    /// 相对所属根的路径（与清单一致；单文件根为 content）。
    pub path: String,
    /// 归档条目名 = `rootId/path`。
    pub archive_path: String,
    pub action: RestoreAction,
    /// 本机目标文件绝对路径。
    pub target: PathBuf,
    /// Create/Replace 的 staging 来源文件。
    pub staged: Option<PathBuf>,
    pub snapshot_size: Option<u64>,
    pub snapshot_sha256: Option<String>,
    /// 操作前本地文件的大小/摘要（Delete/Replace 有值）。
    pub current_size: Option<u64>,
    pub current_sha256: Option<String>,
}

/// 差异预览/执行计划。`preview_restore` 只读生成；`execute_restore*` 执行前会重新生成并比较，
/// 若目标自预览后发生变化则返回 `RESTORE_PLAN_STALE`，不写任何目标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePlan {
    pub snapshot_id: String,
    pub manifest_sha256: String,
    pub default_strategy: DirectoryStrategy,
    pub targets: Vec<RestoreTarget>,
    pub items: Vec<RestoreItem>,
    pub unchanged_files: u64,
    pub unchanged_bytes: u64,
    pub create_files: u64,
    pub replace_files: u64,
    pub delete_files: u64,
    /// Create+Replace 将写入的快照字节数。
    pub restore_bytes: u64,
    /// Delete 将移除的本地字节数。
    pub delete_bytes: u64,
}

impl RestorePlan {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn normalize_target(path: &Path) -> AppResult<PathBuf> {
    normalize_absolute_path(path).map_err(|error| {
        let (code, message) = match error {
            PathNormError::NotAbsolute
            | PathNormError::NotUtf8
            | PathNormError::ParentComponent => (
                codes::RESTORE_TARGET_INVALID,
                "恢复目标必须是本机绝对路径（UTF-8、不含 ..）",
            ),
            PathNormError::Link => (
                codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                "恢复目标路径经过符号链接、目录联接或其他重解析点，已拒绝",
            ),
            PathNormError::NotFound => (
                codes::RESTORE_TARGET_INVALID,
                "恢复目标的上级路径不存在或无法解析",
            ),
            PathNormError::Io => (codes::RESTORE_TARGET_INVALID, "无法解析恢复目标路径"),
        };
        ApiError::new(code, message, "CHOOSE_ANOTHER")
    })
}

fn path_string(path: &Path) -> AppResult<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        ApiError::new(
            codes::RESTORE_TARGET_INVALID,
            format!("目标路径不是合法 UTF-8: {}", path.display()),
            "CHOOSE_ANOTHER",
        )
    })
}

fn inspect_path_code(path: &Path) -> AppResult<Option<(u64, String)>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => fail(
            codes::RESTORE_TARGET_SCAN_FAILED,
            format!("无法读取目标 {}: {error}", path.display()),
            "CHECK_PATH",
        ),
        Ok(meta) => {
            if is_link_like(&meta) {
                return fail(
                    codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                    format!("目标 {} 是符号链接或重解析点，已拒绝", path.display()),
                    "CHOOSE_ANOTHER",
                );
            }
            if meta.is_dir() {
                return fail(
                    codes::RESTORE_TARGET_KIND_MISMATCH,
                    format!("目标 {} 是目录，与预期文件冲突", path.display()),
                    "CHOOSE_ANOTHER",
                );
            }
            if !meta.is_file() {
                return fail(
                    codes::RESTORE_TARGET_KIND_MISMATCH,
                    format!("目标 {} 不是普通文件", path.display()),
                    "CHOOSE_ANOTHER",
                );
            }
            let (size, sha) = hash_file(path).map_err(|error| {
                ApiError::new(
                    codes::RESTORE_TARGET_SCAN_FAILED,
                    format!("无法计算目标 {} 的指纹: {}", path.display(), error.message),
                    "CHECK_PATH",
                )
            })?;
            Ok(Some((size, sha)))
        }
    }
}

struct TargetFile {
    rel: String,
    size: u64,
    sha256: String,
}

fn walk_target_files(root: &Path) -> AppResult<BTreeMap<String, TargetFile>> {
    let mut result = BTreeMap::new();
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(result),
        Err(error) => {
            return fail(
                codes::RESTORE_TARGET_SCAN_FAILED,
                format!("无法读取目标目录 {}: {error}", root.display()),
                "CHECK_PATH",
            )
        }
        Ok(meta) => {
            if is_link_like(&meta) {
                return fail(
                    codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                    format!("目标目录 {} 是符号链接或重解析点，已拒绝", root.display()),
                    "CHOOSE_ANOTHER",
                );
            }
            if !meta.is_dir() {
                return fail(
                    codes::RESTORE_TARGET_KIND_MISMATCH,
                    format!("目标根 {} 不是目录", root.display()),
                    "CHOOSE_ANOTHER",
                );
            }
        }
    }
    let walk_codes = WalkCodes {
        link: codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
        io: codes::RESTORE_TARGET_SCAN_FAILED,
        special: codes::RESTORE_TARGET_KIND_MISMATCH,
        next: "CHECK_PATH",
    };
    walk_regular_files(root, &walk_codes, &mut |path, meta| {
        let Some(rel) = path_relative_to_slash(root, path) else {
            return fail(
                codes::RESTORE_TARGET_INVALID,
                format!("目标文件名无法表示为 UTF-8 相对路径: {}", path.display()),
                "CHOOSE_ANOTHER",
            );
        };
        let (size, sha256) = hash_file(path).map_err(|error| {
            ApiError::new(
                codes::RESTORE_TARGET_SCAN_FAILED,
                format!("无法计算目标 {} 的指纹: {}", path.display(), error.message),
                "CHECK_PATH",
            )
        })?;
        let _ = meta;
        result.insert(rel.to_lowercase(), TargetFile { rel, size, sha256 });
        Ok(())
    })?;
    Ok(result)
}

/// 检查某个待创建文件路径的中间段不是文件/链接，最后一段也不是目录/链接。
fn check_desired_path(root: &Path, relative: &str) -> AppResult<()> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_like(&meta) {
                    return fail(
                        codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                        format!("目标路径经过符号链接或重解析点: {}", current.display()),
                        "CHOOSE_ANOTHER",
                    );
                }
                if !meta.is_dir() {
                    return fail(
                        codes::RESTORE_TARGET_CONFLICT,
                        format!("目标路径中间段不是目录: {}", current.display()),
                        "CHOOSE_ANOTHER",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => {
                return fail(
                    codes::RESTORE_TARGET_SCAN_FAILED,
                    format!("无法读取目标路径 {}: {error}", current.display()),
                    "CHECK_PATH",
                )
            }
        }
    }
    if let Some(name) = parts.last() {
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_like(&meta) {
                    return fail(
                        codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                        format!("目标 {} 是符号链接或重解析点，已拒绝", current.display()),
                        "CHOOSE_ANOTHER",
                    );
                }
                if meta.is_dir() {
                    return fail(
                        codes::RESTORE_TARGET_CONFLICT,
                        format!("快照文件 {} 与目标同名目录冲突", current.display()),
                        "CHOOSE_ANOTHER",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return fail(
                    codes::RESTORE_TARGET_SCAN_FAILED,
                    format!("无法读取目标 {}: {error}", current.display()),
                    "CHECK_PATH",
                )
            }
        }
    }
    Ok(())
}

fn desired_file_for_root<'a>(
    manifest: &'a SnapshotManifest,
    root_id: &str,
) -> Vec<&'a SnapshotFile> {
    manifest
        .files
        .iter()
        .filter(|file| file.root_id == root_id)
        .collect()
}

fn make_desired_item(
    root: &crate::saves::manifest::ManifestRoot,
    file: &SnapshotFile,
    target_path: PathBuf,
    staged_path: Option<PathBuf>,
    action: RestoreAction,
    current: Option<(u64, String)>,
) -> RestoreItem {
    RestoreItem {
        index: 0,
        root_id: root.root_id.clone(),
        path: file.path.clone(),
        archive_path: format!("{}/{}", file.root_id, file.path),
        action,
        target: target_path,
        staged: staged_path,
        snapshot_size: Some(file.size),
        snapshot_sha256: Some(file.sha256.clone()),
        current_size: current.as_ref().map(|(size, _)| *size),
        current_sha256: current.map(|(_, sha)| sha),
    }
}

/// 生成差异预览（只读，不写任何文件）。`default_strategy` 对目录根生效，
/// `RestoreTarget.directory_strategy` 可逐根覆盖。默认是专用目录整体替换。
pub fn preview_restore(
    staged: &StagedSnapshot,
    targets: &[RestoreTarget],
    default_strategy: DirectoryStrategy,
) -> AppResult<RestorePlan> {
    build_restore_plan(staged, targets, default_strategy)
}

fn restore_item_sort(items: &mut [RestoreItem]) {
    items.sort_by(|left, right| {
        (
            left.path.to_lowercase(),
            left.path.clone(),
            left.action as u8,
        )
            .cmp(&(
                right.path.to_lowercase(),
                right.path.clone(),
                right.action as u8,
            ))
    });
}

fn build_restore_plan(
    staged: &StagedSnapshot,
    targets: &[RestoreTarget],
    default_strategy: DirectoryStrategy,
) -> AppResult<RestorePlan> {
    let manifest = &staged.manifest;
    manifest.validate(&staged.limits)?;

    let mut by_root: HashMap<&str, &RestoreTarget> = HashMap::new();
    for target in targets {
        if by_root.insert(target.root_id.as_str(), target).is_some() {
            return fail(
                codes::RESTORE_TARGET_DUPLICATE,
                format!("rootId {} 的目标重复", target.root_id),
                "CHOOSE_ANOTHER",
            );
        }
    }
    for target in targets {
        if manifest.root(&target.root_id).is_none() {
            return fail(
                codes::RESTORE_TARGET_UNKNOWN_ROOT,
                format!("目标引用了清单中不存在的 rootId: {}", target.root_id),
                "CHOOSE_ANOTHER",
            );
        }
    }
    let mut normalized_targets: Vec<RestoreTarget> = Vec::with_capacity(manifest.roots.len());
    for root in &manifest.roots {
        let Some(target) = by_root.get(root.root_id.as_str()) else {
            return fail(
                codes::RESTORE_TARGET_MISSING,
                format!("缺少 rootId {} 的目标路径映射", root.root_id),
                "CHOOSE_ANOTHER",
            );
        };
        let normalized = normalize_target(&target.path)?;
        normalized_targets.push(RestoreTarget {
            root_id: root.root_id.clone(),
            path: normalized,
            directory_strategy: target.directory_strategy,
        });
    }
    for left in 0..normalized_targets.len() {
        for right in (left + 1)..normalized_targets.len() {
            if crate::path_policy::paths_overlap(
                &normalized_targets[left].path,
                &normalized_targets[right].path,
            ) {
                return fail(
                    codes::RESTORE_TARGET_OVERLAP,
                    format!(
                        "恢复目标 {} 与 {} 重叠（重复或嵌套）",
                        normalized_targets[left].root_id, normalized_targets[right].root_id
                    ),
                    "CHOOSE_ANOTHER",
                );
            }
        }
        if crate::path_policy::paths_overlap(&staged.staging_dir, &normalized_targets[left].path) {
            return fail(
                codes::RESTORE_TARGET_OVERLAP,
                "恢复目标不能与 staging 目录重叠",
                "CHOOSE_ANOTHER",
            );
        }
    }

    let mut items: Vec<RestoreItem> = Vec::new();
    let mut unchanged_files = 0u64;
    let mut unchanged_bytes = 0u64;
    let mut create_files = 0u64;
    let mut replace_files = 0u64;
    let mut delete_files = 0u64;
    let mut restore_bytes = 0u64;
    let mut delete_bytes = 0u64;

    for (root_index, root) in manifest.roots.iter().enumerate() {
        let target = &normalized_targets[root_index].path;
        let desired = desired_file_for_root(manifest, &root.root_id);
        let mut root_items: Vec<RestoreItem> = Vec::new();
        match root.kind {
            ManifestRootKind::File => {
                let Some(file) = desired.first().copied() else {
                    return fail(
                        codes::MANIFEST_INVALID,
                        format!("单文件根 {} 缺少 content 记录", root.root_id),
                        "RESTORE_FROM_CLOUD",
                    );
                };
                let current = inspect_path_code(target)?;
                match &current {
                    Some((size, sha)) if *size == file.size && *sha == file.sha256 => {
                        unchanged_files += 1;
                        unchanged_bytes += file.size;
                    }
                    Some(_) => {
                        root_items.push(make_desired_item(
                            root,
                            file,
                            target.clone(),
                            Some(join_relative_path(
                                &staged.staging_dir,
                                &file.archive_path(),
                            )),
                            RestoreAction::Replace,
                            current.clone(),
                        ));
                    }
                    None => {
                        root_items.push(make_desired_item(
                            root,
                            file,
                            target.clone(),
                            Some(join_relative_path(
                                &staged.staging_dir,
                                &file.archive_path(),
                            )),
                            RestoreAction::Create,
                            None,
                        ));
                    }
                }
            }
            ManifestRootKind::Directory => {
                let strategy = normalized_targets[root_index]
                    .directory_strategy
                    .unwrap_or(default_strategy);
                for file in &desired {
                    check_desired_path(target, &file.path)?;
                }
                match strategy {
                    DirectoryStrategy::Replace => {
                        let current = walk_target_files(target)?;
                        let mut desired_lower: HashSet<String> = HashSet::new();
                        for file in &desired {
                            desired_lower.insert(file.path.to_lowercase());
                            let current_entry = current.get(&file.path.to_lowercase());
                            match current_entry {
                                Some(entry)
                                    if entry.size == file.size && entry.sha256 == file.sha256 =>
                                {
                                    unchanged_files += 1;
                                    unchanged_bytes += file.size;
                                }
                                Some(entry) => {
                                    root_items.push(make_desired_item(
                                        root,
                                        file,
                                        join_relative_path(target, &file.path),
                                        Some(join_relative_path(
                                            &staged.staging_dir,
                                            &file.archive_path(),
                                        )),
                                        RestoreAction::Replace,
                                        Some((entry.size, entry.sha256.clone())),
                                    ));
                                }
                                None => {
                                    root_items.push(make_desired_item(
                                        root,
                                        file,
                                        join_relative_path(target, &file.path),
                                        Some(join_relative_path(
                                            &staged.staging_dir,
                                            &file.archive_path(),
                                        )),
                                        RestoreAction::Create,
                                        None,
                                    ));
                                }
                            }
                        }
                        for (lower, entry) in &current {
                            if !desired_lower.contains(lower) {
                                root_items.push(RestoreItem {
                                    index: 0,
                                    root_id: root.root_id.clone(),
                                    path: entry.rel.clone(),
                                    archive_path: format!("{}/{}", root.root_id, entry.rel),
                                    action: RestoreAction::Delete,
                                    target: join_relative_path(target, &entry.rel),
                                    staged: None,
                                    snapshot_size: None,
                                    snapshot_sha256: None,
                                    current_size: Some(entry.size),
                                    current_sha256: Some(entry.sha256.clone()),
                                });
                            }
                        }
                    }
                    DirectoryStrategy::Merge => {
                        for file in &desired {
                            let target_path = join_relative_path(target, &file.path);
                            let current = inspect_path_code(&target_path)?;
                            match &current {
                                Some((size, sha)) if *size == file.size && *sha == file.sha256 => {
                                    unchanged_files += 1;
                                    unchanged_bytes += file.size;
                                }
                                Some(_) => {
                                    root_items.push(make_desired_item(
                                        root,
                                        file,
                                        target_path.clone(),
                                        Some(join_relative_path(
                                            &staged.staging_dir,
                                            &file.archive_path(),
                                        )),
                                        RestoreAction::Replace,
                                        current.clone(),
                                    ));
                                }
                                None => {
                                    root_items.push(make_desired_item(
                                        root,
                                        file,
                                        target_path.clone(),
                                        Some(join_relative_path(
                                            &staged.staging_dir,
                                            &file.archive_path(),
                                        )),
                                        RestoreAction::Create,
                                        None,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        restore_item_sort(&mut root_items);
        for item in &root_items {
            match item.action {
                RestoreAction::Create => {
                    create_files += 1;
                    restore_bytes += item.snapshot_size.unwrap_or(0);
                }
                RestoreAction::Replace => {
                    replace_files += 1;
                    restore_bytes += item.snapshot_size.unwrap_or(0);
                }
                RestoreAction::Delete => {
                    delete_files += 1;
                    delete_bytes += item.current_size.unwrap_or(0);
                }
            }
        }
        items.extend(root_items);
    }
    for (index, item) in items.iter_mut().enumerate() {
        item.index = index;
    }
    Ok(RestorePlan {
        snapshot_id: manifest.snapshot_id.clone(),
        manifest_sha256: staged.manifest_sha256.clone(),
        default_strategy,
        targets: normalized_targets,
        items,
        unchanged_files,
        unchanged_bytes,
        create_files,
        replace_files,
        delete_files,
        restore_bytes,
        delete_bytes,
    })
}

/// 恢复阶段检查点（测试/服务层注入故障用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreCheckpoint {
    /// Intent 已落盘、尚未复制备份/暂存。
    BeforeItem,
    /// 旧内容已备份到回滚区、新内容已在目标卷暂存并校验，尚未替换目标。
    Prepared,
    /// 目标已经替换/删除，但尚未记录 Applied。
    AfterApplied,
}

/// 恢复事务钩子。默认空实现。`checkpoint` 返回 `Err` 会按“应用失败”走逆序回滚；
/// `rollback_checkpoint` 返回 `Err` 会中断回滚并保留日志供 [`recover_restore`] 继续。
/// 在 `AfterApplied` 的 checkpoint 中 panic 可模拟进程崩溃（不会自动回滚）。
pub trait RestoreHooks {
    fn checkpoint(&mut self, _stage: RestoreCheckpoint, _item: &RestoreItem) -> AppResult<()> {
        Ok(())
    }
    fn rollback_checkpoint(&mut self, _index: usize) -> AppResult<()> {
        Ok(())
    }
}

pub struct NoopRestoreHooks;
impl RestoreHooks for NoopRestoreHooks {}

/// WAL 记录。生产代码只通过 `append_record` 追加，任何副作用前先写意图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JournalRecord {
    Begin {
        restore_id: String,
        snapshot_id: String,
        manifest_sha256: String,
        created_at: String,
    },
    Mkdir {
        path: String,
    },
    Intent {
        index: usize,
        action: RestoreAction,
        root_id: String,
        path: String,
        archive_path: String,
        target: String,
        temp: Option<String>,
        backup: Option<String>,
        previous_size: Option<u64>,
        previous_sha256: Option<String>,
        new_size: Option<u64>,
        new_sha256: Option<String>,
    },
    Prepared {
        index: usize,
    },
    Applied {
        index: usize,
    },
    ApplyFailed {
        index: usize,
        message: String,
    },
    CheckpointFailed {
        message: String,
    },
    RolledBack {
        index: usize,
    },
    RollbackFailed {
        index: Option<usize>,
        message: String,
    },
    RollbackIncomplete {
        restore_id: String,
        message: String,
    },
    Committed {
        restore_id: String,
    },
    RollbackComplete {
        restore_id: String,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct IntentData {
    index: usize,
    action: RestoreAction,
    root_id: String,
    path: String,
    archive_path: String,
    target: PathBuf,
    temp: Option<PathBuf>,
    backup: Option<PathBuf>,
    previous_size: Option<u64>,
    previous_sha256: Option<String>,
    new_size: Option<u64>,
    new_sha256: Option<String>,
}

impl IntentData {
    fn from_record(record: &JournalRecord) -> Option<Self> {
        let JournalRecord::Intent {
            index,
            action,
            root_id,
            path,
            archive_path,
            target,
            temp,
            backup,
            previous_size,
            previous_sha256,
            new_size,
            new_sha256,
        } = record
        else {
            return None;
        };
        Some(Self {
            index: *index,
            action: *action,
            root_id: root_id.clone(),
            path: path.clone(),
            archive_path: archive_path.clone(),
            target: PathBuf::from(target),
            temp: temp.as_ref().map(PathBuf::from),
            backup: backup.as_ref().map(PathBuf::from),
            previous_size: *previous_size,
            previous_sha256: previous_sha256.clone(),
            new_size: *new_size,
            new_sha256: new_sha256.clone(),
        })
    }
}

#[derive(Debug, Clone)]
struct FoldedJournal {
    restore_id: String,
    snapshot_id: String,
    intents: BTreeMap<usize, IntentData>,
    prepared: HashSet<usize>,
    applied: HashSet<usize>,
    rolled_back: HashSet<usize>,
    mkdirs: Vec<PathBuf>,
    committed: bool,
    rollback_complete: bool,
    had_rollback_activity: bool,
}

fn fold_journal(records: &[JournalRecord]) -> AppResult<FoldedJournal> {
    let mut folded: Option<FoldedJournal> = None;
    for record in records {
        if let JournalRecord::Begin {
            restore_id,
            snapshot_id,
            ..
        } = record
        {
            if folded.is_some() {
                return fail(
                    codes::RESTORE_JOURNAL_CORRUPT,
                    "回滚日志包含多条 Begin 记录",
                    "RETRY_OR_RESTORE",
                );
            }
            folded = Some(FoldedJournal {
                restore_id: restore_id.clone(),
                snapshot_id: snapshot_id.clone(),
                intents: BTreeMap::new(),
                prepared: HashSet::new(),
                applied: HashSet::new(),
                rolled_back: HashSet::new(),
                mkdirs: Vec::new(),
                committed: false,
                rollback_complete: false,
                had_rollback_activity: false,
            });
            continue;
        }
        let Some(folded) = folded.as_mut() else {
            return fail(
                codes::RESTORE_JOURNAL_CORRUPT,
                "回滚日志缺少 Begin 记录",
                "RETRY_OR_RESTORE",
            );
        };
        match record {
            JournalRecord::Begin { .. } => {}
            JournalRecord::Mkdir { path } => folded.mkdirs.push(PathBuf::from(path)),
            JournalRecord::Intent { .. } => {
                if let Some(intent) = IntentData::from_record(record) {
                    folded.intents.insert(intent.index, intent);
                }
            }
            JournalRecord::Prepared { index } => {
                folded.prepared.insert(*index);
            }
            JournalRecord::Applied { index } => {
                folded.applied.insert(*index);
            }
            JournalRecord::ApplyFailed { .. } | JournalRecord::CheckpointFailed { .. } => {}
            JournalRecord::RolledBack { index } => {
                folded.rolled_back.insert(*index);
                folded.had_rollback_activity = true;
            }
            JournalRecord::RollbackFailed { .. } | JournalRecord::RollbackIncomplete { .. } => {
                folded.had_rollback_activity = true;
            }
            JournalRecord::Committed { .. } => {
                folded.committed = true;
            }
            JournalRecord::RollbackComplete { .. } => {
                folded.rollback_complete = true;
                folded.had_rollback_activity = true;
            }
        }
    }
    folded.ok_or_else(|| {
        ApiError::new(
            codes::RESTORE_JOURNAL_CORRUPT,
            "回滚日志为空或缺少 Begin 记录",
            "RETRY_OR_RESTORE",
        )
    })
}

fn journal_path(rollback_dir: &Path) -> PathBuf {
    rollback_dir.join(RESTORE_JOURNAL_FILE)
}

fn append_record(rollback_dir: &Path, record: &JournalRecord) -> AppResult<()> {
    let path = journal_path(rollback_dir);
    let journal_error =
        |message: String| ApiError::new(codes::RESTORE_JOURNAL_FAILED, message, "RETRY_OR_RESTORE");
    // 若上一次写入留下未以换行结尾的残片（崩溃），先截断到最后一条完整记录，避免粘行。
    let len = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(journal_error(format!("无法读取日志: {error}"))),
    };
    if len > 0 {
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| journal_error(format!("无法打开日志: {error}")))?;
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(len - 1))
            .and_then(|_| file.read_exact(&mut last))
            .map_err(|error| journal_error(format!("无法读取日志尾部: {error}")))?;
        if last[0] != b'\n' {
            let mut pos = len;
            let mut buf = [0u8; 4096];
            loop {
                if pos == 0 {
                    file.set_len(0)
                        .map_err(|error| journal_error(format!("无法截断日志: {error}")))?;
                    break;
                }
                let start = pos.saturating_sub(buf.len() as u64);
                let count = (pos - start) as usize;
                file.seek(SeekFrom::Start(start))
                    .and_then(|_| file.read_exact(&mut buf[..count]))
                    .map_err(|error| journal_error(format!("无法读取日志: {error}")))?;
                if let Some(index) = buf[..count].iter().rposition(|byte| *byte == b'\n') {
                    file.set_len(start + index as u64 + 1)
                        .map_err(|error| journal_error(format!("无法截断日志: {error}")))?;
                    break;
                }
                pos = start;
            }
        }
    }
    let mut line = serde_json::to_vec(record)
        .map_err(|error| journal_error(format!("无法序列化日志: {error}")))?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| journal_error(format!("无法打开日志写入: {error}")))?;
    file.write_all(&line)
        .and_then(|_| file.sync_data())
        .map_err(|error| journal_error(format!("写入日志失败: {error}")))?;
    Ok(())
}

/// 读取 WAL 记录（容忍最后一行因崩溃被截断的残缺 JSON，忽略该残片）。
pub fn read_restore_journal(rollback_dir: &Path) -> AppResult<Vec<JournalRecord>> {
    let path = journal_path(rollback_dir);
    let bytes = fs::read(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ApiError::new(
                codes::RESTORE_JOURNAL_NOT_FOUND,
                format!("找不到恢复日志 {}", path.display()),
                "RETRY_OR_RESTORE",
            )
        } else {
            ApiError::new(
                codes::RESTORE_JOURNAL_FAILED,
                format!("无法读取恢复日志 {}: {error}", path.display()),
                "RETRY_OR_RESTORE",
            )
        }
    })?;
    let mut records = Vec::new();
    let chunks: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    let last_non_empty = chunks.iter().rposition(|chunk| !chunk.is_empty());
    for (index, chunk) in chunks.iter().enumerate() {
        if chunk.is_empty() {
            continue;
        }
        match serde_json::from_slice::<JournalRecord>(chunk) {
            Ok(record) => records.push(record),
            Err(_) if Some(index) == last_non_empty => break,
            Err(error) => {
                return fail(
                    codes::RESTORE_JOURNAL_CORRUPT,
                    format!("恢复日志第 {} 行损坏: {error}", index + 1),
                    "RETRY_OR_RESTORE",
                )
            }
        }
    }
    Ok(records)
}

/// 日志状态（供服务层重启后决定是否展示恢复入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RestoreJournalState {
    Applying,
    Committed,
    RolledBack,
    RollbackIncomplete,
}

/// 日志摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreJournalSummary {
    pub restore_id: String,
    pub snapshot_id: String,
    pub state: RestoreJournalState,
    pub intent_count: usize,
    pub applied_count: usize,
    pub rolled_back_count: usize,
    pub committed: bool,
    pub rollback_complete: bool,
}

/// 只读查看某个回滚目录的 WAL 状态。
pub fn inspect_restore_journal(rollback_dir: &Path) -> AppResult<RestoreJournalSummary> {
    let records = read_restore_journal(rollback_dir)?;
    let folded = fold_journal(&records)?;
    let state = if folded.committed {
        RestoreJournalState::Committed
    } else if folded.rollback_complete {
        RestoreJournalState::RolledBack
    } else if folded.had_rollback_activity || folded.applied.len() < folded.intents.len() {
        if folded.had_rollback_activity {
            RestoreJournalState::RollbackIncomplete
        } else {
            RestoreJournalState::Applying
        }
    } else {
        RestoreJournalState::Applying
    };
    Ok(RestoreJournalSummary {
        restore_id: folded.restore_id,
        snapshot_id: folded.snapshot_id,
        state,
        intent_count: folded.intents.len(),
        applied_count: folded.applied.len(),
        rolled_back_count: folded.rolled_back.len(),
        committed: folded.committed,
        rollback_complete: folded.rollback_complete,
    })
}

/// 成功保留在回滚区里的旧内容（供界面展示“已保留旧进度”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackBackup {
    pub index: usize,
    pub root_id: String,
    pub archive_path: String,
    pub target: PathBuf,
    pub backup: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub action: RestoreAction,
}

/// 恢复成功的结果。**只表示文件恢复完成，不包含启动结果**；
/// 引擎绝不创建进程。服务层应在拿到 `Ok(RestoreOutcome)` 之后单独调用启动并记录自己的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOutcome {
    pub restore_id: String,
    pub snapshot_id: String,
    pub restored_files: u64,
    pub created_files: u64,
    pub replaced_files: u64,
    pub deleted_files: u64,
    pub unchanged_files: u64,
    pub restored_bytes: u64,
    pub removed_bytes: u64,
    pub rollback_dir: PathBuf,
    pub journal_path: PathBuf,
    /// Replace/Delete 前的旧内容副本（恢复成功后仍保留，供用户回退/找回旧进度）。
    pub backups: Vec<RollbackBackup>,
}

/// 回滚/恢复报告的失败项。`index = None` 表示创建的目录无法清理。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackFailure {
    pub index: Option<usize>,
    pub message: String,
}

/// 一次回滚尝试的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackReport {
    pub complete: bool,
    pub rolled_back_items: Vec<usize>,
    pub failed_items: Vec<RollbackFailure>,
    pub interrupted: bool,
    pub message: String,
}

fn rollback_file_state(path: &Path) -> Result<Option<(u64, String)>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法读取目标 {}: {error}", path.display())),
        Ok(meta) => {
            if is_link_like(&meta) || !meta.is_file() {
                return Err(format!(
                    "目标 {} 已不是普通文件（链接、目录或特殊文件），拒绝回滚覆盖",
                    path.display()
                ));
            }
            let (size, sha) = hash_file(path).map_err(|error| error.message)?;
            Ok(Some((size, sha)))
        }
    }
}

fn restore_backup_atomically(
    backup: &Path,
    target: &Path,
    size: u64,
    sha256: &str,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(backup)
        .map_err(|error| format!("找不到回滚副本 {}: {error}", backup.display()))?;
    if is_link_like(&meta) || !meta.is_file() {
        return Err(format!("回滚副本 {} 不是普通文件", backup.display()));
    }
    let parent = target
        .parent()
        .ok_or_else(|| format!("目标 {} 没有父目录", target.display()))?;
    if let Err(error) = fs::symlink_metadata(parent) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(format!("无法读取目标父目录 {}: {error}", parent.display()));
        }
        fs::create_dir_all(parent)
            .map_err(|error| format!("无法创建目标父目录 {}: {error}", parent.display()))?;
    }
    let temp = parent.join(format!(".ghr-rb-{}.tmp", Uuid::new_v4().simple()));
    copy_regular_file_verified(backup, &temp, size, sha256)?;
    if let Err(error) = fs::rename(&temp, target) {
        let _ = fs::remove_file(&temp);
        return Err(format!("无法把回滚副本放回 {}: {error}", target.display()));
    }
    Ok(())
}

fn fingerprint_matches(
    state: &Option<(u64, String)>,
    size: Option<u64>,
    sha256: Option<&str>,
) -> bool {
    match state {
        Some((current_size, current_sha)) => {
            Some(*current_size) == size && Some(current_sha.as_str()) == sha256
        }
        None => false,
    }
}

/// 幂等回滚单个条目（只改该条目自己的目标文件）。
fn rollback_item(intent: &IntentData, prepared: bool) -> Result<(), String> {
    // 清理本条目遗留在目标目录的暂存临时文件（只删我们自己命名的普通文件）。
    if let Some(temp) = &intent.temp {
        match fs::symlink_metadata(temp) {
            Ok(meta) => {
                if is_link_like(&meta) || !meta.is_file() {
                    return Err(format!("暂存文件 {} 类型异常，拒绝清理", temp.display()));
                }
                fs::remove_file(temp)
                    .map_err(|error| format!("无法清理暂存文件 {}: {error}", temp.display()))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("无法读取暂存文件 {}: {error}", temp.display())),
        }
    }

    let state = rollback_file_state(&intent.target)?;
    let previous_matches = fingerprint_matches(
        &state,
        intent.previous_size,
        intent.previous_sha256.as_deref(),
    );

    match intent.action {
        RestoreAction::Create => match &state {
            None => Ok(()),
            Some((size, sha)) => {
                if prepared
                    && Some(*size) == intent.new_size
                    && intent.new_sha256.as_deref() == Some(sha.as_str())
                {
                    fs::remove_file(&intent.target).map_err(|error| {
                        format!(
                            "无法移除本次创建的文件 {}: {error}",
                            intent.target.display()
                        )
                    })
                } else {
                    Err(format!(
                        "目标 {} 的内容无法确认是本次恢复创建的，保留原件",
                        intent.target.display()
                    ))
                }
            }
        },
        RestoreAction::Replace => {
            if previous_matches {
                return Ok(());
            }
            if !prepared {
                return Err(format!(
                    "恢复前已记录意图但目标 {} 发生变化，无法安全回滚",
                    intent.target.display()
                ));
            }
            if let Some((size, sha)) = &state {
                let is_new = Some(*size) == intent.new_size
                    && intent.new_sha256.as_deref() == Some(sha.as_str());
                if !is_new {
                    return Err(format!(
                        "目标 {} 既不是恢复前内容也不是快照内容，拒绝覆盖",
                        intent.target.display()
                    ));
                }
            }
            let backup = intent
                .backup
                .as_ref()
                .ok_or_else(|| "日志缺少回滚副本路径".to_owned())?;
            restore_backup_atomically(
                backup,
                &intent.target,
                intent.previous_size.unwrap_or(0),
                intent.previous_sha256.as_deref().unwrap_or(""),
            )
        }
        RestoreAction::Delete => {
            if previous_matches {
                return Ok(());
            }
            match &state {
                None => {
                    if !prepared {
                        return Err(format!(
                            "恢复前已记录意图但目标 {} 已不存在，无法确认原内容",
                            intent.target.display()
                        ));
                    }
                    let backup = intent
                        .backup
                        .as_ref()
                        .ok_or_else(|| "日志缺少回滚副本路径".to_owned())?;
                    restore_backup_atomically(
                        backup,
                        &intent.target,
                        intent.previous_size.unwrap_or(0),
                        intent.previous_sha256.as_deref().unwrap_or(""),
                    )
                }
                Some(_) => Err(format!(
                    "目标 {} 已被其它内容替换，拒绝回滚覆盖",
                    intent.target.display()
                )),
            }
        }
    }
}

/// 根据 WAL 逆序回滚所有未完成条目（幂等，可重复调用）。绝不删除未知内容。
fn rollback_pending(
    rollback_dir: &Path,
    hooks: &mut dyn RestoreHooks,
) -> AppResult<RollbackReport> {
    let records = read_restore_journal(rollback_dir)?;
    let mut folded = fold_journal(&records)?;
    if folded.committed {
        return fail(
            codes::RESTORE_ALREADY_COMMITTED,
            "该恢复事务已提交，拒绝回滚",
            "RETRY",
        );
    }
    if folded.rollback_complete {
        return Ok(RollbackReport {
            complete: true,
            rolled_back_items: Vec::new(),
            failed_items: Vec::new(),
            interrupted: false,
            message: "该事务此前已回滚完成".to_owned(),
        });
    }

    let mut rolled_back_now = Vec::new();
    let mut failed: Vec<RollbackFailure> = Vec::new();
    let mut interrupted = false;
    let mut message = String::new();
    let indices: Vec<usize> = folded.intents.keys().rev().copied().collect();
    for index in indices {
        if folded.rolled_back.contains(&index) {
            continue;
        }
        let Some(intent) = folded.intents.get(&index).cloned() else {
            continue;
        };
        if let Err(error) = hooks.rollback_checkpoint(index) {
            interrupted = true;
            message = format!("回滚在条目 #{index} 前被中断: {}", error.message);
            break;
        }
        match rollback_item(&intent, folded.prepared.contains(&index)) {
            Ok(()) => {
                append_record(rollback_dir, &JournalRecord::RolledBack { index })?;
                folded.rolled_back.insert(index);
                rolled_back_now.push(index);
            }
            Err(error_message) => {
                append_record(
                    rollback_dir,
                    &JournalRecord::RollbackFailed {
                        index: Some(index),
                        message: error_message.clone(),
                    },
                )?;
                failed.push(RollbackFailure {
                    index: Some(index),
                    message: error_message,
                });
            }
        }
    }

    let all_items_rolled_back = folded
        .intents
        .keys()
        .all(|index| folded.rolled_back.contains(index));
    if !interrupted && failed.is_empty() && all_items_rolled_back {
        // 条目全部回滚后再逆序清理本次创建的目录（只能删空目录）。
        let created_dirs: Vec<PathBuf> = folded.mkdirs.clone();
        for dir in created_dirs.iter().rev() {
            match fs::symlink_metadata(dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    failed.push(RollbackFailure {
                        index: None,
                        message: format!("无法读取待清理目录 {}: {error}", dir.display()),
                    });
                    continue;
                }
                Ok(meta) => {
                    if is_link_like(&meta) || !meta.is_dir() {
                        failed.push(RollbackFailure {
                            index: None,
                            message: format!(
                                "创建的目录 {} 已被替换为其它类型，保留",
                                dir.display()
                            ),
                        });
                        continue;
                    }
                }
            }
            if let Err(error) = fs::remove_dir(dir) {
                if error.kind() != io::ErrorKind::NotFound {
                    failed.push(RollbackFailure {
                        index: None,
                        message: format!("无法移除本次创建的目录 {}: {error}", dir.display()),
                    });
                }
            }
        }
    }

    let complete = !interrupted && failed.is_empty() && all_items_rolled_back;
    if complete {
        append_record(
            rollback_dir,
            &JournalRecord::RollbackComplete {
                restore_id: folded.restore_id.clone(),
            },
        )?;
        message = "已按日志逆序回滚完成".to_owned();
    } else {
        if message.is_empty() {
            let failures: Vec<String> = failed
                .iter()
                .map(|failure| match failure.index {
                    Some(index) => format!("条目 #{index}: {}", failure.message),
                    None => failure.message.clone(),
                })
                .collect();
            message = failures.join("; ");
        }
        append_record(
            rollback_dir,
            &JournalRecord::RollbackIncomplete {
                restore_id: folded.restore_id.clone(),
                message: message.clone(),
            },
        )?;
    }
    Ok(RollbackReport {
        complete,
        rolled_back_items: rolled_back_now,
        failed_items: failed,
        interrupted,
        message,
    })
}

fn apply_item(
    rollback_dir: &Path,
    restore_id: &str,
    item: &RestoreItem,
    hooks: &mut dyn RestoreHooks,
) -> AppResult<Option<RollbackBackup>> {
    let short: String = restore_id.chars().take(8).collect();
    let temp_path = match item.action {
        RestoreAction::Create | RestoreAction::Replace => {
            let parent = item.target.parent().ok_or_else(|| {
                ApiError::new(
                    codes::RESTORE_TARGET_INVALID,
                    format!("目标 {} 没有父目录", item.target.display()),
                    "CHOOSE_ANOTHER",
                )
            })?;
            Some(parent.join(format!(".ghr-{short}-{}.tmp", item.index)))
        }
        RestoreAction::Delete => None,
    };
    let backup_path = match item.action {
        RestoreAction::Replace | RestoreAction::Delete => Some(
            rollback_dir
                .join(BACKUP_SUBDIR)
                .join(format!("{:06}.bin", item.index)),
        ),
        RestoreAction::Create => None,
    };

    let intent = JournalRecord::Intent {
        index: item.index,
        action: item.action,
        root_id: item.root_id.clone(),
        path: item.path.clone(),
        archive_path: item.archive_path.clone(),
        target: path_string(&item.target)?,
        temp: temp_path
            .as_ref()
            .map(|path| path_string(path))
            .transpose()?,
        backup: backup_path
            .as_ref()
            .map(|path| path_string(path))
            .transpose()?,
        previous_size: item.current_size,
        previous_sha256: item.current_sha256.clone(),
        new_size: item.snapshot_size,
        new_sha256: item.snapshot_sha256.clone(),
    };
    append_record(rollback_dir, &intent)?;
    hooks.checkpoint(RestoreCheckpoint::BeforeItem, item)?;

    // 1) 目标上已有不同内容：先复制到独立回滚区并校验副本。
    if matches!(item.action, RestoreAction::Replace | RestoreAction::Delete) {
        let current = inspect_path_code(&item.target)?;
        let Some((current_size, current_sha)) = current else {
            return fail(
                codes::RESTORE_TARGET_CHANGED,
                format!("预览后目标文件已消失: {}", item.target.display()),
                "RETRY_OR_RESTORE",
            );
        };
        if Some(current_size) != item.current_size
            || Some(current_sha.as_str()) != item.current_sha256.as_deref()
        {
            return fail(
                codes::RESTORE_TARGET_CHANGED,
                format!("预览后目标文件内容发生变化: {}", item.target.display()),
                "RETRY_OR_RESTORE",
            );
        }
        let backup = backup_path.as_ref().expect("backup path exists");
        if let Err(message) = copy_regular_file_verified(
            &item.target,
            backup,
            item.current_size.unwrap_or(0),
            item.current_sha256.as_deref().unwrap_or(""),
        ) {
            let _ = fs::remove_file(backup);
            return fail(
                codes::RESTORE_BACKUP_MISMATCH,
                format!("无法创建回滚副本: {message}"),
                "RETRY_OR_RESTORE",
            );
        }
    }

    // 2) 新内容先写到目标文件同目录的临时文件（同卷），写入并校验后再原子替换。
    if matches!(item.action, RestoreAction::Create | RestoreAction::Replace) {
        let staged = item.staged.as_ref().ok_or_else(|| {
            ApiError::new(
                codes::RESTORE_PLAN_MISMATCH,
                "计划缺少 staging 来源文件",
                "RETRY_OR_RESTORE",
            )
        })?;
        let temp = temp_path.as_ref().expect("temp path exists");
        if let Err(message) = copy_regular_file_verified(
            staged,
            temp,
            item.snapshot_size.unwrap_or(0),
            item.snapshot_sha256.as_deref().unwrap_or(""),
        ) {
            return fail(
                codes::RESTORE_STAGED_CHANGED,
                format!("staging 内容在恢复前发生变化: {message}"),
                "CHOOSE_ANOTHER",
            );
        }
    }

    hooks.checkpoint(RestoreCheckpoint::Prepared, item)?;
    append_record(rollback_dir, &JournalRecord::Prepared { index: item.index })?;

    // 3) 原子替换 / 删除。失败时原始目标要么未变、要么已完整备份。
    match item.action {
        RestoreAction::Create => {
            match fs::symlink_metadata(&item.target) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return fail(
                        codes::RESTORE_TARGET_CHANGED,
                        format!("预览后目标位置出现新文件: {}", item.target.display()),
                        "RETRY_OR_RESTORE",
                    )
                }
                Err(error) => {
                    return fail(
                        codes::RESTORE_TARGET_SCAN_FAILED,
                        format!("无法读取目标 {}: {error}", item.target.display()),
                        "RETRY_OR_RESTORE",
                    )
                }
            }
            fs::rename(temp_path.as_ref().expect("temp path exists"), &item.target).map_err(
                |error| {
                    ApiError::new(
                        codes::RESTORE_APPLY_FAILED,
                        format!("无法放置新文件 {}: {error}", item.target.display()),
                        "RETRY_OR_RESTORE",
                    )
                },
            )?;
        }
        RestoreAction::Replace => {
            let current = inspect_path_code(&item.target)?;
            let Some((current_size, current_sha)) = current else {
                return fail(
                    codes::RESTORE_TARGET_CHANGED,
                    format!("预览后目标文件已消失: {}", item.target.display()),
                    "RETRY_OR_RESTORE",
                );
            };
            if Some(current_size) != item.current_size
                || Some(current_sha.as_str()) != item.current_sha256.as_deref()
            {
                return fail(
                    codes::RESTORE_TARGET_CHANGED,
                    format!("预览后目标文件内容发生变化: {}", item.target.display()),
                    "RETRY_OR_RESTORE",
                );
            }
            fs::rename(temp_path.as_ref().expect("temp path exists"), &item.target).map_err(
                |error| {
                    ApiError::new(
                        codes::RESTORE_APPLY_FAILED,
                        format!("无法替换目标文件 {}: {error}", item.target.display()),
                        "RETRY_OR_RESTORE",
                    )
                },
            )?;
        }
        RestoreAction::Delete => {
            let current = inspect_path_code(&item.target)?;
            let Some((current_size, current_sha)) = current else {
                return fail(
                    codes::RESTORE_TARGET_CHANGED,
                    format!("预览后待移除文件已消失: {}", item.target.display()),
                    "RETRY_OR_RESTORE",
                );
            };
            if Some(current_size) != item.current_size
                || Some(current_sha.as_str()) != item.current_sha256.as_deref()
            {
                return fail(
                    codes::RESTORE_TARGET_CHANGED,
                    format!("预览后待移除文件内容发生变化: {}", item.target.display()),
                    "RETRY_OR_RESTORE",
                );
            }
            fs::remove_file(&item.target).map_err(|error| {
                ApiError::new(
                    codes::RESTORE_APPLY_FAILED,
                    format!("无法移除目标文件 {}: {error}", item.target.display()),
                    "RETRY_OR_RESTORE",
                )
            })?;
        }
    }

    hooks.checkpoint(RestoreCheckpoint::AfterApplied, item)?;
    append_record(rollback_dir, &JournalRecord::Applied { index: item.index })?;

    Ok(backup_path.map(|backup| RollbackBackup {
        index: item.index,
        root_id: item.root_id.clone(),
        archive_path: item.archive_path.clone(),
        target: item.target.clone(),
        backup,
        size: item.current_size.unwrap_or(0),
        sha256: item.current_sha256.clone().unwrap_or_default(),
        action: item.action,
    }))
}

fn collect_missing_dirs(parent: &Path, missing: &mut Vec<PathBuf>) -> AppResult<()> {
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut current = parent.to_path_buf();
    loop {
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_like(&meta) {
                    return fail(
                        codes::RESTORE_TARGET_LINK_NOT_ALLOWED,
                        format!(
                            "目标上级目录 {} 是符号链接或重解析点，已拒绝",
                            current.display()
                        ),
                        "CHOOSE_ANOTHER",
                    );
                }
                if !meta.is_dir() {
                    return fail(
                        codes::RESTORE_TARGET_CONFLICT,
                        format!("目标上级路径 {} 不是目录", current.display()),
                        "CHOOSE_ANOTHER",
                    );
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                chain.push(current.clone());
                let Some(next) = current.parent() else {
                    return fail(
                        codes::RESTORE_TARGET_INVALID,
                        format!("目标上级路径不存在: {}", parent.display()),
                        "CHOOSE_ANOTHER",
                    );
                };
                current = next.to_path_buf();
            }
            Err(error) => {
                return fail(
                    codes::RESTORE_TARGET_SCAN_FAILED,
                    format!("无法读取目标上级路径 {}: {error}", current.display()),
                    "CHECK_PATH",
                )
            }
        }
    }
    for dir in chain.iter().rev() {
        if !missing.contains(dir) {
            missing.push(dir.clone());
        }
    }
    Ok(())
}

fn verify_restored_targets(plan: &RestorePlan, manifest: &SnapshotManifest) -> AppResult<()> {
    for root in &manifest.roots {
        let Some(target) = plan.targets.iter().find(|t| t.root_id == root.root_id) else {
            return fail(
                codes::RESTORE_VERIFY_FAILED,
                format!("恢复结果缺少 root {} 的目标", root.root_id),
                "RETRY_OR_RESTORE",
            );
        };
        match root.kind {
            ManifestRootKind::File => {
                let Some(file) = manifest
                    .files
                    .iter()
                    .find(|file| file.root_id == root.root_id)
                else {
                    return fail(
                        codes::RESTORE_VERIFY_FAILED,
                        format!("恢复结果缺少单文件根 {} 的记录", root.root_id),
                        "RETRY_OR_RESTORE",
                    );
                };
                let current = inspect_path_code(&target.path)?;
                let Some((size, sha)) = current else {
                    return fail(
                        codes::RESTORE_VERIFY_FAILED,
                        format!("恢复后文件不存在: {}", target.path.display()),
                        "RETRY_OR_RESTORE",
                    );
                };
                if size != file.size || sha != file.sha256 {
                    return fail(
                        codes::RESTORE_VERIFY_FAILED,
                        format!("恢复后文件指纹不匹配: {}", target.path.display()),
                        "RETRY_OR_RESTORE",
                    );
                }
            }
            ManifestRootKind::Directory => {
                let desired: Vec<&SnapshotFile> = manifest
                    .files
                    .iter()
                    .filter(|file| file.root_id == root.root_id)
                    .collect();
                let strategy = target.directory_strategy.unwrap_or(plan.default_strategy);
                match strategy {
                    DirectoryStrategy::Replace => {
                        let current = match fs::symlink_metadata(&target.path) {
                            Ok(meta) if is_link_like(&meta) => {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后目标根变成链接: {}", target.path.display()),
                                    "RETRY_OR_RESTORE",
                                )
                            }
                            Ok(meta) if meta.is_dir() => walk_target_files(&target.path)?,
                            Ok(_) => {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后目标根不是目录: {}", target.path.display()),
                                    "RETRY_OR_RESTORE",
                                )
                            }
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                if desired.is_empty() {
                                    BTreeMap::new()
                                } else {
                                    return fail(
                                        codes::RESTORE_VERIFY_FAILED,
                                        format!("恢复后目标目录不存在: {}", target.path.display()),
                                        "RETRY_OR_RESTORE",
                                    );
                                }
                            }
                            Err(error) => {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("无法核对恢复结果 {}: {error}", target.path.display()),
                                    "RETRY_OR_RESTORE",
                                )
                            }
                        };
                        if current.len() != desired.len() {
                            return fail(
                                codes::RESTORE_VERIFY_FAILED,
                                format!(
                                    "恢复后目标目录文件数 {} 与快照 {} 不一致: {}",
                                    current.len(),
                                    desired.len(),
                                    target.path.display()
                                ),
                                "RETRY_OR_RESTORE",
                            );
                        }
                        for file in &desired {
                            let Some(entry) = current.get(&file.path.to_lowercase()) else {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后缺少文件: {}/{}", file.root_id, file.path),
                                    "RETRY_OR_RESTORE",
                                );
                            };
                            if entry.size != file.size || entry.sha256 != file.sha256 {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后文件指纹不匹配: {}/{}", file.root_id, file.path),
                                    "RETRY_OR_RESTORE",
                                );
                            }
                        }
                    }
                    DirectoryStrategy::Merge => {
                        for file in &desired {
                            let path = join_relative_path(&target.path, &file.path);
                            let current = inspect_path_code(&path)?;
                            let Some((size, sha)) = current else {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后缺少文件: {}", path.display()),
                                    "RETRY_OR_RESTORE",
                                );
                            };
                            if size != file.size || sha != file.sha256 {
                                return fail(
                                    codes::RESTORE_VERIFY_FAILED,
                                    format!("恢复后文件指纹不匹配: {}", path.display()),
                                    "RETRY_OR_RESTORE",
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// 重启后对“WAL 已标记 Committed”的恢复事务做只读最终事实核验，不写任何文件、不重放恢复。
///
/// 核对口径：
/// * 从清单的 `rootId -> 目标` 映射重新解析目标路径（规范化时拒绝经过链接/重解析点的上级路径）；
/// * 清单中每个文件都必须仍存在、是普通文件（不经过符号链接/重解析点），大小与 SHA-256 一致；
/// * 目录根按计划策略核对：`MERGE` 只要求清单登记的文件一致（快照外文件本就允许存在），
///   `REPLACE` 还要求目录内文件集合与清单完全一致（旧的多余文件必须已删除）；
/// * 计划中的 `DELETE` 项目标必须不存在；计划的 Create/Replace 项必须与清单登记一致，
///   防止计划被改写后指向清单之外的目标。
///
/// 任何缺失、类型变化、链接、越界或摘要不一致都会返回错误，调用方不得把任务标成成功。
pub fn verify_restore_result(plan: &RestorePlan, manifest: &SnapshotManifest) -> AppResult<()> {
    if plan.snapshot_id != manifest.snapshot_id {
        return fail(
            codes::RESTORE_PLAN_MISMATCH,
            format!(
                "恢复计划与快照清单不是同一个 snapshotId（{} / {}）",
                plan.snapshot_id, manifest.snapshot_id
            ),
            "REVIEW_TASK",
        );
    }
    let verify_failed =
        |message: String| ApiError::new(codes::RESTORE_VERIFY_FAILED, message, "REVIEW_TASK");

    // 计划里的写入项必须能在清单中找到且指纹与清单完全一致；否则计划已不可信。
    for item in &plan.items {
        if matches!(item.action, RestoreAction::Create | RestoreAction::Replace) {
            let Some(file) = manifest
                .files
                .iter()
                .find(|file| file.root_id == item.root_id && file.path == item.path)
            else {
                return fail(
                    codes::RESTORE_PLAN_MISMATCH,
                    format!("恢复计划包含清单外的文件: {}/{}", item.root_id, item.path),
                    "REVIEW_TASK",
                );
            };
            if item.snapshot_size != Some(file.size)
                || item.snapshot_sha256.as_deref() != Some(file.sha256.as_str())
            {
                return fail(
                    codes::RESTORE_PLAN_MISMATCH,
                    format!(
                        "恢复计划中 {}/{} 的大小或摘要与清单不一致",
                        item.root_id, item.path
                    ),
                    "REVIEW_TASK",
                );
            }
        }
    }

    for root in &manifest.roots {
        let Some(target) = plan
            .targets
            .iter()
            .find(|target| target.root_id == root.root_id)
        else {
            return Err(verify_failed(format!(
                "最终核对缺少 root {} 的目标映射",
                root.root_id
            )));
        };
        // 重新规范化目标根：上级路径若是链接/重解析点或不可读，直接拒绝（不跟随）。
        let normalized = normalize_target(&target.path)?;
        match root.kind {
            ManifestRootKind::File => {
                let Some(file) = manifest
                    .files
                    .iter()
                    .find(|file| file.root_id == root.root_id)
                else {
                    return Err(verify_failed(format!(
                        "单文件根 {} 缺少清单文件记录",
                        root.root_id
                    )));
                };
                match inspect_path_code(&normalized)? {
                    None => {
                        return Err(verify_failed(format!(
                            "恢复后文件不存在: {}",
                            normalized.display()
                        )))
                    }
                    Some((size, sha)) if size != file.size || sha != file.sha256 => {
                        return Err(verify_failed(format!(
                            "恢复后文件指纹不匹配: {}",
                            normalized.display()
                        )))
                    }
                    Some(_) => {}
                }
            }
            ManifestRootKind::Directory => {
                let desired: Vec<&SnapshotFile> = manifest
                    .files
                    .iter()
                    .filter(|file| file.root_id == root.root_id)
                    .collect();
                for file in &desired {
                    // 中间目录若被替换为链接/普通文件，或最后一段变成目录，都会在这里被拒绝。
                    check_desired_path(&normalized, &file.path)?;
                }
                let strategy = target.directory_strategy.unwrap_or(plan.default_strategy);
                match strategy {
                    DirectoryStrategy::Replace => {
                        let current = match fs::symlink_metadata(&normalized) {
                            Ok(meta) if is_link_like(&meta) => {
                                return Err(verify_failed(format!(
                                    "恢复后目标根变成链接: {}",
                                    normalized.display()
                                )))
                            }
                            Ok(meta) if meta.is_dir() => walk_target_files(&normalized)?,
                            Ok(_) => {
                                return Err(verify_failed(format!(
                                    "恢复后目标根不是目录: {}",
                                    normalized.display()
                                )))
                            }
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                if desired.is_empty() {
                                    BTreeMap::new()
                                } else {
                                    return Err(verify_failed(format!(
                                        "恢复后目标目录不存在: {}",
                                        normalized.display()
                                    )));
                                }
                            }
                            Err(error) => {
                                return Err(verify_failed(format!(
                                    "无法核对恢复结果 {}: {error}",
                                    normalized.display()
                                )))
                            }
                        };
                        if current.len() != desired.len() {
                            return Err(verify_failed(format!(
                                "恢复后目标目录文件数 {} 与快照 {} 不一致: {}",
                                current.len(),
                                desired.len(),
                                normalized.display()
                            )));
                        }
                        for file in &desired {
                            let Some(entry) = current.get(&file.path.to_lowercase()) else {
                                return Err(verify_failed(format!(
                                    "恢复后缺少文件: {}/{}",
                                    file.root_id, file.path
                                )));
                            };
                            if entry.size != file.size || entry.sha256 != file.sha256 {
                                return Err(verify_failed(format!(
                                    "恢复后文件指纹不匹配: {}/{}",
                                    file.root_id, file.path
                                )));
                            }
                        }
                    }
                    DirectoryStrategy::Merge => {
                        for file in &desired {
                            let path = join_relative_path(&normalized, &file.path);
                            match inspect_path_code(&path)? {
                                None => {
                                    return Err(verify_failed(format!(
                                        "恢复后缺少文件: {}",
                                        path.display()
                                    )))
                                }
                                Some((size, sha)) if size != file.size || sha != file.sha256 => {
                                    return Err(verify_failed(format!(
                                        "恢复后文件指纹不匹配: {}",
                                        path.display()
                                    )))
                                }
                                Some(_) => {}
                            }
                        }
                    }
                }
                // REPLACE 策略下被删除的旧文件必须确实不存在（不把新产生的同名文件当成功）。
                for item in plan.items.iter().filter(|item| {
                    item.root_id == root.root_id && item.action == RestoreAction::Delete
                }) {
                    if !is_safe_relative_path(&item.path) {
                        return fail(
                            codes::RESTORE_PLAN_MISMATCH,
                            format!("恢复计划中的删除项路径不合法: {}", item.path),
                            "REVIEW_TASK",
                        );
                    }
                    check_desired_path(&normalized, &item.path)?;
                    let path = join_relative_path(&normalized, &item.path);
                    match fs::symlink_metadata(&path) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            return Err(verify_failed(format!(
                                "恢复后应删除的文件仍存在: {}",
                                path.display()
                            )))
                        }
                        Err(error) => {
                            return Err(verify_failed(format!(
                                "无法核对应该删除的文件 {}: {error}",
                                path.display()
                            )))
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn rollback_error(original: ApiError, report: &RollbackReport, rollback_dir: &Path) -> ApiError {
    if report.complete {
        ApiError::new(
            original.code.as_str(),
            format!(
                "{}；已按日志逆序回滚，目标已恢复为操作前状态",
                original.message
            ),
            original.next.as_str(),
        )
    } else {
        let failures = if report.interrupted {
            report.message.clone()
        } else {
            report
                .failed_items
                .iter()
                .map(|failure| match failure.index {
                    Some(index) => format!("条目 #{index}: {}", failure.message),
                    None => failure.message.clone(),
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        ApiError::new(
            codes::RESTORE_ROLLBACK_FAILED,
            format!(
                "恢复失败且回滚未完成：{}；{}。原件与回滚副本保留在 {}，可调用 recover_restore 继续回滚。",
                original.message,
                failures,
                rollback_dir.display()
            ),
            "RETRY_OR_RESTORE",
        )
    }
}

/// 执行恢复（无注入钩子）。只有全部条目成功且提交后核对通过才返回 `Ok`。
pub fn execute_restore(
    plan: &RestorePlan,
    staged: &StagedSnapshot,
    rollback_dir: &Path,
) -> AppResult<RestoreOutcome> {
    let mut hooks = NoopRestoreHooks;
    execute_restore_with_hooks(plan, staged, rollback_dir, &mut hooks)
}

/// 执行恢复（可注入检查点/故障）。`rollback_dir` 必须是尚不存在或空目录，
/// 且不能与任何目标或 staging 目录重叠。执行前会重新校验 staging 并重新生成差异，
/// 与传入计划不一致时返回 `RESTORE_PLAN_STALE`，不写任何目标。
///
/// `Ok(RestoreOutcome)` 只代表恢复完成；启动是服务层独立的一步，引擎不启动进程。
pub fn execute_restore_with_hooks(
    plan: &RestorePlan,
    staged: &StagedSnapshot,
    rollback_dir: &Path,
    hooks: &mut dyn RestoreHooks,
) -> AppResult<RestoreOutcome> {
    verify_staged(staged)?;
    if plan.manifest_sha256 != staged.manifest_sha256
        || plan.snapshot_id != staged.manifest.snapshot_id
    {
        return fail(
            codes::RESTORE_PLAN_MISMATCH,
            "恢复计划与已校验的 staging 快照不一致",
            "RETRY_OR_RESTORE",
        );
    }
    let fresh = build_restore_plan(staged, &plan.targets, plan.default_strategy)?;
    if fresh != *plan {
        return fail(
            codes::RESTORE_PLAN_STALE,
            "预览后目标内容发生变化，请重新生成差异预览后再恢复",
            "RETRY_OR_RESTORE",
        );
    }

    let rollback_root = normalize_absolute_path(rollback_dir).map_err(|_| {
        ApiError::new(
            codes::RESTORE_TARGET_INVALID,
            format!(
                "回滚目录必须是本机绝对路径、UTF-8 且不经过链接: {}",
                rollback_dir.display()
            ),
            "CHECK_PATH",
        )
    })?;
    for target in &plan.targets {
        if crate::path_policy::paths_overlap(&rollback_root, &target.path) {
            return fail(
                codes::RESTORE_ROLLBACK_OVERLAP,
                "回滚目录不能与任何恢复目标重叠",
                "CHECK_PATH",
            );
        }
    }
    if crate::path_policy::paths_overlap(&rollback_root, &staged.staging_dir) {
        return fail(
            codes::RESTORE_ROLLBACK_OVERLAP,
            "回滚目录不能与 staging 目录重叠",
            "CHECK_PATH",
        );
    }
    if fs::symlink_metadata(journal_path(&rollback_root)).is_ok() {
        return fail(
            codes::RESTORE_RECOVERY_REQUIRED,
            format!(
                "回滚目录 {} 中已有未完成/已完成的恢复日志；请先调用 recover_restore 处理或换用新的回滚目录",
                rollback_root.display()
            ),
            "RETRY_OR_RESTORE",
        );
    }
    match prepare_empty_dir(&rollback_root) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return fail(
                codes::RESTORE_ROLLBACK_DIR_NOT_EMPTY,
                "回滚目录必须是空目录（或尚不存在）",
                "CHECK_PATH",
            )
        }
        Err(error) => {
            return fail(
                codes::RESTORE_ROLLBACK_DIR_NOT_EMPTY,
                format!("无法准备回滚目录 {}: {error}", rollback_root.display()),
                "CHECK_PATH",
            )
        }
    }
    fs::create_dir(rollback_root.join(BACKUP_SUBDIR)).map_err(|error| {
        ApiError::new(
            codes::RESTORE_JOURNAL_FAILED,
            format!("无法创建回滚副本目录: {error}"),
            "RETRY_OR_RESTORE",
        )
    })?;

    let restore_id = Uuid::new_v4().to_string();
    let created_at = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    append_record(
        &rollback_root,
        &JournalRecord::Begin {
            restore_id: restore_id.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            manifest_sha256: plan.manifest_sha256.clone(),
            created_at,
        },
    )?;
    let journal = journal_path(&rollback_root);

    if plan.items.is_empty() {
        append_record(
            &rollback_root,
            &JournalRecord::Committed {
                restore_id: restore_id.clone(),
            },
        )?;
        return Ok(RestoreOutcome {
            restore_id,
            snapshot_id: plan.snapshot_id.clone(),
            restored_files: 0,
            created_files: 0,
            replaced_files: 0,
            deleted_files: 0,
            unchanged_files: plan.unchanged_files,
            restored_bytes: 0,
            removed_bytes: 0,
            rollback_dir: rollback_root,
            journal_path: journal,
            backups: Vec::new(),
        });
    }

    // 预先收集并逐个创建缺失目录（每个 Mkdir 都先写日志）。
    let mut missing_dirs: Vec<PathBuf> = Vec::new();
    let mkdir_prepare = (|| -> AppResult<()> {
        for item in &plan.items {
            if matches!(item.action, RestoreAction::Create | RestoreAction::Replace) {
                let parent = item.target.parent().ok_or_else(|| {
                    ApiError::new(
                        codes::RESTORE_TARGET_INVALID,
                        format!("目标 {} 没有父目录", item.target.display()),
                        "CHOOSE_ANOTHER",
                    )
                })?;
                collect_missing_dirs(parent, &mut missing_dirs)?;
            }
        }
        Ok(())
    })();
    if let Err(error) = mkdir_prepare {
        let report = rollback_pending(&rollback_root, hooks)?;
        return Err(rollback_error(error, &report, &rollback_root));
    }
    let mut applied_backups: Vec<RollbackBackup> = Vec::new();
    let mut apply_error: Option<ApiError> = None;
    for dir in &missing_dirs {
        let result = (|| -> AppResult<()> {
            append_record(
                &rollback_root,
                &JournalRecord::Mkdir {
                    path: path_string(dir)?,
                },
            )?;
            match fs::create_dir(dir) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => fail(
                    codes::RESTORE_TARGET_CONFLICT,
                    format!("预览后目标目录 {} 已被占用", dir.display()),
                    "RETRY_OR_RESTORE",
                ),
                Err(error) => fail(
                    codes::RESTORE_APPLY_FAILED,
                    format!("无法创建目标目录 {}: {error}", dir.display()),
                    "RETRY_OR_CHECK_DISK",
                ),
            }
        })();
        if let Err(error) = result {
            apply_error = Some(error);
            break;
        }
    }

    if apply_error.is_none() {
        for item in &plan.items {
            match apply_item(&rollback_root, &restore_id, item, hooks) {
                Ok(backup) => {
                    if let Some(backup) = backup {
                        applied_backups.push(backup);
                    }
                }
                Err(error) => {
                    let _ = append_record(
                        &rollback_root,
                        &JournalRecord::ApplyFailed {
                            index: item.index,
                            message: error.message.clone(),
                        },
                    );
                    apply_error = Some(error);
                    break;
                }
            }
        }
    }

    if apply_error.is_none() {
        match verify_restored_targets(plan, &staged.manifest) {
            Ok(()) => {
                append_record(
                    &rollback_root,
                    &JournalRecord::Committed {
                        restore_id: restore_id.clone(),
                    },
                )?;
                return Ok(RestoreOutcome {
                    restore_id,
                    snapshot_id: plan.snapshot_id.clone(),
                    restored_files: plan.create_files + plan.replace_files,
                    created_files: plan.create_files,
                    replaced_files: plan.replace_files,
                    deleted_files: plan.delete_files,
                    unchanged_files: plan.unchanged_files,
                    restored_bytes: plan.restore_bytes,
                    removed_bytes: plan.delete_bytes,
                    rollback_dir: rollback_root,
                    journal_path: journal,
                    backups: applied_backups,
                });
            }
            Err(error) => {
                let _ = append_record(
                    &rollback_root,
                    &JournalRecord::CheckpointFailed {
                        message: error.message.clone(),
                    },
                );
                apply_error = Some(error);
            }
        }
    }

    let original = apply_error.unwrap_or_else(|| {
        ApiError::new(
            codes::RESTORE_APPLY_FAILED,
            "恢复过程中出现未知失败",
            "RETRY_OR_RESTORE",
        )
    });
    let report = match rollback_pending(&rollback_root, hooks) {
        Ok(report) => report,
        Err(error) => {
            return Err(ApiError::new(
                codes::RESTORE_ROLLBACK_FAILED,
                format!(
                    "恢复失败（{}），且回滚过程出错（{}）。原件与回滚副本保留在 {}，可调用 recover_restore 继续回滚。",
                    original.message,
                    error.message,
                    rollback_root.display()
                ),
                "RETRY_OR_RESTORE",
            ))
        }
    };
    Err(rollback_error(original, &report, &rollback_root))
}

/// 崩溃/回滚失败后的恢复结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRecovery {
    pub restore_id: String,
    pub already_committed: bool,
    pub already_rolled_back: bool,
    pub rolled_back_items: Vec<usize>,
    pub failed_items: Vec<RollbackFailure>,
    pub rollback_complete: bool,
    pub journal_path: PathBuf,
}

/// 重启/回滚失败后调用：读取回滚目录中的 WAL，逆序回滚到操作前状态。
/// 已提交的事务不会被回滚；已回滚完成的事务直接返回；失败时返回可恢复错误并保留日志与副本。
pub fn recover_restore(rollback_dir: &Path) -> AppResult<RestoreRecovery> {
    let mut hooks = NoopRestoreHooks;
    recover_restore_with_hooks(rollback_dir, &mut hooks)
}

pub fn recover_restore_with_hooks(
    rollback_dir: &Path,
    hooks: &mut dyn RestoreHooks,
) -> AppResult<RestoreRecovery> {
    let records = read_restore_journal(rollback_dir)?;
    let folded = fold_journal(&records)?;
    let journal = journal_path(rollback_dir);
    if folded.committed {
        return Ok(RestoreRecovery {
            restore_id: folded.restore_id,
            already_committed: true,
            already_rolled_back: false,
            rolled_back_items: Vec::new(),
            failed_items: Vec::new(),
            rollback_complete: false,
            journal_path: journal,
        });
    }
    if folded.rollback_complete {
        return Ok(RestoreRecovery {
            restore_id: folded.restore_id,
            already_committed: false,
            already_rolled_back: true,
            rolled_back_items: Vec::new(),
            failed_items: Vec::new(),
            rollback_complete: true,
            journal_path: journal,
        });
    }
    let restore_id = folded.restore_id.clone();
    let report = rollback_pending(rollback_dir, hooks)?;
    if !report.complete {
        return fail(
            codes::RESTORE_ROLLBACK_FAILED,
            format!(
                "回滚仍未完成：{}。日志与回滚副本保留在 {}，可再次调用 recover_restore。",
                report.message,
                rollback_dir.display()
            ),
            "RETRY_OR_RESTORE",
        );
    }
    Ok(RestoreRecovery {
        restore_id,
        already_committed: false,
        already_rolled_back: false,
        rolled_back_items: report.rolled_back_items,
        failed_items: report.failed_items,
        rollback_complete: true,
        journal_path: journal,
    })
}
