//! 从登记的 `SaveRoot` 扫描普通文件并计算 SHA-256。
//!
//! 不跟随符号链接/重解析点；0 字节普通文件保留；空存档拒绝；根重叠/重复拒绝。

use crate::error::{ApiError, AppResult};
use crate::models::{RootKind, SaveRoot};
use crate::saves::codes;
use crate::saves::util::{
    fail, hash_reader, is_link_like, is_safe_relative_path, is_valid_root_id,
    path_relative_to_slash, walk_regular_files, SaveLimits, WalkCodes,
};
use std::collections::HashSet;
use std::fs::{self, File};
use std::path::PathBuf;

/// 扫描得到的一个普通文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    pub root_id: String,
    /// 相对所属根的路径，只用正斜杠；单文件根固定为 `content`。
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// 本机绝对来源路径；只用于扫描/打包/删除，绝不写入清单。
    pub source: PathBuf,
}

/// 规范化后的根。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedRoot {
    pub root_id: String,
    pub kind: RootKind,
    /// 规范化后的本机绝对路径。
    pub path: PathBuf,
}

/// 一次扫描的完整结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedSave {
    pub roots: Vec<ScannedRoot>,
    pub files: Vec<ScannedFile>,
    pub total_bytes: u64,
}

/// 校验根集合：rootId 唯一且安全；路径必须存在、绝对、不经过链接/重解析点；
/// 类型与 `kind` 一致；任意两个根不得重叠（含重复路径、嵌套目录、文件落在登记的目录根内）。
/// 返回按调用方顺序排列的规范化根路径。
pub fn canonicalize_roots(roots: &[SaveRoot]) -> AppResult<Vec<ScannedRoot>> {
    if roots.is_empty() {
        return fail(codes::SAVE_EMPTY, "没有登记任何存档位置", "CHECK_PATH");
    }
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut resolved: Vec<ScannedRoot> = Vec::with_capacity(roots.len());
    for root in roots {
        if !is_valid_root_id(&root.root_id) {
            return fail(
                codes::SAVE_ROOT_ID_INVALID,
                format!("rootId 不合法: {}", root.root_id),
                "ADJUST_ROOTS",
            );
        }
        if !seen_ids.insert(root.root_id.to_lowercase()) {
            return fail(
                codes::SAVE_ROOT_DUPLICATE_ID,
                format!("rootId 重复: {}", root.root_id),
                "ADJUST_ROOTS",
            );
        }
        let raw = PathBuf::from(&root.path);
        if !raw.is_absolute() || raw.to_str().is_none() {
            return fail(
                codes::SAVE_ROOT_INVALID_PATH,
                format!("存档根 {} 必须是本机绝对路径", root.root_id),
                "CHOOSE_ANOTHER",
            );
        }
        let canonical = crate::path_policy::canonical_existing_no_link(&raw).map_err(|error| {
            if error.code == "PATH_LINK_NOT_ALLOWED" {
                ApiError::new(
                    codes::SAVE_ROOT_LINK_NOT_ALLOWED,
                    format!(
                        "存档根 {} 经过符号链接、目录联接或其他重解析点，已拒绝",
                        root.root_id
                    ),
                    "CHOOSE_ANOTHER",
                )
            } else if error.code == "PATH_NOT_FOUND" {
                ApiError::new(
                    codes::SAVE_ROOT_NOT_FOUND,
                    format!("存档根 {} 不存在或当前无法读取", root.root_id),
                    "CHECK_PATH",
                )
            } else {
                ApiError::new(
                    codes::SAVE_ROOT_INVALID_PATH,
                    format!("存档根 {} 的路径无效", root.root_id),
                    "CHOOSE_ANOTHER",
                )
            }
        })?;
        let metadata = fs::symlink_metadata(&canonical).map_err(|_| {
            ApiError::new(
                codes::SAVE_ROOT_NOT_FOUND,
                format!("存档根 {} 不存在或当前无法读取", root.root_id),
                "CHECK_PATH",
            )
        })?;
        if is_link_like(&metadata) {
            return fail(
                codes::SAVE_ROOT_LINK_NOT_ALLOWED,
                format!("存档根 {} 是符号链接或重解析点，已拒绝", root.root_id),
                "CHOOSE_ANOTHER",
            );
        }
        let kind_matches = match root.kind {
            RootKind::Directory => metadata.is_dir(),
            RootKind::File => metadata.is_file(),
        };
        if !kind_matches {
            return fail(
                codes::SAVE_ROOT_KIND_MISMATCH,
                format!("存档根 {} 的类型与登记方式不一致", root.root_id),
                "CHOOSE_ANOTHER",
            );
        }
        resolved.push(ScannedRoot {
            root_id: root.root_id.clone(),
            kind: root.kind,
            path: canonical,
        });
    }
    for left in 0..resolved.len() {
        for right in (left + 1)..resolved.len() {
            if crate::path_policy::paths_overlap(&resolved[left].path, &resolved[right].path) {
                return fail(
                    codes::SAVE_ROOT_OVERLAP,
                    format!(
                        "存档根 {} 与 {} 重叠（重复、嵌套或文件位于已登记目录内）",
                        resolved[left].root_id, resolved[right].root_id
                    ),
                    "ADJUST_ROOTS",
                );
            }
        }
    }
    Ok(resolved)
}

