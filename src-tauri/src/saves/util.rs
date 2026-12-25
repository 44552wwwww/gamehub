//! 内部通用工具：上限、SHA-256、路径段校验、不跟随链接的目录遍历。

use crate::error::{ApiError, AppResult};
use crate::saves::codes;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// 默认普通文件数量上限（与规格“参考 5 万文件”一致）。
pub const DEFAULT_MAX_FILES: u64 = 50_000;
/// 默认总字节数 / 总展开量上限（16 GiB）。
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// 默认单清单大小上限（16 MiB）。
pub const DEFAULT_MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// 扫描、打包、校验、解包可注入的上限。测试用小上限，生产用默认值或三者最小值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveLimits {
    pub max_files: u64,
    pub max_total_bytes: u64,
    pub max_manifest_bytes: u64,
}

impl Default for SaveLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_MAX_FILES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_manifest_bytes: DEFAULT_MAX_MANIFEST_BYTES,
        }
    }
}

impl SaveLimits {
    pub fn new(max_files: u64, max_total_bytes: u64) -> Self {
        Self {
            max_files,
            max_total_bytes,
            max_manifest_bytes: DEFAULT_MAX_MANIFEST_BYTES,
        }
    }

    pub fn with_manifest_bytes(mut self, max_manifest_bytes: u64) -> Self {
        self.max_manifest_bytes = max_manifest_bytes;
        self
    }
}

/// 失败快捷构造。
pub(crate) fn fail<T>(code: &str, message: impl Into<String>, next: &str) -> AppResult<T> {
    Err(ApiError::new(code, message, next))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 对内存字节计算 64 位小写 SHA-256。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// 是否为 64 位小写十六进制 SHA-256。
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn hash_reader<R: Read>(reader: &mut R) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        hasher.update(&buf[..read]);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// 流式读取一个普通文件，返回 `(实际字节数, sha256)`。
pub(crate) fn hash_file(path: &Path) -> AppResult<(u64, String)> {
    let mut file = File::open(path).map_err(|error| {
        ApiError::new(
            codes::SAVE_SCAN_FAILED,
            format!("无法读取文件 {}: {}", path.display(), error),
            "CHECK_PATH",
        )
    })?;
    hash_reader(&mut file).map_err(|error| {
        ApiError::new(
            codes::SAVE_SCAN_FAILED,
            format!("读取文件 {} 失败: {}", path.display(), error),
            "CHECK_PATH",
        )
    })
}

/// 计算单个文件的 64 位小写 SHA-256。
pub fn sha256_file(path: &Path) -> AppResult<String> {
    hash_file(path).map(|(_, sha)| sha)
}

#[cfg(windows)]
pub(crate) fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT：符号链接、目录联接、挂载点、云占位等。
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_point(_metadata: &Metadata) -> bool {
    false
}

/// 符号链接或其他重解析点。受管路径遇到即拒绝，绝不跟随。
pub(crate) fn is_link_like(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse_point(metadata)
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = stem.as_bytes();
            bytes.len() == 4
                && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
                && (b'1'..=b'9').contains(&bytes[3])
        }
    }
}

/// 单个路径段（不是 `a/b`）是否可安全用于清单、归档和 Windows 目标。
pub(crate) fn is_safe_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        return false;
    }
    if segment.chars().any(|ch| {
        let code = ch as u32;
        code < 0x20
            || code == 0x7f
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return false;
    }
    !is_windows_reserved_name(segment)
}

/// `rootId` 必须是可单独作为归档顶层目录名的单个安全路径段。
pub fn is_valid_root_id(root_id: &str) -> bool {
    !root_id.is_empty() && root_id.len() <= 128 && is_safe_segment(root_id)
}

/// 清单内相对路径：非空、只用 `/`、每段安全、没有 `..`/绝对路径/盘符/尾随分隔符。
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains('\\')
        && path.split('/').all(is_safe_segment)
}

/// 把绝对路径中相对 `root` 的部分转换成正斜杠字符串（要求是合法 UTF-8）。
pub(crate) fn path_relative_to_slash(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(segment) => parts.push(segment.to_str()?.to_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// 把清单里的相对路径追加到某个根目录下。调用前必须已通过 [`is_safe_relative_path`]。
pub(crate) fn join_relative_path(base: &Path, relative: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for segment in relative.split('/') {
        path.push(segment);
    }
    path
}

/// `normalize_absolute_path` 的错误分类，调用方按模块映射成具体 `code`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathNormError {
    NotAbsolute,
    NotUtf8,
    ParentComponent,
    NotFound,
    Link,
    Io,
}

/// 规范化一个可能尚不存在的绝对路径：
/// * 必须是绝对路径、UTF-8、不含 `..`；
/// * 最长已存在祖先前缀用 `path_policy::canonical_existing_no_link` 规范化并拒绝链接；
/// * 其余不存在的后缀原样追回。
pub(crate) fn normalize_absolute_path(path: &Path) -> Result<PathBuf, PathNormError> {
    if !path.is_absolute() {
        return Err(PathNormError::NotAbsolute);
    }
    if path.to_str().is_none() {
        return Err(PathNormError::NotUtf8);
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(PathNormError::ParentComponent);
        }
    }

    let mut existing = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name() else {
                    return Err(PathNormError::NotFound);
                };
                suffix.push(name.to_os_string());
                let Some(parent) = existing.parent() else {
                    return Err(PathNormError::NotFound);
                };
                existing = parent.to_path_buf();
            }
            Err(_) => return Err(PathNormError::Io),
        }
    }

    let base = crate::path_policy::canonical_existing_no_link(&existing).map_err(|error| {
        if error.code == "PATH_LINK_NOT_ALLOWED" {
            PathNormError::Link
        } else if error.code == "PATH_NOT_FOUND" {
            PathNormError::NotFound
        } else if error.code == "INVALID_PATH" {
            PathNormError::NotAbsolute
        } else {
            PathNormError::Io
        }
    })?;
    let mut result = base;
    for part in suffix.iter().rev() {
        result.push(part);
    }
    Ok(result)
}

