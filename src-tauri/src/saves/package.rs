//! 快照打包（ZIP64）、归档校验和在独立 staging 目录中安全解包。

use crate::error::{ApiError, AppResult};
use crate::models::SaveRoot;
use crate::saves::codes;
use crate::saves::manifest::{
    manifest_to_bytes, parse_manifest, verify_manifest_digest, ArchiveRef, ManifestRoot,
    ManifestRootKind, SnapshotFile, SnapshotManifest, ARCHIVE_FILE_NAME, MANIFEST_FILE_NAME,
    SNAPSHOT_SCHEMA_VERSION,
};
use crate::saves::scan::{scan_roots, ScannedSave};
use crate::saves::util::{
    fail, hash_file, is_link_like, is_safe_relative_path, join_relative_path,
    normalize_absolute_path, path_relative_to_slash, prepare_empty_dir, sha256_hex,
    walk_regular_files, SaveLimits, WalkCodes,
};
use chrono::{Local, SecondsFormat};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub use crate::saves::util::sha256_file;

/// 生成快照时调用方提供的元信息。`created_at` 为 `None` 时使用当前带偏移的本地时间。
#[derive(Debug, Clone)]
pub struct SnapshotMeta {
    pub game_id: String,
    pub game_name: String,
    pub snapshot_id: String,
    pub parent_id: Option<String>,
    pub created_at: Option<String>,
}

/// 快照构建成功后的包信息。
#[derive(Debug, Clone)]
pub struct SnapshotPackage {
    pub manifest: SnapshotManifest,
    /// 写盘的 `manifest.json` 的精确字节；其 SHA-256 即 `manifest_sha256`。
    pub manifest_bytes: Vec<u8>,
    pub manifest_sha256: String,
    pub manifest_path: PathBuf,
    pub archive_path: PathBuf,
    pub archive_sha256: String,
    pub archive_size: u64,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// 测试用钩子：在扫描完成（打包前）和归档写完（复核前）插入动作。
pub trait SnapshotObserver {
    fn after_scan(&mut self) {}
    fn after_archive_written(&mut self) {}
}

pub struct NoopSnapshotObserver;
impl SnapshotObserver for NoopSnapshotObserver {}

fn snapshot_meta_error(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::SNAPSHOT_META_INVALID, message, "CHECK_PATH")
}

fn validate_meta(meta: &SnapshotMeta) -> AppResult<()> {
    if meta.game_id.trim().is_empty() || meta.game_id.chars().count() > 256 {
        return Err(snapshot_meta_error("gameId 为空或过长"));
    }
    if meta.game_name.trim().is_empty() || meta.game_name.chars().count() > 512 {
        return Err(snapshot_meta_error("gameName 为空或过长"));
    }
    if meta.snapshot_id.trim().is_empty() || meta.snapshot_id.chars().count() > 256 {
        return Err(snapshot_meta_error("snapshotId 为空或过长"));
    }
    if let Some(parent_id) = meta.parent_id.as_deref().map(str::trim) {
        if !parent_id.is_empty() && parent_id.chars().count() > 256 {
            return Err(snapshot_meta_error("parentId 过长"));
        }
    }
    if let Some(created_at) = meta.created_at.as_deref().map(str::trim) {
        if !created_at.is_empty() && chrono::DateTime::parse_from_rfc3339(created_at).is_err() {
            return Err(snapshot_meta_error(
                "createdAt 必须是带时区偏移的 ISO 8601 时间",
            ));
        }
    }
    Ok(())
}

fn now_rfc3339() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Millis, false)
}

fn snapshot_path_error(message: String) -> ApiError {
    ApiError::new(codes::SNAPSHOT_WRITE_FAILED, message, "CHECK_PATH")
}

fn io_snapshot_error(context: &str, error: io::Error) -> ApiError {
    ApiError::new(
        codes::SNAPSHOT_WRITE_FAILED,
        format!("{context}: {error}"),
        "CHECK_PATH",
    )
}

/// 生成快照：扫描 → 扫描后钩子 → 写 `save.zip.partial`（ZIP64，逐条目 Deflate）→
/// 归档写完钩子 → 再次扫描源并核对指纹 → 写 `manifest.json`。
///
/// 只要打包前/后源文件指纹不一致（或源已不可读），就不会留下 `save.zip`/`manifest.json`，
/// 并返回 `SNAPSHOT_SOURCE_CHANGED`。输出目录必须不存在或为空，且不能与任何源根重叠。
pub fn create_snapshot(
    roots: &[SaveRoot],
    meta: &SnapshotMeta,
    output_dir: &Path,
    limits: &SaveLimits,
) -> AppResult<SnapshotPackage> {
    let mut observer = NoopSnapshotObserver;
    create_snapshot_with_observer(roots, meta, output_dir, limits, &mut observer)
}