fn hash_source(path: &std::path::Path, expected_meta_len: u64) -> AppResult<(u64, String)> {
    let mut file = File::open(path).map_err(|error| {
        ApiError::new(
            codes::SAVE_SCAN_FAILED,
            format!("无法打开文件 {}: {}", path.display(), error),
            "CHECK_PATH",
        )
    })?;
    let (size, sha) = hash_reader(&mut file).map_err(|error| {
        ApiError::new(
            codes::SAVE_SCAN_FAILED,
            format!("读取文件 {} 失败: {}", path.display(), error),
            "CHECK_PATH",
        )
    })?;
    if size != expected_meta_len {
        return fail(
            codes::SAVE_SOURCE_CHANGED,
            format!("扫描期间文件大小发生变化: {}", path.display()),
            "RETRY",
        );
    }
    Ok((size, sha))
}

/// 按登记根扫描。返回的 `files` 以 `(rootId, path)` 排序，`total_bytes` 为实际读取字节数之和。
pub fn scan_roots(roots: &[SaveRoot], limits: &SaveLimits) -> AppResult<ScannedSave> {
    let canonical = canonicalize_roots(roots)?;
    let mut files: Vec<ScannedFile> = Vec::new();
    let mut total_bytes: u64 = 0;

    for root in &canonical {
        match root.kind {
            RootKind::File => {
                let metadata = fs::symlink_metadata(&root.path).map_err(|error| {
                    ApiError::new(
                        codes::SAVE_SCAN_FAILED,
                        format!("无法读取文件 {}: {}", root.path.display(), error),
                        "CHECK_PATH",
                    )
                })?;
                if is_link_like(&metadata) || !metadata.is_file() {
                    return fail(
                        codes::SAVE_ROOT_KIND_MISMATCH,
                        format!("单文件根 {} 不是普通文件", root.root_id),
                        "CHOOSE_ANOTHER",
                    );
                }
                if files.len() as u64 >= limits.max_files {
                    return fail(
                        codes::SAVE_LIMIT_EXCEEDED,
                        format!("存档文件数超过上限 {}", limits.max_files),
                        "CHECK_PATH",
                    );
                }
                if metadata.len() > limits.max_total_bytes.saturating_sub(total_bytes) {
                    return fail(
                        codes::SAVE_LIMIT_EXCEEDED,
                        format!("存档总字节数超过上限 {} 字节", limits.max_total_bytes),
                        "CHECK_PATH",
                    );
                }
                let (size, sha) = hash_source(&root.path, metadata.len())?;
                let file = ScannedFile {
                    root_id: root.root_id.clone(),
                    path: "content".to_owned(),
                    size,
                    sha256: sha,
                    source: root.path.clone(),
                };
                total_bytes = total_bytes.saturating_add(size);
                files.push(file);
            }
            RootKind::Directory => {
                let walk_codes = WalkCodes {
                    link: codes::SAVE_LINK_NOT_ALLOWED,
                    io: codes::SAVE_SCAN_FAILED,
                    special: codes::SAVE_UNSUPPORTED_FILE_TYPE,
                    next: "CHECK_PATH",
                };
                walk_regular_files(&root.path, &walk_codes, &mut |path, metadata| {
                    let Some(relative) = path_relative_to_slash(&root.path, path) else {
                        return fail(
                            codes::SAVE_INVALID_PATH,
                            format!("无法表示文件相对路径: {}", path.display()),
                            "CHECK_PATH",
                        );
                    };
                    if !is_safe_relative_path(&relative) {
                        return fail(
                            codes::SAVE_INVALID_PATH,
                            format!("文件名不能安全写入清单: {}", path.display()),
                            "CHECK_PATH",
                        );
                    }
                    if files.len() as u64 >= limits.max_files {
                        return fail(
                            codes::SAVE_LIMIT_EXCEEDED,
                            format!("存档文件数超过上限 {}", limits.max_files),
                            "CHECK_PATH",
                        );
                    }
                    if metadata.len() > limits.max_total_bytes.saturating_sub(total_bytes) {
                        return fail(
                            codes::SAVE_LIMIT_EXCEEDED,
                            format!("存档总字节数超过上限 {} 字节", limits.max_total_bytes),
                            "CHECK_PATH",
                        );
                    }
                    let (size, sha) = hash_source(path, metadata.len())?;
                    total_bytes = total_bytes.saturating_add(size);
                    files.push(ScannedFile {
                        root_id: root.root_id.clone(),
                        path: relative,
                        size,
                        sha256: sha,
                        source: path.to_path_buf(),
                    });
                    Ok(())
                })?;
            }
        }
    }
    if files.is_empty() {
        return fail(
            codes::SAVE_EMPTY,
            "没有任何普通文件可备份（空目录或无文件根不产生快照；0 字节文件会保留）",
            "CHECK_PATH",
        );
    }
    if total_bytes > limits.max_total_bytes {
        return fail(
            codes::SAVE_LIMIT_EXCEEDED,
            format!("存档总字节数超过上限 {} 字节", limits.max_total_bytes),
            "CHECK_PATH",
        );
    }
    files.sort_by(|a, b| {
        (a.root_id.as_str(), a.path.as_str()).cmp(&(b.root_id.as_str(), b.path.as_str()))
    });
    Ok(ScannedSave {
        roots: canonical,
        files,
        total_bytes,
    })
}
