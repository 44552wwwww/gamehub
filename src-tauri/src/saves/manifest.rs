//! 快照清单（manifest.json）的结构、校验与摘要。
//!
//! 清单本身不包含任何原设备绝对路径：`roots[].path` 只是归档命名空间里的标签
//! （本引擎生成时等于 `rootId`），本机文件名由调用方恢复时的 `rootId -> 目标路径` 映射决定。
//! `files[].path` 是相对所属根的路径（只用正斜杠）；归档条目名固定为 `rootId/path`。
//! 单文件根的清单路径固定为 `content`。

use crate::error::{ApiError, AppResult};
use crate::models::RootKind;
use crate::saves::codes;
use crate::saves::util::{
    fail, is_safe_relative_path, is_sha256_hex, is_valid_root_id, sha256_bytes, SaveLimits,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 快照清单 schema 版本。
pub const SNAPSHOT_SCHEMA_VERSION: &str = "1.0";
/// 归档文件名固定为 `save.zip`。
pub const ARCHIVE_FILE_NAME: &str = "save.zip";
/// 清单文件名固定为 `manifest.json`。
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
/// 单文件根在清单里的固定相对路径。
pub const FILE_ROOT_CONTENT_PATH: &str = "content";

/// 清单中的根类型（小写序列化，与规格示例 `"kind": "directory"` 一致）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ManifestRootKind {
    Directory,
    File,
}

impl From<RootKind> for ManifestRootKind {
    fn from(kind: RootKind) -> Self {
        match kind {
            RootKind::Directory => Self::Directory,
            RootKind::File => Self::File,
        }
    }
}

/// 清单里的一个登记根。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestRoot {
    pub root_id: String,
    /// 归档命名空间里的标签；由本引擎生成时等于 `rootId`。不得是绝对路径。
    pub path: String,
    pub kind: ManifestRootKind,
}

/// 清单里的一个文件条目。`path` 相对所属根；归档条目名为 `rootId/path`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotFile {
    pub root_id: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

impl SnapshotFile {
    /// 归档条目名固定为 `rootId/relativePath`（只用正斜杠）。
    pub fn archive_path(&self) -> String {
        format!("{}/{}", self.root_id, self.path)
    }
}

/// 归档对象引用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveRef {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// 快照清单。字段与规格 13 节一致，并额外要求 `archive.sha256` 与 `files[].sha256`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotManifest {
    pub schema_version: String,
    pub game_id: String,
    pub game_name: String,
    pub snapshot_id: String,
    pub parent_id: Option<String>,
    pub created_at: String,
    pub roots: Vec<ManifestRoot>,
    pub archive: ArchiveRef,
    pub files: Vec<SnapshotFile>,
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::MANIFEST_INVALID, message, "RESTORE_FROM_CLOUD")
}

fn validate_label(name: &str, value: &str, max_len: usize) -> AppResult<()> {
    if value.trim().is_empty() || value.chars().count() > max_len {
        return Err(invalid(format!("清单字段 {name} 为空或过长")));
    }
    Ok(())
}

impl SnapshotManifest {
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// 已校验清单的总展开字节数（溢出时返回 `None`）。
    pub fn total_bytes(&self) -> Option<u64> {
        self.files
            .iter()
            .try_fold(0u64, |sum, file| sum.checked_add(file.size))
    }

    pub fn root(&self, root_id: &str) -> Option<&ManifestRoot> {
        self.roots.iter().find(|root| root.root_id == root_id)
    }