pub fn create_snapshot_with_observer(
    roots: &[SaveRoot],
    meta: &SnapshotMeta,
    output_dir: &Path,
    limits: &SaveLimits,
    observer: &mut dyn SnapshotObserver,
) -> AppResult<SnapshotPackage> {
    validate_meta(meta)?;
    let scanned = scan_roots(roots, limits)?;
    let out = normalize_absolute_path(output_dir).map_err(|_| {
        snapshot_path_error(format!(
            "快照输出目录必须是本机绝对路径且不经过链接: {}",
            output_dir.display()
        ))
    })?;
    for root in &scanned.roots {
        if crate::path_policy::paths_overlap(&out, &root.path) {
            return fail(
                codes::SNAPSHOT_OUTPUT_OVERLAP,
                "快照输出目录不能位于存档根内，也不能包含存档根",
                "CHECK_PATH",
            );
        }
    }
    match prepare_empty_dir(&out) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return fail(
                codes::SNAPSHOT_OUTPUT_NOT_EMPTY,
                "快照输出目录必须是空目录（或尚不存在）",
                "CHECK_PATH",
            )
        }
        Err(error) => {
            return Err(snapshot_path_error(format!(
                "无法准备快照输出目录 {}: {error}",
                out.display()
            )))
        }
    }

    observer.after_scan();

    let archive_partial = out.join("save.zip.partial");
    let manifest_partial = out.join("manifest.json.partial");
    let archive_final = out.join(ARCHIVE_FILE_NAME);
    let manifest_final = out.join(MANIFEST_FILE_NAME);

    let result = (|| -> AppResult<SnapshotPackage> {
        // 1. 写归档临时文件。每个源文件边读边算摘要，和扫描时指纹不一致立刻失败。
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive_partial)
            .map_err(|error| io_snapshot_error("无法创建归档临时文件", error))?;
        let mut writer = ZipWriter::new(file);
        for scanned_file in &scanned.files {
            let archive_name = format!("{}/{}", scanned_file.root_id, scanned_file.path);
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                // 每个条目都带 ZIP64 扩展字段；超过 4 GiB 的条目/总大小也能写入。
                .large_file(true)
                .unix_permissions(0o644);
            writer
                .start_file(archive_name, options)
                .map_err(|error| {
                    ApiError::new(
                        codes::SNAPSHOT_ARCHIVE_FAILED,
                        format!("无法写入归档: {error}"),
                        "RETRY",
                    )
                })?;
            let mut source = File::open(&scanned_file.source).map_err(|error| {
                ApiError::new(
                    codes::SNAPSHOT_SOURCE_CHANGED,
                    format!(
                        "打包期间无法读取源文件 {}: {error}",
                        scanned_file.source.display()
                    ),
                    "RETRY",
                )
            })?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let read = source.read(&mut buf).map_err(|error| {
                    ApiError::new(
                        codes::SNAPSHOT_SOURCE_CHANGED,
                        format!(
                            "读取源文件 {} 失败: {error}",
                            scanned_file.source.display()
                        ),
                        "RETRY",
                    )
                })?;
                if read == 0 {
                    break;
                }
                total += read as u64;
                if total > scanned_file.size {
                    return fail(
                        codes::SNAPSHOT_SOURCE_CHANGED,
                        format!(
                            "打包期间源文件增大: {}",
                            scanned_file.source.display()
                        ),
                        "RETRY",
                    );
                }
                hasher.update(&buf[..read]);
                writer.write_all(&buf[..read]).map_err(|error| {
                    ApiError::new(
                        codes::SNAPSHOT_ARCHIVE_FAILED,
                        format!("写入归档失败: {error}"),
                        "RETRY_OR_CHECK_DISK",
                    )
                })?;
                let _ = &mut hasher;
            }
            let actual_sha = hex::encode(hasher.finalize());
            if total != scanned_file.size || actual_sha != scanned_file.sha256 {
                return fail(
                    codes::SNAPSHOT_SOURCE_CHANGED,
                    format!(
                        "打包期间源文件内容发生变化: {}",
                        scanned_file.source.display()
                    ),
                    "RETRY",
                );
            }
        }
        let file = writer.finish().map_err(|error| {
            ApiError::new(
                codes::SNAPSHOT_ARCHIVE_FAILED,
                format!("无法完成归档: {error}"),
                "RETRY_OR_CHECK_DISK",
            )
        })?;
        file.sync_all()
            .map_err(|error| io_snapshot_error("同步归档失败", error))?;
        drop(file);

        observer.after_archive_written();

        // 2. 打包后复核：再次完整扫描并比较指纹。任何差异都丢弃输出。
        let matches = match scan_roots(roots, limits) {
            Ok(after) => same_scan(&scanned, &after),
            Err(_) => false,
        };
        if !matches {
            return fail(
                codes::SNAPSHOT_SOURCE_CHANGED,
                "打包前后源文件指纹不一致，已丢弃快照输出（save.zip / manifest.json 均未保留）",
                "RETRY",
            );
        }

        // 3. 归档摘要与大小（真实文件）。
        let (archive_size, archive_sha256) = hash_file(&archive_partial).map_err(|error| {
            ApiError::new(
                codes::SNAPSHOT_WRITE_FAILED,
                format!("无法计算归档摘要: {}", error.message),
                "RETRY",
            )
        })?;

        // 4. 生成清单（不含任何原设备绝对路径）。
        let parent_id = meta
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let created_at = meta
            .created_at
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(now_rfc3339);
        let manifest = SnapshotManifest {
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_owned(),
            game_id: meta.game_id.clone(),
            game_name: meta.game_name.clone(),
            snapshot_id: meta.snapshot_id.clone(),
            parent_id,
            created_at,
            roots: scanned
                .roots
                .iter()
                .map(|root| ManifestRoot {
                    root_id: root.root_id.clone(),
                    path: root.root_id.clone(),
                    kind: ManifestRootKind::from(root.kind),
                })
                .collect(),
            archive: ArchiveRef {
                path: ARCHIVE_FILE_NAME.to_owned(),
                size: archive_size,
                sha256: archive_sha256.clone(),
            },
            files: scanned
                .files
                .iter()
                .map(|file| SnapshotFile {
                    root_id: file.root_id.clone(),
                    path: file.path.clone(),
                    size: file.size,
                    sha256: file.sha256.clone(),
                })
                .collect(),
        };
        manifest.validate(limits)?;
        let manifest_bytes = manifest_to_bytes(&manifest)?;
        let manifest_sha256 = sha256_hex(&manifest_bytes);

        // 5. 写清单临时文件，再按“归档 → 清单”的顺序发布，避免出现只有清单没有归档。
        {
            let mut manifest_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&manifest_partial)
                .map_err(|error| io_snapshot_error("无法创建清单临时文件", error))?;
            manifest_file
                .write_all(&manifest_bytes)
                .and_then(|_| manifest_file.sync_all())
                .map_err(|error| io_snapshot_error("写入清单失败", error))?;
        }
        fs::rename(&archive_partial, &archive_final)
            .map_err(|error| io_snapshot_error("发布归档失败", error))?;
        if let Err(error) = fs::rename(&manifest_partial, &manifest_final) {
            let _ = fs::remove_file(&archive_final);
            return Err(io_snapshot_error("发布清单失败", error));
        }

        Ok(SnapshotPackage {
            manifest,
            manifest_bytes,
            manifest_sha256,
            manifest_path: manifest_final,
            archive_path: archive_final,
            archive_sha256,
            archive_size,
            file_count: scanned.files.len(),
            total_bytes: scanned.total_bytes,
        })
    })();

    if result.is_err() {
        let _ = fs::remove_file(&archive_partial);
        let _ = fs::remove_file(&manifest_partial);
    }
    result
}