/// 目录不存在则创建，存在则要求是非链接的空目录。返回是否由本次调用创建。
pub(crate) fn prepare_empty_dir(dir: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_link_like(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "目录是符号链接或重解析点",
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "不是目录"));
            }
            if fs::read_dir(dir)?.next().is_some() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "目录非空"));
            }
            Ok(false)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// 目录不存在则创建（允许已有内容）；存在则要求是非链接目录。
pub(crate) fn ensure_directory(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_link_like(&meta) || !meta.is_dir() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "不是可用的普通目录",
                ))
            } else {
                Ok(())
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(dir),
        Err(error) => Err(error),
    }
}

/// 目录遍历的错误码集合（不同模块用不同的 code）。
pub(crate) struct WalkCodes<'a> {
    pub link: &'a str,
    pub io: &'a str,
    pub special: &'a str,
    pub next: &'a str,
}

/// 递归遍历 `root` 下全部普通文件。不使用会跟随链接的 API：
/// 每个条目都做 `symlink_metadata`，遇到符号链接/重解析点/特殊文件立刻返回错误，
/// 绝不会进入链接目录。访问顺序按路径排序，保证可复现。
pub(crate) fn walk_regular_files(
    root: &Path,
    walk_codes: &WalkCodes<'_>,
    on_file: &mut dyn FnMut(&Path, &Metadata) -> AppResult<()>,
) -> AppResult<()> {
    let root_meta = fs::symlink_metadata(root).map_err(|error| {
        ApiError::new(
            walk_codes.io,
            format!("无法读取目录 {}: {}", root.display(), error),
            walk_codes.next,
        )
    })?;
    if is_link_like(&root_meta) {
        return Err(ApiError::new(
            walk_codes.link,
            format!("{} 是符号链接或重解析点，已拒绝", root.display()),
            walk_codes.next,
        ));
    }
    if !root_meta.is_dir() {
        return Err(ApiError::new(
            walk_codes.io,
            format!("{} 不是目录", root.display()),
            walk_codes.next,
        ));
    }

    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = Vec::new();
        let iter = fs::read_dir(&dir).map_err(|error| {
            ApiError::new(
                walk_codes.io,
                format!("无法列出目录 {}: {}", dir.display(), error),
                walk_codes.next,
            )
        })?;
        for item in iter {
            let item = item.map_err(|error| {
                ApiError::new(
                    walk_codes.io,
                    format!("无法列出目录 {}: {}", dir.display(), error),
                    walk_codes.next,
                )
            })?;
            entries.push(item.path());
        }
        entries.sort();
        for path in entries.into_iter().rev() {
            let meta = fs::symlink_metadata(&path).map_err(|error| {
                ApiError::new(
                    walk_codes.io,
                    format!("无法读取 {}: {}", path.display(), error),
                    walk_codes.next,
                )
            })?;
            if is_link_like(&meta) {
                return Err(ApiError::new(
                    walk_codes.link,
                    format!("{} 是符号链接或重解析点，已拒绝", path.display()),
                    walk_codes.next,
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                on_file(&path, &meta)?;
            } else {
                return Err(ApiError::new(
                    walk_codes.special,
                    format!("{} 不是普通文件或目录", path.display()),
                    walk_codes.next,
                ));
            }
        }
    }
    Ok(())
}

/// 把一个已核验的普通文件复制到新的目标文件（`create_new`，拒绝覆盖），
/// 同时校验复制内容的大小和 SHA-256。返回错误信息供调用方映射成业务 code。
/// 失败时会尽量删除半成品目标文件，源文件永远只读。
pub(crate) fn copy_regular_file_verified(
    source: &Path,
    destination: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(source)
        .map_err(|error| format!("无法读取源文件 {}: {}", source.display(), error))?;
    if is_link_like(&meta) || !meta.is_file() {
        return Err(format!("源 {} 不是普通文件或经过链接", source.display()));
    }
    let mut reader = File::open(source)
        .map_err(|error| format!("无法打开源文件 {}: {}", source.display(), error))?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| format!("无法创建 {}: {}", destination.display(), error))?;

    let copied = (|| -> io::Result<(u64, String)> {
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let read = reader.read(&mut buf)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hasher.update(&buf[..read]);
            writer.write_all(&buf[..read])?;
        }
        writer.sync_all()?;
        Ok((total, hex::encode(hasher.finalize())))
    })();
    drop(writer);
    match copied {
        Ok((size, sha)) if size == expected_size && sha == expected_sha256 => Ok(()),
        Ok((size, sha)) => {
            let _ = fs::remove_file(destination);
            Err(format!(
                "复制期间内容发生变化：{} 期望 {} 字节/{}，实际 {} 字节/{}",
                source.display(),
                expected_size,
                expected_sha256,
                size,
                sha
            ))
        }
        Err(error) => {
            let _ = fs::remove_file(destination);
            Err(format!("复制 {} 失败: {}", source.display(), error))
        }
    }
}

/// 原子写入一个全新的小文件：写临时文件 → sync → rename。目标不存在时才成功。
pub(crate) fn write_new_file_atomic(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "目标没有父目录"))?;
    let temp = parent.join(format!(".gh-write-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