    /// 结构、路径、唯一性、文件根约束和大小上限校验。
    /// 任何一项不合法都拒绝整份清单（摘要只用于检测损坏，不能绕过这里的校验）。
    pub fn validate(&self, limits: &SaveLimits) -> AppResult<()> {
        if self.schema_version != SNAPSHOT_SCHEMA_VERSION {
            return fail(
                codes::MANIFEST_SCHEMA_UNSUPPORTED,
                format!("不支持的快照清单 schemaVersion: {}", self.schema_version),
                "RESTORE_FROM_CLOUD",
            );
        }
        validate_label("gameId", &self.game_id, 256)?;
        validate_label("gameName", &self.game_name, 512)?;
        validate_label("snapshotId", &self.snapshot_id, 256)?;
        if let Some(parent_id) = &self.parent_id {
            validate_label("parentId", parent_id, 256)?;
        }
        if chrono::DateTime::parse_from_rfc3339(&self.created_at).is_err() {
            return Err(invalid("createdAt 必须是带时区偏移的 ISO 8601 时间"));
        }
        if self.roots.is_empty() {
            return Err(invalid("清单没有登记根"));
        }
        if self.files.is_empty() {
            return fail(codes::SAVE_EMPTY, "空存档不生成快照", "CHECK_PATH");
        }

        let mut root_kinds: HashMap<&str, ManifestRootKind> = HashMap::new();
        let mut root_ids_lower: HashSet<String> = HashSet::new();
        let mut root_labels_lower: HashSet<String> = HashSet::new();
        for root in &self.roots {
            if !is_valid_root_id(&root.root_id) {
                return Err(invalid(format!("rootId 不合法: {}", root.root_id)));
            }
            if !root_ids_lower.insert(root.root_id.to_lowercase()) {
                return Err(invalid(format!("rootId 重复: {}", root.root_id)));
            }
            if !is_safe_relative_path(&root.path) {
                return Err(invalid(format!(
                    "roots[].path 必须是安全的相对标签: {}",
                    root.path
                )));
            }
            if !root_labels_lower.insert(root.path.to_lowercase()) {
                return Err(invalid(format!("roots[].path 重复: {}", root.path)));
            }
            root_kinds.insert(root.root_id.as_str(), root.kind);
        }

        if self.archive.path != ARCHIVE_FILE_NAME {
            return Err(invalid("archive.path 必须是 save.zip"));
        }
        if !is_sha256_hex(&self.archive.sha256) {
            return Err(invalid("archive.sha256 必须是 64 位小写 SHA-256"));
        }

        if self.files.len() as u64 > limits.max_files {
            return fail(
                codes::MANIFEST_LIMIT_EXCEEDED,
                format!(
                    "清单文件数 {} 超过上限 {}",
                    self.files.len(),
                    limits.max_files
                ),
                "RESTORE_FROM_CLOUD",
            );
        }

        let mut total: u64 = 0;
        let mut seen: HashSet<String> = HashSet::new();
        let mut file_root_counts: HashMap<&str, usize> = HashMap::new();
        for file in &self.files {
            let Some(kind) = root_kinds.get(file.root_id.as_str()).copied() else {
                return Err(invalid(format!(
                    "文件条目引用了未登记的 rootId: {}",
                    file.root_id
                )));
            };
            if !is_safe_relative_path(&file.path) {
                return Err(invalid(format!(
                    "文件路径不安全: {}/{}",
                    file.root_id, file.path
                )));
            }
            if kind == ManifestRootKind::File && file.path != FILE_ROOT_CONTENT_PATH {
                return Err(invalid(format!(
                    "单文件根的清单路径必须固定为 content: {}",
                    file.root_id
                )));
            }
            if !is_sha256_hex(&file.sha256) {
                return Err(invalid(format!(
                    "文件摘要不是 64 位小写 SHA-256: {}/{}",
                    file.root_id, file.path
                )));
            }
            let archive_path = format!("{}/{}", file.root_id, file.path).to_lowercase();
            if !seen.insert(archive_path) {
                return fail(
                    codes::MANIFEST_DUPLICATE_ENTRY,
                    format!("清单条目重复: {}/{}", file.root_id, file.path),
                    "RESTORE_FROM_CLOUD",
                );
            }
            total = total
                .checked_add(file.size)
                .ok_or_else(|| invalid("清单总字节数溢出"))?;
            if total > limits.max_total_bytes {
                return fail(
                    codes::MANIFEST_LIMIT_EXCEEDED,
                    format!("清单总展开量超过上限 {} 字节", limits.max_total_bytes),
                    "RESTORE_FROM_CLOUD",
                );
            }
            if kind == ManifestRootKind::File {
                *file_root_counts.entry(file.root_id.as_str()).or_insert(0) += 1;
            }
        }
        for root in &self.roots {
            if root.kind == ManifestRootKind::File
                && file_root_counts
                    .get(root.root_id.as_str())
                    .copied()
                    .unwrap_or(0)
                    != 1
            {
                return Err(invalid(format!(
                    "单文件根 {} 必须且只能有 content 一条文件记录",
                    root.root_id
                )));
            }
        }
        Ok(())
    }
}