fn same_scan(before: &ScannedSave, after: &ScannedSave) -> bool {
    before.roots == after.roots && before.files == after.files && before.total_bytes == after.total_bytes
}

/// 只核对清单摘要 + 清单结构/上限，返回解析后的清单。
pub fn verify_manifest_only(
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

/// 完整校验通过后的归档信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArchive {
    pub archive_sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// 完整校验通过后的包信息（未解包）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPackage {
    pub manifest: SnapshotManifest,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// 已安全解包到独立 staging 目录的快照。字段公开便于服务层传递，但执行恢复前
/// `execute_restore` 会再次用 [`verify_staged`] 校验清单摘要与全部文件指纹。
#[derive(Debug, Clone)]
pub struct StagedSnapshot {
    pub manifest: SnapshotManifest,
    /// 调用方持有的原始清单字节；清单摘要按它核对（不重新序列化）。
    pub manifest_json: Vec<u8>,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    pub staging_dir: PathBuf,
    pub limits: SaveLimits,
}

fn zip_error(context: &str, error: zip::result::ZipError) -> ApiError {
    match &error {
        zip::result::ZipError::UnsupportedArchive(_) => ApiError::new(
            codes::ARCHIVE_UNSUPPORTED,
            format!("{context}: {error}"),
            "RESTORE_FROM_CLOUD",
        ),
        zip::result::ZipError::InvalidPassword => ApiError::new(
            codes::ARCHIVE_ENCRYPTED,
            format!("{context}: 加密归档不受支持"),
            "RESTORE_FROM_CLOUD",
        ),
        _ => ApiError::new(
            codes::ARCHIVE_INVALID,
            format!("{context}: {error}"),
            "RESTORE_FROM_CLOUD",
        ),
    }
}

/// 打开归档前核对：文件存在、普通文件、非链接、大小等于清单声明、摘要等于清单声明。
fn open_verified_archive(
    manifest: &SnapshotManifest,
    archive_path: &Path,
    limits: &SaveLimits,
) -> AppResult<(ZipArchive<File>, String)> {
    manifest.validate(limits)?;
    let metadata = fs::symlink_metadata(archive_path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ApiError::new(
                codes::ARCHIVE_NOT_FOUND,
                format!("找不到归档 {}", archive_path.display()),
                "RESTORE_FROM_CLOUD",
            )
        } else {
            ApiError::new(
                codes::ARCHIVE_INVALID,
                format!("无法读取归档 {}: {error}", archive_path.display()),
                "RESTORE_FROM_CLOUD",
            )
        }
    })?;
    if is_link_like(&metadata) || !metadata.is_file() {
        return fail(
            codes::ARCHIVE_NOT_REGULAR,
            "归档必须是普通文件，不能是目录、符号链接或重解析点",
            "RESTORE_FROM_CLOUD",
        );
    }
    if metadata.len() != manifest.archive.size {
        return fail(
            codes::ARCHIVE_SIZE_MISMATCH,
            format!(
                "归档大小 {} 与清单声明 {} 不一致",
                metadata.len(),
                manifest.archive.size
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    let (actual_size, actual_sha) = hash_file(archive_path).map_err(|error| {
        ApiError::new(
            codes::ARCHIVE_INVALID,
            format!("读取归档 {} 失败: {}", archive_path.display(), error.message),
            "RESTORE_FROM_CLOUD",
        )
    })?;
    if actual_size != manifest.archive.size {
        return fail(
            codes::ARCHIVE_SIZE_MISMATCH,
            "校验期间归档大小发生变化",
            "RESTORE_FROM_CLOUD",
        );
    }
    if actual_sha != manifest.archive.sha256 {
        return fail(
            codes::ARCHIVE_DIGEST_MISMATCH,
            format!(
                "归档 SHA-256 不匹配：清单 {}，实际 {}",
                manifest.archive.sha256, actual_sha
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    let file = File::open(archive_path).map_err(|error| {
        ApiError::new(
            codes::ARCHIVE_INVALID,
            format!("无法打开归档 {}: {error}", archive_path.display()),
            "RESTORE_FROM_CLOUD",
        )
    })?;
    let archive = ZipArchive::new(file).map_err(|error| zip_error("无法解析归档", error))?;
    Ok((archive, actual_sha))
}

fn read_stream_hashed<R: Read, W: Write>(
    reader: &mut R,
    mut writer: Option<&mut W>,
    expected_size: u64,
) -> io::Result<(u64, String)> {
    let mut limited = reader.take(expected_size.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = limited.read(&mut buf)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        hasher.update(&buf[..read]);
        if let Some(writer) = writer.as_mut() {
            writer.write_all(&buf[..read])?;
        }
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// 读取 ZIP 中央目录里的原始条目名（含重复名）。zip crate 用 IndexMap 按名字去重，
/// 直接调用 `ZipArchive::len()` 会看不到同名重复条目；因此必须自己扫一遍中央目录。
/// 支持 ZIP64 EOCD。只在已经核对过归档摘要之后调用，任何越界都按损坏归档拒绝。
fn raw_central_directory_names(archive_path: &Path) -> AppResult<Vec<Vec<u8>>> {
    use std::io::{Read, Seek, SeekFrom};

    let invalid = |message: &str| {
        ApiError::new(codes::ARCHIVE_INVALID, message, "RESTORE_FROM_CLOUD")
    };
    let mut file = File::open(archive_path).map_err(|error| {
        ApiError::new(
            codes::ARCHIVE_INVALID,
            format!("无法打开归档 {}: {error}", archive_path.display()),
            "RESTORE_FROM_CLOUD",
        )
    })?;
    let file_len = file
        .metadata()
        .map_err(|_| invalid("无法读取归档大小"))?
        .len();
    let tail_len = file_len.min(22 + 65_535 + 20 + 56) as usize;
    if tail_len < 22 {
        return Err(invalid("归档过小，没有 EOCD"));
    }
    let tail_start = file_len - tail_len as u64;
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::Start(tail_start))
        .and_then(|_| file.read_exact(&mut tail))
        .map_err(|_| invalid("无法读取归档尾部"))?;
    let eocd_pos = tail
        .windows(4)
        .rposition(|window| window == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| invalid("找不到 EOCD"))?;
    if eocd_pos + 22 > tail.len() {
        return Err(invalid("EOCD 截断"));
    }
    let eocd = &tail[eocd_pos..];
    let mut total_entries = u16::from_le_bytes([eocd[10], eocd[11]]) as u64;
    let mut cd_size = u32::from_le_bytes([eocd[12], eocd[13], eocd[14], eocd[15]]) as u64;
    let mut cd_offset = u32::from_le_bytes([eocd[16], eocd[17], eocd[18], eocd[19]]) as u64;
    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        if eocd_pos < 20 {
            return Err(invalid("缺少 ZIP64 EOCD locator"));
        }
        let locator = &tail[eocd_pos - 20..eocd_pos];
        if locator[0..4] != [0x50, 0x4b, 0x06, 0x07] {
            return Err(invalid("ZIP64 EOCD locator 签名错误"));
        }
        let mut record_offset_bytes = [0u8; 8];
        record_offset_bytes.copy_from_slice(&locator[8..16]);
        let record_offset = u64::from_le_bytes(record_offset_bytes);
        let mut record = [0u8; 56];
        file.seek(SeekFrom::Start(record_offset))
            .and_then(|_| file.read_exact(&mut record))
            .map_err(|_| invalid("无法读取 ZIP64 EOCD"))?;
        if record[0..4] != [0x50, 0x4b, 0x06, 0x06] {
            return Err(invalid("ZIP64 EOCD 签名错误"));
        }
        total_entries = u64::from_le_bytes(record[32..40].try_into().unwrap());
        cd_size = u64::from_le_bytes(record[40..48].try_into().unwrap());
        cd_offset = u64::from_le_bytes(record[48..56].try_into().unwrap());
    }
    if total_entries > 5_000_000 || cd_size > 256 * 1024 * 1024 || cd_offset > file_len {
        return Err(invalid("中央目录声明的大小或条目数超出合理上限"));
    }
    let mut central = vec![0u8; cd_size as usize];
    file.seek(SeekFrom::Start(cd_offset))
        .and_then(|_| file.read_exact(&mut central))
        .map_err(|_| invalid("无法读取 ZIP 中央目录"))?;
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(total_entries as usize);
    let mut position = 0usize;
    for _ in 0..total_entries {
        if position + 46 > central.len() || central[position..position + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(invalid("中央目录条目头损坏"));
        }
        let name_len = u16::from_le_bytes([central[position + 28], central[position + 29]]) as usize;
        let extra_len = u16::from_le_bytes([central[position + 30], central[position + 31]]) as usize;
        let comment_len = u16::from_le_bytes([central[position + 32], central[position + 33]]) as usize;
        let name_start = position + 46;
        let name_end = name_start + name_len;
        let entry_end = name_end + extra_len + comment_len;
        if entry_end > central.len() {
            return Err(invalid("中央目录条目越界"));
        }
        names.push(central[name_start..name_end].to_vec());
        position = entry_end;
    }
    Ok(names)
}

fn check_entry<'a>(
    entry: &zip::read::ZipFile<'_, File>,
    name: &str,
    by_name: &HashMap<String, &'a SnapshotFile>,
    seen: &mut HashSet<String>,
) -> AppResult<&'a SnapshotFile> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains('\0')
    {
        return fail(
            codes::ARCHIVE_UNSAFE_PATH,
            format!("归档条目路径不安全（绝对路径/反斜杠/盘符）: {name:?}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    if !is_safe_relative_path(name) {
        return fail(
            codes::ARCHIVE_UNSAFE_PATH,
            format!("归档条目包含不安全路径段（..、空段、保留名等）: {name:?}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    if entry.is_dir() || name.ends_with('/') {
        return fail(
            codes::ARCHIVE_ENTRY_TYPE_NOT_ALLOWED,
            format!("归档不应包含目录条目: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    if entry.is_symlink() {
        return fail(
            codes::ARCHIVE_LINK_NOT_ALLOWED,
            format!("归档条目声明为符号链接，已拒绝: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    if !entry.is_file() {
        return fail(
            codes::ARCHIVE_ENTRY_TYPE_NOT_ALLOWED,
            format!("归档条目不是普通文件: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    if let Some(mode) = entry.unix_mode() {
        let file_type = mode & 0o170000;
        if file_type != 0 && file_type != 0o100000 {
            return fail(
                codes::ARCHIVE_LINK_NOT_ALLOWED,
                format!("归档条目带非普通文件 Unix 模式 {mode:o}: {name}"),
                "RESTORE_FROM_CLOUD",
            );
        }
    }
    if entry.encrypted() {
        return fail(
            codes::ARCHIVE_ENCRYPTED,
            format!("归档条目被加密，首版不支持: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    match entry.compression() {
        CompressionMethod::Stored | CompressionMethod::Deflated => {}
        other => {
            return fail(
                codes::ARCHIVE_UNSUPPORTED,
                format!("不支持的压缩方法 {other:?}: {name}"),
                "RESTORE_FROM_CLOUD",
            )
        }
    }
    if !seen.insert(name.to_owned()) {
        return fail(
            codes::ARCHIVE_DUPLICATE_ENTRY,
            format!("归档条目重复: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    let Some(expected) = by_name.get(name) else {
        return fail(
            codes::ARCHIVE_EXTRA_ENTRY,
            format!("归档包含清单之外的多余条目: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    };
    if expected.archive_path() != name {
        return fail(
            codes::ARCHIVE_UNSAFE_PATH,
            format!("归档条目名与清单不一致: {name}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    Ok(expected)
}

/// 核心归档读取循环：校验清单/归档摘要、条目数量、每条条目名/类型/大小/压缩方法，
/// 并在流式读取时计算每条 SHA-256、核对总展开量上限。
/// `extract_to = Some(dir)` 时把解压内容写入该独立目录（先 create_new 临时文件），
/// 否则只读不写。调用方必须是本模块内部；`extract_to` 绝不传入恢复目标目录。
fn process_archive(
    manifest: &SnapshotManifest,
    archive_path: &Path,
    limits: &SaveLimits,
    extract_to: Option<&Path>,
) -> AppResult<VerifiedArchive> {
    let (mut archive, archive_sha256) = open_verified_archive(manifest, archive_path, limits)?;
    // 先检查原始中央目录：重复条目名会被 zip crate 的索引表吞掉，必须自己拒绝。
    let raw_names = raw_central_directory_names(archive_path)?;
    let mut raw_seen: HashSet<Vec<u8>> = HashSet::with_capacity(raw_names.len());
    for name in &raw_names {
        if !raw_seen.insert(name.clone()) {
            return fail(
                codes::ARCHIVE_DUPLICATE_ENTRY,
                format!(
                    "归档中央目录存在重复条目名: {}",
                    String::from_utf8_lossy(name)
                ),
                "RESTORE_FROM_CLOUD",
            );
        }
    }
    if raw_names.len() != manifest.files.len() {
        return fail(
            codes::ARCHIVE_ENTRY_MISMATCH,
            format!(
                "归档原始条目数 {} 与清单文件数 {} 不一致",
                raw_names.len(),
                manifest.files.len()
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    let count = archive.len();
    if count != manifest.files.len() {
        return fail(
            codes::ARCHIVE_ENTRY_MISMATCH,
            format!(
                "归档条目数 {} 与清单文件数 {} 不一致",
                count,
                manifest.files.len()
            ),
            "RESTORE_FROM_CLOUD",
        );
    }
    let by_name: HashMap<String, &SnapshotFile> = manifest
        .files
        .iter()
        .map(|file| (file.archive_path(), file))
        .collect();
    let mut seen: HashSet<String> = HashSet::with_capacity(count);
    let mut total: u64 = 0;
    for index in 0..count {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| zip_error("无法读取归档条目", error))?;
        let name = {
            let raw = entry.name_raw();
            let Ok(raw_name) = std::str::from_utf8(raw) else {
                return fail(
                    codes::ARCHIVE_UNSAFE_PATH,
                    "归档条目名不是合法 UTF-8，已拒绝",
                    "RESTORE_FROM_CLOUD",
                );
            };
            if raw_name != entry.name() {
                return fail(
                    codes::ARCHIVE_UNSAFE_PATH,
                    "归档条目名编码不一致，已拒绝",
                    "RESTORE_FROM_CLOUD",
                );
            }
            raw_name.to_owned()
        };
        let expected = check_entry(&entry, &name, &by_name, &mut seen)?;
        if entry.size() != expected.size {
            return fail(
                codes::ARCHIVE_FILE_SIZE_MISMATCH,
                format!(
                    "归档条目 {} 声明大小 {} 与清单 {} 不一致",
                    name,
                    entry.size(),
                    expected.size
                ),
                "RESTORE_FROM_CLOUD",
            );
        }
        if expected.size > limits.max_total_bytes.saturating_sub(total) {
            return fail(
                codes::ARCHIVE_EXPANSION_LIMIT,
                format!(
                    "归档总展开量超过上限 {} 字节（在条目 {} 处）",
                    limits.max_total_bytes, name
                ),
                "RESTORE_FROM_CLOUD",
            );
        }

        let mut output = match extract_to {
            Some(base) => {
                let path = join_relative_path(base, &name);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(|error| {
                        ApiError::new(
                            codes::STAGING_FAILED,
                            format!("无法创建 staging 目录 {}: {error}", parent.display()),
                            "RETRY_OR_CHECK_DISK",
                        )
                    })?;
                }
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|error| {
                        ApiError::new(
                            codes::STAGING_FAILED,
                            format!("无法创建 staging 文件 {}: {error}", path.display()),
                            "RETRY_OR_CHECK_DISK",
                        )
                    })?;
                Some(file)
            }
            None => None,
        };

        let read = if let Some(file) = output.as_mut() {
            read_stream_hashed(&mut entry, Some(file), expected.size)
        } else {
            read_stream_hashed::<_, io::Sink>(&mut entry, None, expected.size)
        };
        let (read_bytes, read_sha) = match read {
            Ok(value) => value,
            Err(error) => {
                return fail(
                    codes::ARCHIVE_INVALID,
                    format!("读取归档条目 {name} 失败（归档损坏）: {error}"),
                    "RESTORE_FROM_CLOUD",
                );
            }
        };
        if let Some(file) = output.as_mut() {
            file.sync_all().map_err(|error| {
                ApiError::new(
                    codes::STAGING_FAILED,
                    format!("同步 staging 文件失败: {error}"),
                    "RETRY_OR_CHECK_DISK",
                )
            })?;
        }
        drop(output);
        if read_bytes != expected.size {
            return fail(
                codes::ARCHIVE_FILE_SIZE_MISMATCH,
                format!(
                    "归档条目 {} 实际解压 {} 字节，与清单 {} 不一致",
                    name, read_bytes, expected.size
                ),
                "RESTORE_FROM_CLOUD",
            );
        }
        if read_sha != expected.sha256 {
            return fail(
                codes::ARCHIVE_FILE_DIGEST_MISMATCH,
                format!(
                    "归档条目 {} 的 SHA-256 不匹配：清单 {}，实际 {}",
                    name, expected.sha256, read_sha
                ),
                "RESTORE_FROM_CLOUD",
            );
        }
        total = total.saturating_add(read_bytes);
        if total > limits.max_total_bytes {
            return fail(
                codes::ARCHIVE_EXPANSION_LIMIT,
                format!(
                    "归档实际展开量超过上限 {} 字节",
                    limits.max_total_bytes
                ),
                "RESTORE_FROM_CLOUD",
            );
        }
    }
    if seen.len() != by_name.len() {
        let missing = manifest
            .files
            .iter()
            .map(SnapshotFile::archive_path)
            .find(|name| !seen.contains(name))
            .unwrap_or_else(|| "<unknown>".to_owned());
        return fail(
            codes::ARCHIVE_MISSING_ENTRY,
            format!("归档缺少清单条目: {missing}"),
            "RESTORE_FROM_CLOUD",
        );
    }
    Ok(VerifiedArchive {
        archive_sha256,
        file_count: count,
        total_bytes: total,
    })
}

/// 只读完整校验一个快照包（不解包、不写任何目标目录）。
/// 返回的 `manifest_sha256` 是对实际传入的 `manifest_bytes` 重新计算的摘要。
pub fn verify_package(
    manifest_bytes: &[u8],
    archive_path: &Path,
    expected_manifest_sha256: &str,
    limits: &SaveLimits,
) -> AppResult<VerifiedPackage> {
    let manifest = verify_manifest_only(manifest_bytes, expected_manifest_sha256, limits)?;
    let verified = verify_archive(&manifest, archive_path, limits)?;
    Ok(VerifiedPackage {
        manifest,
        manifest_sha256: expected_manifest_sha256.to_owned(),
        archive_sha256: verified.archive_sha256,
        file_count: verified.file_count,
        total_bytes: verified.total_bytes,
    })
}

/// 对一个已解析的清单 + 归档做完整只读校验。
pub fn verify_archive(
    manifest: &SnapshotManifest,
    archive_path: &Path,
    limits: &SaveLimits,
) -> AppResult<VerifiedArchive> {
    process_archive(manifest, archive_path, limits, None)
}

fn cleanup_staging(staging: &Path) {
    let _ = fs::remove_dir_all(staging);
    let _ = fs::create_dir_all(staging);
}

/// 在独立 staging 目录中验证并解包：先完成清单/归档摘要校验，再逐条目验证并写入
/// `staging_dir/<rootId>/<path>`，最后重扫 staging 核对文件集合、数量、大小和 SHA-256。
///
/// `staging_dir` 必须不存在或为空目录、不经过链接；失败时清空它，绝不触碰恢复目标。
pub fn stage_package(
    manifest_bytes: &[u8],
    archive_path: &Path,
    expected_manifest_sha256: &str,
    staging_dir: &Path,
    limits: &SaveLimits,
) -> AppResult<StagedSnapshot> {
    let manifest = verify_manifest_only(manifest_bytes, expected_manifest_sha256, limits)?;
    let staging = normalize_absolute_path(staging_dir).map_err(|_| {
        ApiError::new(
            codes::STAGING_FAILED,
            format!(
                "staging 目录必须是本机绝对路径、UTF-8 且不经过链接: {}",
                staging_dir.display()
            ),
            "CHECK_PATH",
        )
    })?;
    match prepare_empty_dir(&staging) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return fail(
                codes::STAGING_NOT_EMPTY,
                "staging 目录必须为空目录（或尚不存在）",
                "CHECK_PATH",
            )
        }
        Err(error) => {
            return fail(
                codes::STAGING_FAILED,
                format!("无法准备 staging 目录 {}: {error}", staging.display()),
                "CHECK_PATH",
            )
        }
    }

    let result = (|| -> AppResult<StagedSnapshot> {
        let verified = process_archive(&manifest, archive_path, limits, Some(&staging))?;
        // 解包后重扫 staging：必须恰好是清单文件集且大小/摘要一致，没有多余/缺失/链接。
        verify_staged_files(&staging, &manifest, limits)?;
        Ok(StagedSnapshot {
            manifest,
            manifest_json: manifest_bytes.to_vec(),
            manifest_sha256: expected_manifest_sha256.to_owned(),
            archive_sha256: verified.archive_sha256,
            staging_dir: staging.clone(),
            limits: *limits,
        })
    })();

    if result.is_err() {
        cleanup_staging(&staging);
    }
    result
}

/// 重新扫描 staging 目录：拒绝链接/多余文件/缺失文件，并重算每个文件大小与 SHA-256。
fn verify_staged_files(
    staging: &Path,
    manifest: &SnapshotManifest,
    limits: &SaveLimits,
) -> AppResult<()> {
    let metadata = fs::symlink_metadata(staging).map_err(|error| {
        ApiError::new(
            codes::STAGING_FAILED,
            format!("无法读取 staging 目录 {}: {error}", staging.display()),
            "CHECK_PATH",
        )
    })?;
    if is_link_like(&metadata) || !metadata.is_dir() {
        return fail(
            codes::STAGING_LINK_NOT_ALLOWED,
            "staging 目录必须是普通目录，不能是链接或重解析点",
            "CHECK_PATH",
        );
    }
    let expected: HashMap<String, &SnapshotFile> = manifest
        .files
        .iter()
        .map(|file| (file.archive_path(), file))
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    let walk_codes = WalkCodes {
        link: codes::STAGING_LINK_NOT_ALLOWED,
        io: codes::STAGING_FAILED,
        special: codes::STAGING_CHANGED,
        next: "CHECK_PATH",
    };
    walk_regular_files(staging, &walk_codes, &mut |path, meta| {
        let Some(relative) = path_relative_to_slash(staging, path) else {
            return fail(
                codes::STAGING_CHANGED,
                format!("staging 中存在无法表示的文件: {}", path.display()),
                "CHOOSE_ANOTHER",
            );
        };
        let Some(expected_file) = expected.get(&relative) else {
            return fail(
                codes::STAGING_CHANGED,
                format!("staging 出现清单之外的文件: {relative}"),
                "CHOOSE_ANOTHER",
            );
        };
        if !seen.insert(relative.clone()) {
            return fail(
                codes::STAGING_CHANGED,
                format!("staging 文件重复: {relative}"),
                "CHOOSE_ANOTHER",
            );
        }
        if meta.len() != expected_file.size {
            return fail(
                codes::STAGING_CHANGED,
                format!(
                    "staging 文件 {} 大小 {} 与清单 {} 不一致",
                    relative,
                    meta.len(),
                    expected_file.size
                ),
                "CHOOSE_ANOTHER",
            );
        }
        let (size, sha) = hash_file(path).map_err(|error| {
            ApiError::new(
                codes::STAGING_FAILED,
                format!("校验 staging 文件 {} 失败: {}", relative, error.message),
                "CHOOSE_ANOTHER",
            )
        })?;
        if size != expected_file.size || sha != expected_file.sha256 {
            return fail(
                codes::STAGING_CHANGED,
                format!("staging 文件 {} 的指纹与清单不一致", relative),
                "CHOOSE_ANOTHER",
            );
        }
        total = total.saturating_add(size);
        if total > limits.max_total_bytes {
            return fail(
                codes::STAGING_CHANGED,
                format!("staging 总字节数超过上限 {} 字节", limits.max_total_bytes),
                "CHOOSE_ANOTHER",
            );
        }
        Ok(())
    })?;
    if seen.len() != expected.len() {
        return fail(
            codes::STAGING_CHANGED,
            format!(
                "staging 文件数 {} 与清单 {} 不一致（缺失文件）",
                seen.len(),
                expected.len()
            ),
            "CHOOSE_ANOTHER",
        );
    }
    Ok(())
}

/// 执行恢复前再次校验 `StagedSnapshot`：清单摘要、清单结构（含上限）、
/// 归档摘要与 staging 中全部文件的大小/SHA-256/集合。
pub fn verify_staged(staged: &StagedSnapshot) -> AppResult<()> {
    let limits = &staged.limits;
    verify_manifest_digest(&staged.manifest_json, &staged.manifest_sha256)?;
    let manifest = parse_manifest(&staged.manifest_json, limits)?;
    if manifest != staged.manifest {
        return fail(
            codes::STAGING_CHANGED,
            "StagedSnapshot.manifest 与原始清单字节不一致，拒绝恢复",
            "CHOOSE_ANOTHER",
        );
    }
    if manifest.archive.sha256 != staged.archive_sha256 {
        return fail(
            codes::STAGING_CHANGED,
            "StagedSnapshot.archive_sha256 与清单不一致，拒绝恢复",
            "CHOOSE_ANOTHER",
        );
    }
    verify_staged_files(&staged.staging_dir, &manifest, limits)
}