/// 清单的规范 JSON 字节（紧凑、字段名与顺序由结构体决定）。
pub fn manifest_to_bytes(manifest: &SnapshotManifest) -> AppResult<Vec<u8>> {
    serde_json::to_vec(manifest).map_err(|error| {
        ApiError::new(
            codes::MANIFEST_INVALID,
            format!("无法序列化清单: {error}"),
            "RESTORE_FROM_CLOUD",
        )
    })
}

/// 对清单的规范 JSON 字节计算 64 位小写 SHA-256。
pub fn manifest_sha256(manifest: &SnapshotManifest) -> AppResult<String> {
    Ok(sha256_bytes(&manifest_to_bytes(manifest)?))
}

/// 只核对摘要：调用方持有的期望清单摘要必须等于 `sha256(manifest_bytes)`。
pub fn verify_manifest_digest(manifest_bytes: &[u8], expected_sha256: &str) -> AppResult<()> {
    if !is_sha256_hex(expected_sha256) {
        return fail(
            codes::MANIFEST_DIGEST_MISMATCH,
            "期望的清单摘要不是 64 位小写 SHA-256",
            "RESTORE_FROM_CLOUD",
        );
    }
    let actual = sha256_bytes(manifest_bytes);
    if actual != expected_sha256 {
        return fail(
            codes::MANIFEST_DIGEST_MISMATCH,
            format!("清单摘要不匹配：期望 {expected_sha256}，实际 {actual}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    Ok(())
}

/// 解析并校验清单字节（不含外部摘要核对；生产路径请用 [`parse_manifest_with_digest`]）。
pub fn parse_manifest(manifest_bytes: &[u8], limits: &SaveLimits) -> AppResult<SnapshotManifest> {
    if manifest_bytes.len() as u64 > limits.max_manifest_bytes {
        return fail(
            codes::MANIFEST_TOO_LARGE,
            format!(
                "清单 {} 字节，超过上限 {} 字节",
                manifest_bytes.len(),
                limits.max_manifest_bytes
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    if std::str::from_utf8(manifest_bytes).is_err() {
        return Err(invalid("清单不是合法 UTF-8"));
    }
    let manifest: SnapshotManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|error| invalid(format!("清单 JSON 无法解析或含未知字段: {error}")))?;
    manifest.validate(limits)?;
    Ok(manifest)
}

/// 先核对调用方持有的清单摘要，再解析并校验清单。
pub fn parse_manifest_with_digest(
    manifest_bytes: &[u8],
    expected_manifest_sha256: &str,
    limits: &SaveLimits,
) -> AppResult<SnapshotManifest> {
    if manifest_bytes.len() as u64 > limits.max_manifest_bytes {
        return fail(
            codes::MANIFEST_TOO_LARGE,
            format!(
                "清单 {} 字节，超过上限 {} 字节",
                manifest_bytes.len(),
                limits.max_manifest_bytes
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    verify_manifest_digest(manifest_bytes, expected_manifest_sha256)?;
    parse_manifest(manifest_bytes, limits)
}
