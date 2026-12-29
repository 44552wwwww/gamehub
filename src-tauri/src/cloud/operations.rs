//! 应用内云存储操作：连接/探针，以及（后续）发现、下载、上传。
//!
//! 所有网络访问都经由 `LoopbackHttpTransport`（只回环、无重定向、无代理、无 TLS），
//! 密码只在发送请求时通过 `DpapiCredentialSource` 解密并以 Basic 头使用；不进入
//! 配置、日志、错误文本或任何返回结构。

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use super::bindings::{
    cloud_cache_root, credential_path, credentials_dir, load_bindings, now_rfc3339,
    record_verified_cloud_snapshot, remove_binding_index, resolve_binding, save_bindings,
    validate_binding_record, DiscoveryBaseline, StorageBindingRecord, StorageBindingsFile,
};
use super::types::{
    CheckStorageInput, CloudGameCandidate, CloudGameInfo, CloudPublishedSnapshot, CloudRootInfo,
    CloudSnapshotInfo, CloudSnapshotSource, CloudWarning, ConnectStorageInput,
    DeleteCloudSnapshotInput, DeleteCloudSnapshotResult, DisconnectStorageInput,
    DisconnectStorageResult, ListCloudGameCandidatesResult, ListCloudGamesInput,
    ListCloudGamesResult, ListCloudSnapshotsInput, ListCloudSnapshotsResult,
    SeedStorageBindingInput, StorageBindingView, VerifiedCloudSnapshot, BINDING_PROVIDER_ID,
    STORAGE_PROVIDER_DISPLAY,
};
use crate::error::{ApiError, AppResult};
use crate::saves::manifest::{parse_manifest, SnapshotManifest};
use crate::saves::package::{stage_package, verify_package};
use crate::saves::util::{sha256_bytes, sha256_file, SaveLimits};
use crate::storage::{
    is_readable_snapshot_directory_name, read_protected_password_hex_file,
    snapshot_directory_matches_id, unprotect_password_hex, validate_password,
    write_protected_password_file, write_protected_password_hex_file, CredentialError,
    DpapiCredentialSource, ExpectedObject, ListChildrenRequest, LoopbackHttpTransport,
    PublishedSnapshot, PutCondition, PutOutcome, QuarkWebDavConfig, RemoteEntry, RemoteKind,
    SafeSegment, ScopedPath, Sha256Hex, SnapshotLayout, StorageError, StorageErrorKind,
    StorageProvider, StreamingStorageProvider, WebDavProvider, MAX_LIST_LIMIT,
    SNAPSHOT_ARCHIVE_FILE, SNAPSHOT_MANIFEST_FILE,
};
use std::io::Write;
use std::time::{Duration, Instant};

fn invalid_label() -> ApiError {
    ApiError::new(
        "INVALID_STORAGE_LABEL",
        "显示名称过长或包含控制字符",
        "CHECK_STORAGE_SETTINGS",
    )
}

fn api_error(code: &str, message: &str, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

/// 在把用户输入变成任何绑定/凭证之前校验并规范化连接参数。
struct NormalizedBinding {
    config: QuarkWebDavConfig,
    base_url: String,
    test_prefix: String,
    username: String,
    label: String,
}

fn normalize_connect(
    base_url: &str,
    test_prefix: &str,
    username: &str,
    label: Option<&str>,
) -> AppResult<NormalizedBinding> {
    let base_url = base_url.trim();
    let test_prefix = test_prefix.trim();
    let username = username.trim();
    if username.is_empty()
        || username.chars().count() > crate::storage::MAX_USERNAME_CHARS
        || username.contains(':')
        || username.chars().any(char::is_control)
    {
        return Err(api_error(
            "INVALID_STORAGE_USERNAME",
            "网盘用户名不能为空、不能含冒号或控制字符，且长度必须在允许范围内",
            "CHECK_STORAGE_SETTINGS",
        ));
    }
    let config =
        QuarkWebDavConfig::with_base_url(base_url, test_prefix, username).map_err(|error| {
            let code = match error.code() {
                "INVALID_BASE_URL" => "INVALID_BASE_URL",
                "INVALID_TEST_PREFIX" => "INVALID_TEST_PREFIX",
                _ => "INVALID_STORAGE_SETTINGS",
            };
            ApiError::new(code, error.message(), "CHECK_STORAGE_SETTINGS")
        })?;
    let label = match label {
        Some(label) => {
            if label.chars().any(char::is_control) {
                return Err(invalid_label());
            }
            let trimmed = label.trim();
            if trimmed.chars().count() > super::bindings::MAX_LABEL_CHARS {
                return Err(invalid_label());
            }
            if trimmed.is_empty() {
                "本机 OpenList".to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        None => "本机 OpenList".to_owned(),
    };
    Ok(NormalizedBinding {
        base_url: config.base_url(),
        test_prefix: config.test_prefix().as_str().to_owned(),
        username: username.to_owned(),
        label,
        config,
    })
}

fn credential_error_to_api(error: CredentialError) -> ApiError {
    let code = error.code();
    let (api_code, message, next) = match code {
        "INVALID_PASSWORD" | "CREDENTIAL_PAYLOAD_INVALID" | "CREDENTIAL_FILE_INVALID_HEX" => (
            "CLOUD_CREDENTIAL_INVALID",
            "网盘密码或凭据密文无效；请重新输入密码后连接（不会显示或记录密码）",
            "RECONNECT_STORAGE",
        ),
        "DPAPI_UNPROTECT_FAILED" => (
            "CLOUD_CREDENTIAL_UNREADABLE",
            "当前 Windows 用户无法解密网盘凭据密文；请重新输入密码后连接",
            "RECONNECT_STORAGE",
        ),
        "DPAPI_UNAVAILABLE" => (
            "CLOUD_CREDENTIAL_UNAVAILABLE",
            "当前系统不支持 Windows 当前用户 DPAPI，无法读取或保存网盘凭据",
            "STOP",
        ),
        "CREDENTIAL_FILE_READ_FAILED" => (
            "CLOUD_CREDENTIAL_MISSING",
            "找不到或无法读取网盘凭据密文；请重新连接网盘",
            "RECONNECT_STORAGE",
        ),
        "CREDENTIAL_FILE_TOO_LARGE" => (
            "CLOUD_CREDENTIAL_INVALID",
            "网盘凭据密文文件超过允许大小，已拒绝读取；请重新连接网盘",
            "RECONNECT_STORAGE",
        ),
        _ => (
            "CLOUD_CREDENTIAL_STORE_FAILED",
            "无法在本机保存网盘凭据密文；未记录或显示任何密码",
            "RETRY_OR_CHECK_DISK",
        ),
    };
    ApiError::new(api_code, message, next)
}

/// 把协议层的静态错误映射为面向业务的 `ApiError`。绝不拼接服务端正文。
pub(crate) fn map_storage_error(error: &StorageError) -> ApiError {
    let (code, message, next): (&str, &str, &str) = match error.kind() {
        StorageErrorKind::AuthRequired => {
            if error.http_status() == Some(401) {
                (
                    "CLOUD_AUTH_REQUIRED",
                    "网盘拒绝授权（401）；请检查用户名和密码后重新连接",
                    "RECONNECT_STORAGE",
                )
            } else {
                (
                    "CLOUD_AUTH_REQUIRED",
                    "网盘授权不可用；请重新输入密码后连接",
                    "RECONNECT_STORAGE",
                )
            }
        }
        StorageErrorKind::Forbidden => (
            "CLOUD_FORBIDDEN",
            "网盘拒绝访问（403）；请检查测试前缀的读写权限",
            "CHECK_STORAGE_PERMISSION",
        ),
        StorageErrorKind::Retryable => (
            "CLOUD_UNREACHABLE",
            "无法连接本机 WebDAV 服务/读取超时，或 OpenList 暂时返回 HTTP 500（可能是夸克限流）；请确认 OpenList 已启动，稍后再核对",
            "RETRY",
        ),
        StorageErrorKind::QuotaExceeded => (
            "CLOUD_QUOTA_EXCEEDED",
            "网盘空间或配额不足",
            "FREE_SPACE_OR_CHOOSE_ANOTHER_STORAGE",
        ),
        StorageErrorKind::RateLimited => (
            "CLOUD_RATE_LIMITED",
            "网盘请求被限流，请稍后再试",
            "WAIT_AND_RETRY",
        ),
        StorageErrorKind::IntegrityMismatch => (
            "CLOUD_INTEGRITY_MISMATCH",
            "网盘返回的数据与校验不一致，已拒绝且不会当作有效快照",
            "RECHECK",
        ),
        StorageErrorKind::UnknownOutcome => (
            "CLOUD_OUTCOME_UNKNOWN",
            "写入响应丢失，结果未知；请只读核对原路径后再决定，不会自动重发",
            "RECHECK_ORIGINAL_PATH",
        ),
        StorageErrorKind::NonRetryable => match error.code() {
            "TEST_PREFIX_NOT_FOUND" | "COLLECTION_NOT_FOUND" => (
                "CLOUD_TEST_PREFIX_NOT_FOUND",
                "测试前缀在网盘上不存在（404）；请先在 OpenList 创建该目录，只读检查不会创建它",
                "CHECK_TEST_PREFIX",
            ),
            "TEST_PREFIX_NOT_A_COLLECTION" => (
                "CLOUD_TEST_PREFIX_NOT_A_COLLECTION",
                "测试前缀不是目录；请修正网盘绑定后再检查",
                "CHECK_TEST_PREFIX",
            ),
            "OBJECT_NOT_FOUND" => (
                "CLOUD_OBJECT_NOT_FOUND",
                "网盘上的对象不存在（404）",
                "REFRESH",
            ),
            "STREAMING_UNAVAILABLE" => (
                "CLOUD_STREAMING_UNAVAILABLE",
                "当前传输层不支持流式读取该对象",
                "UPDATE_APP",
            ),
            _ => (
                "CLOUD_STORAGE_ERROR",
                "网盘只读/写入操作失败；未提供或记录任何凭据与远端正文",
                "RETRY",
            ),
        },
    };
    ApiError::new(code, message, next)
}

fn transport_for_probe() -> AppResult<LoopbackHttpTransport> {
    LoopbackHttpTransport::new().map_err(|_| {
        api_error(
            "CLOUD_TRANSPORT_UNAVAILABLE",
            "无法初始化仅回环的 WebDAV 传输层",
            "RETRY",
        )
    })
}

fn config_for_record(record: &StorageBindingRecord) -> AppResult<QuarkWebDavConfig> {
    QuarkWebDavConfig::with_base_url(&record.base_url, &record.test_prefix, &record.username)
        .map_err(|_| {
            api_error(
                "CLOUD_BINDING_INVALID",
                "网盘绑定配置无效，请重新连接网盘",
                "RECONNECT_STORAGE",
            )
        })
}

fn probe_record(data_dir: &Path, record: &StorageBindingRecord) -> AppResult<()> {
    let config = config_for_record(record)?;
    let mut provider = WebDavProvider::new(
        config,
        transport_for_probe()?,
        DpapiCredentialSource::new(&record.username, credential_path(data_dir, record)),
    );
    provider
        .probe_test_prefix()
        .map_err(|error| map_storage_error(&error))
}

fn probe_pending(prepared: &NormalizedBinding, pending_path: &Path) -> AppResult<()> {
    let mut provider = WebDavProvider::new(
        prepared.config.clone(),
        transport_for_probe()?,
        DpapiCredentialSource::new(&prepared.username, pending_path),
    );
    provider
        .probe_test_prefix()
        .map_err(|error| map_storage_error(&error))
}

fn find_existing_binding(
    file: &StorageBindingsFile,
    prepared: &NormalizedBinding,
) -> Option<usize> {
    file.bindings.iter().position(|record| {
        record.provider == BINDING_PROVIDER_ID
            && record.base_url == prepared.base_url
            && record.test_prefix == prepared.test_prefix
            && record.username == prepared.username
    })
}

fn new_binding_id(file: &StorageBindingsFile) -> String {
    loop {
        let candidate = format!(
            "binding-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..20]
        );
        if file.find(&candidate).is_none() && crate::storage::SafeSegment::parse(&candidate).is_ok()
        {
            return candidate;
        }
    }
}

fn establish_binding(
    data_dir: &Path,
    prepared: &NormalizedBinding,
    pending_path: &Path,
) -> AppResult<StorageBindingView> {
    let mut file = load_bindings(data_dir)?;
    let existing = find_existing_binding(&file, prepared);
    let (binding_id, created_at) = match existing {
        Some(index) => (
            file.bindings[index].binding_id.clone(),
            file.bindings[index].created_at.clone(),
        ),
        None => (new_binding_id(&file), now_rfc3339()),
    };

    if let Err(error) = probe_pending(prepared, pending_path) {
        let _ = fs::remove_file(pending_path);
        return Err(error);
    }

    let final_path = credentials_dir(data_dir).join(format!("{binding_id}.dpapi"));
    if fs::rename(pending_path, &final_path).is_err() {
        let _ = fs::remove_file(pending_path);
        return Err(api_error(
            "CLOUD_CREDENTIAL_STORE_FAILED",
            "无法在本机保存网盘凭据密文；未记录或显示任何密码",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    let now = now_rfc3339();
    let record = StorageBindingRecord {
        binding_id: binding_id.clone(),
        provider: BINDING_PROVIDER_ID.to_owned(),
        base_url: prepared.base_url.clone(),
        test_prefix: prepared.test_prefix.clone(),
        label: prepared.label.clone(),
        username: prepared.username.clone(),
        credential_file: format!("{binding_id}.dpapi"),
        created_at,
        verified_at: Some(now.clone()),
        last_checked_at: Some(now),
        last_error: None,
    };
    if !validate_binding_record(&record) {
        let _ = fs::remove_file(&final_path);
        return Err(api_error(
            "CLOUD_BINDING_INVALID",
            "网盘绑定配置校验失败，未保存",
            "RECONNECT_STORAGE",
        ));
    }
    match existing {
        Some(index) => file.bindings[index] = record.clone(),
        None => file.bindings.push(record.clone()),
    }
    file.active_binding_id = Some(binding_id.clone());
    if let Err(error) = save_bindings(data_dir, &file) {
        // 新绑定写入失败时不要留下孤立密文；已有绑定保留同账号的有效新密文（已通过探针）。
        if existing.is_none() {
            let _ = fs::remove_file(&final_path);
        }
        return Err(error);
    }
    Ok(record.view(
        true,
        "连接检查通过：测试前缀只读可访问（身份未识别；本次检查未写入远端）",
    ))
}

fn pending_credential_path(data_dir: &Path) -> std::path::PathBuf {
    credentials_dir(data_dir).join(format!(".pending-{}.dpapi", uuid::Uuid::new_v4().simple()))
}

/// 连接网盘：校验输入 → DPAPI 加密到临时凭据文件 → 只读 PROPFIND 探针 → 成功后
/// 才保存绑定并设为 active。探针失败时删除临时密文，不把未验证绑定写成 connected。
pub fn connect_storage(
    data_dir: &Path,
    input: ConnectStorageInput,
) -> AppResult<StorageBindingView> {
    let prepared = normalize_connect(
        &input.base_url,
        &input.test_prefix,
        &input.username,
        input.label.as_deref(),
    )?;
    validate_password(&input.password).map_err(credential_error_to_api)?;
    let pending = pending_credential_path(data_dir);
    write_protected_password_file(&pending, &input.password).map_err(credential_error_to_api)?;
    establish_binding(data_dir, &prepared, &pending)
}

/// 用现有 `ConvertFrom-SecureString` 密文文件 seed 绑定：只复制密文，不读取/显示
/// 密码；仍会通过真实 DPAPI 解密与只读探针验证该密文对当前 Windows 用户可用。
pub fn seed_storage_binding_from_dpapi_file(
    data_dir: &Path,
    input: SeedStorageBindingInput,
) -> AppResult<StorageBindingView> {
    let prepared = normalize_connect(
        &input.base_url,
        &input.test_prefix,
        &input.username,
        input.label.as_deref(),
    )?;
    let hex_text = read_protected_password_hex_file(&input.credential_file)
        .map_err(credential_error_to_api)?;
    // 只验证当前用户可用；不保留明文。
    let secret = unprotect_password_hex(&hex_text).map_err(credential_error_to_api)?;
    drop(secret);
    let pending = pending_credential_path(data_dir);
    write_protected_password_hex_file(&pending, &hex_text).map_err(credential_error_to_api)?;
    establish_binding(data_dir, &prepared, &pending)
}

/// 实时只读检查（`PROPFIND Depth: 0`，无 MKCOL/PUT）。成功更新 verifiedAt 并清除
/// lastError；失败记录脱敏 lastError 并返回业务错误，绑定不会显示为 connected。
pub fn check_storage(data_dir: &Path, input: CheckStorageInput) -> AppResult<StorageBindingView> {
    let mut file = load_bindings(data_dir)?;
    let index = {
        let record = resolve_binding(&file, input.binding_id.as_deref())?;
        file.find_index(&record.binding_id)
            .expect("resolved binding must be in the same file")
    };
    let record = file.bindings[index].clone();
    let now = now_rfc3339();
    match probe_record(data_dir, &record) {
        Ok(()) => {
            let view = {
                let updated = &mut file.bindings[index];
                updated.verified_at = Some(now.clone());
                updated.last_checked_at = Some(now);
                updated.last_error = None;
                updated.view(
                    true,
                    "连接检查通过：测试前缀只读可访问（身份未识别；本次检查未写入远端）",
                )
            };
            save_bindings(data_dir, &file)?;
            Ok(view)
        }
        Err(error) => {
            let updated = &mut file.bindings[index];
            updated.last_checked_at = Some(now);
            updated.last_error = Some(format!("{}: {}", error.code, error.message));
            // 即便持久化失败也要把本次实时错误返回；不把失败伪装成成功。
            let _ = save_bindings(data_dir, &file);
            Err(error)
        }
    }
}

/// 断开绑定：移除记录与密文文件，并清除该绑定的云快照索引；不删除任何云端
/// 快照或本地存档/缓存。
pub fn disconnect_storage(
    data_dir: &Path,
    input: DisconnectStorageInput,
) -> AppResult<DisconnectStorageResult> {
    let mut file = load_bindings(data_dir)?;
    let target_id = match input.binding_id.as_deref() {
        Some(id) => {
            if file.find(id).is_none() {
                return Err(api_error(
                    "CLOUD_BINDING_NOT_FOUND",
                    "找不到指定的网盘绑定",
                    "REFRESH",
                ));
            }
            id.to_owned()
        }
        None => match file.active() {
            Some(active) => active.binding_id.clone(),
            None => {
                return Ok(DisconnectStorageResult {
                    binding_id: None,
                    disconnected: false,
                    message: "当前没有已保存的网盘绑定".to_owned(),
                })
            }
        },
    };
    let record = file
        .find(&target_id)
        .expect("target binding existence checked above")
        .clone();
    let index = file.find_index(&target_id).expect("checked above");
    file.bindings.remove(index);
    if file.active_binding_id.as_deref() == Some(target_id.as_str()) {
        file.active_binding_id = None;
    }
    save_bindings(data_dir, &file)?;
    let _ = fs::remove_file(credential_path(data_dir, &record));
    let _ = remove_binding_index(data_dir, &target_id);
    Ok(DisconnectStorageResult {
        binding_id: Some(target_id),
        disconnected: true,
        message: "已断开网盘绑定；没有删除任何云端快照或本地存档".to_owned(),
    })
}

// ---------------------------------------------------------------------------
// 云端发现、下载校验与流式发布
// ---------------------------------------------------------------------------

type AppWebDavProvider = WebDavProvider<LoopbackHttpTransport, DpapiCredentialSource>;

const CLOUD_GAMES_ROOT: &str = "GameHub/v1/games";

fn cloud_io_error(message: &str) -> ApiError {
    ApiError::new("CLOUD_CACHE_IO", message, "RETRY_OR_CHECK_DISK")
}

fn cloud_storage_error(error: StorageError) -> ApiError {
    let code = error.code().to_owned();
    let mut mapped = map_storage_error(&error);
    if mapped.code == "CLOUD_STORAGE_ERROR" {
        // Protocol error code is a static identifier, never a credential or server body.
        // Keeping it in the user-facing diagnostic makes real WebDAV incompatibilities
        // actionable without weakening redaction.
        mapped.message = format!(
            "网盘只读/写入操作失败（{}）；未提供或记录任何凭据与远端正文",
            code
        );
    }
    mapped
}

fn provider_for_record(
    data_dir: &Path,
    record: &StorageBindingRecord,
) -> AppResult<AppWebDavProvider> {
    Ok(WebDavProvider::new(
        config_for_record(record)?,
        transport_for_probe()?,
        DpapiCredentialSource::new(&record.username, credential_path(data_dir, record)),
    ))
}

/// Resolve a binding for read/write cloud operations. Merely having a saved record is not
/// enough: the last read-only probe must have succeeded. Operations never silently reconnect.
pub fn require_operational_binding(
    data_dir: &Path,
    binding_id: Option<&str>,
) -> AppResult<StorageBindingRecord> {
    let file = load_bindings(data_dir)?;
    let record = resolve_binding(&file, binding_id)?.clone();
    if !record.is_verified() {
        return Err(api_error(
            "CLOUD_NOT_CONNECTED",
            if record.last_error.is_some() {
                "这个网盘绑定的上次连接检查失败；请先重新检查连接，GameHub 不会使用已失效的绑定操作"
            } else {
                "这个网盘绑定尚未通过只读连接检查；请先检查连接"
            },
            "CHECK_STORAGE",
        ));
    }
    Ok(record)
}

fn safe_id(value: &str, kind: &str) -> AppResult<()> {
    SafeSegment::parse(value).map_err(|_| {
        api_error(
            "INVALID_CLOUD_ID",
            &format!("{kind} 不是合法的云端标识，无法访问云端快照"),
            "FIX_INPUT",
        )
    })?;
    Ok(())
}

fn cloud_snapshot_not_found() -> ApiError {
    api_error(
        "CLOUD_SNAPSHOT_INCOMPLETE",
        "云端快照缺少可验证的 manifest.json 或 save.zip，未列为可用版本",
        "REFRESH",
    )
}

/// 一个已在远端定位到的快照目录（旧版稳定 ID 目录或新版可读目录）。
#[derive(Clone)]
struct SnapshotDirectory {
    game_directory: String,
    snapshot_directory: String,
    archive_path: ScopedPath,
    manifest_path: ScopedPath,
}

/// 只按目录名解析快照目录中的对象路径；目录段在这里再次做严格形状校验，
/// manifest 的 gameId/snapshotId 与目录的匹配由 `inspect_cloud_snapshot` 核对。
fn snapshot_directory_paths(
    config: &QuarkWebDavConfig,
    game_directory: &str,
    snapshot_directory: &str,
) -> AppResult<SnapshotDirectory> {
    if !is_readable_snapshot_directory_name(game_directory)
        || !is_readable_snapshot_directory_name(snapshot_directory)
    {
        return Err(api_error(
            "CLOUD_SNAPSHOT_NAME_INVALID",
            "云端快照目录名不是安全的可读目录或稳定标识，已跳过且不会访问",
            "REFRESH",
        ));
    }
    let base = format!("{CLOUD_GAMES_ROOT}/{game_directory}/snapshots/{snapshot_directory}");
    let archive = crate::storage::cloud_archive_file(game_directory, snapshot_directory);
    let archive_path = config
        .scope()
        .resolve_readable(&format!("{base}/{archive}"))
        .map_err(cloud_storage_error)?;
    let manifest_path = config
        .scope()
        .resolve_readable(&format!("{base}/{SNAPSHOT_MANIFEST_FILE}"))
        .map_err(cloud_storage_error)?;
    Ok(SnapshotDirectory {
        game_directory: game_directory.to_owned(),
        snapshot_directory: snapshot_directory.to_owned(),
        archive_path,
        manifest_path,
    })
}

fn is_missing_collection(error: &StorageError) -> bool {
    matches!(
        error.code(),
        "COLLECTION_NOT_FOUND" | "OBJECT_NOT_FOUND" | "TEST_PREFIX_NOT_FOUND"
    )
}

/// Read every page. `Ok(None)` means the collection does not exist; all other provider
/// errors (auth/transport/protocol) are surfaced as business errors.
fn list_all_children(
    provider: &mut AppWebDavProvider,
    directory: &ScopedPath,
) -> AppResult<Option<Vec<RemoteEntry>>> {
    let mut cursor = None;
    let mut entries = Vec::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        if pages > 10_000 {
            return Err(api_error(
                "CLOUD_LIST_TOO_LARGE",
                "云端目录分页异常，已停止读取；没有修改远端或本地存档",
                "RETRY",
            ));
        }
        let first_page = cursor.is_none();
        let page = match provider.list_children(
            directory,
            ListChildrenRequest {
                limit: MAX_LIST_LIMIT,
                cursor,
            },
        ) {
            Ok(page) => page,
            Err(error) if first_page && is_missing_collection(&error) => return Ok(None),
            Err(error) => return Err(cloud_storage_error(error)),
        };
        entries.extend(page.entries);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(Some(entries))
}

struct ValidatedCloudSnapshot {
    info: CloudSnapshotInfo,
    manifest: SnapshotManifest,
    location: SnapshotDirectory,
}

struct ListingManifest {
    binding_id: String,
    path: ScopedPath,
    etag: String,
    bytes: Vec<u8>,
}

static LISTING_MANIFESTS: Mutex<Vec<ListingManifest>> = Mutex::new(Vec::new());

fn strong_etag(tag: &str) -> bool {
    tag.len() > 2
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag.as_bytes()[1..tag.len() - 1]
            .iter()
            .all(|byte| *byte == b'!' || (b'#'..=b'~').contains(byte) || *byte >= 128)
}

fn remember_manifest(binding_id: &str, path: &ScopedPath, etag: String, bytes: Vec<u8>) {
    if bytes.len() > 256 * 1024 || !strong_etag(&etag) {
        return;
    }
    if let Ok(mut cache) = LISTING_MANIFESTS.lock() {
        cache.retain(|item| item.binding_id != binding_id || &item.path != path);
        if cache.len() >= 32 {
            cache.remove(0);
        }
        cache.push(ListingManifest {
            binding_id: binding_id.to_owned(),
            path: path.clone(),
            etag,
            bytes,
        });
    }
}

fn cached_manifest(binding_id: &str, entry: &RemoteEntry) -> Option<Vec<u8>> {
    let cache = LISTING_MANIFESTS.lock().ok()?;
    cache
        .iter()
        .find(|item| {
            item.binding_id == binding_id
                && item.path == entry.path
                && entry.kind == RemoteKind::File
                && entry.etag.as_ref() == Some(&item.etag)
                && entry.size == Some(item.bytes.len() as u64)
        })
        .map(|item| item.bytes.clone())
}

#[cfg(test)]
#[test]
fn manifest_cache_requires_matching_binding_size_and_strong_validator() {
    for tag in ["", "\"\"", "weak", "W/\"weak\"", "\"one\", \"two\""] {
        assert!(!strong_etag(tag));
    }
    let config = QuarkWebDavConfig::with_base_url(
        "http://127.0.0.1:5244",
        "GameHubTests/cache",
        "cache-user",
    )
    .unwrap();
    let mut file = RemoteEntry {
        name: SNAPSHOT_MANIFEST_FILE.to_owned(),
        path: config.scope().resolve(SNAPSHOT_MANIFEST_FILE).unwrap(),
        kind: RemoteKind::File,
        size: Some(2),
        etag: Some("\"tag\"".to_owned()),
        last_modified: None,
    };
    remember_manifest("binding-a", &file.path, "\"tag\"".to_owned(), vec![1, 2]);
    assert_eq!(cached_manifest("binding-a", &file), Some(vec![1, 2]));
    assert_eq!(cached_manifest("binding-b", &file), None);
    file.size = Some(3);
    assert_eq!(cached_manifest("binding-a", &file), None);
    file.size = Some(2);
    file.etag = None;
    assert_eq!(cached_manifest("binding-a", &file), None);
}

fn read_manifest_bytes(
    provider: &mut AppWebDavProvider,
    location: &SnapshotDirectory,
) -> AppResult<(Vec<u8>, Option<String>)> {
    provider
        .get_bounded_with_etag(&location.manifest_path, 16 * 1024 * 1024)
        .map_err(|error| {
            if error.code() == "OBJECT_NOT_FOUND" {
                api_error(
                    "CLOUD_SNAPSHOT_INCOMPLETE",
                    "云端快照缺少 manifest.json，未列为可用版本",
                    "REFRESH",
                )
            } else {
                cloud_storage_error(error)
            }
        })
}

fn inspect_cloud_snapshot(
    provider: &mut AppWebDavProvider,
    binding_id: &str,
    location: &SnapshotDirectory,
    expected_game_id: Option<&str>,
    expected_snapshot_id: Option<&str>,
    listing: Option<&[RemoteEntry]>,
) -> AppResult<ValidatedCloudSnapshot> {
    let listed_manifest = listing.and_then(|files| {
        files
            .iter()
            .find(|file| file.path == location.manifest_path)
    });
    let (manifest_bytes, fetched_etag) =
        match listed_manifest.and_then(|entry| cached_manifest(binding_id, entry)) {
            Some(bytes) => (bytes, None),
            None => read_manifest_bytes(provider, location)?,
        };
    let manifest = parse_manifest(&manifest_bytes, &SaveLimits::default()).map_err(|error| {
        api_error(
            "CLOUD_SNAPSHOT_INVALID",
            &format!("云端清单未通过校验（{}），该快照不列为恢复候选", error.code),
            "REFRESH",
        )
    })?;
    if SafeSegment::parse(&manifest.game_id).is_err()
        || SafeSegment::parse(&manifest.snapshot_id).is_err()
    {
        return Err(api_error(
            "CLOUD_SNAPSHOT_INVALID",
            "云端清单的 gameId/snapshotId 不是合法稳定标识，该快照不列为恢复候选",
            "REFRESH",
        ));
    }
    if expected_game_id.is_some_and(|expected| manifest.game_id != expected)
        || expected_snapshot_id.is_some_and(|expected| manifest.snapshot_id != expected)
    {
        return Err(api_error(
            "CLOUD_SNAPSHOT_INVALID",
            "云端清单的 gameId/snapshotId 与请求的快照不一致，该快照不列为恢复候选",
            "REFRESH",
        ));
    }
    if manifest.archive.path != SNAPSHOT_ARCHIVE_FILE
        || !snapshot_directory_matches_id(&location.game_directory, &manifest.game_id)
        || !snapshot_directory_matches_id(&location.snapshot_directory, &manifest.snapshot_id)
    {
        return Err(api_error(
            "CLOUD_SNAPSHOT_INVALID",
            "云端清单的 gameId/snapshotId/archive 路径与目录位置不一致，该快照不列为恢复候选",
            "REFRESH",
        ));
    }
    let listed_archive = listing.and_then(|files| {
        files
            .iter()
            .find(|file| file.path == location.archive_path && file.size.is_some())
    });
    let archive = match listed_archive {
        Some(file) => Some((file.kind, file.size)),
        None => provider
            .stat(&location.archive_path)
            .map_err(cloud_storage_error)?
            .map(|meta| (meta.kind, meta.size)),
    };
    let (kind, size) = archive.ok_or_else(|| {
        api_error(
            "CLOUD_SNAPSHOT_INCOMPLETE",
            "云端快照缺少归档文件，未列为可用版本",
            "REFRESH",
        )
    })?;
    if kind != RemoteKind::File || size != Some(manifest.archive.size) {
        return Err(api_error(
            "CLOUD_SNAPSHOT_INCOMPLETE",
            "云端归档不是普通文件或其大小与 manifest.json 不一致，未列为可用版本",
            "REFRESH",
        ));
    }
    let total_bytes = manifest.total_bytes().ok_or_else(|| {
        api_error(
            "CLOUD_SNAPSHOT_INVALID",
            "云端清单的展开总字节数溢出，拒绝该快照",
            "REFRESH",
        )
    })?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    if let (Some(entry), Some(etag)) = (listed_manifest, fetched_etag) {
        if entry.kind == RemoteKind::File
            && entry.etag.as_ref() == Some(&etag)
            && entry.size == Some(manifest_bytes.len() as u64)
        {
            remember_manifest(binding_id, &location.manifest_path, etag, manifest_bytes);
        }
    }
    let info = CloudSnapshotInfo {
        snapshot_id: manifest.snapshot_id.clone(),
        game_id: manifest.game_id.clone(),
        game_name: manifest.game_name.clone(),
        parent_id: manifest.parent_id.clone(),
        created_at: manifest.created_at.clone(),
        file_count: manifest.file_count(),
        total_bytes,
        archive_size: manifest.archive.size,
        manifest_sha256,
        archive_sha256: manifest.archive.sha256.clone(),
        binding_id: binding_id.to_owned(),
        source: CloudSnapshotSource::Cloud,
    };
    Ok(ValidatedCloudSnapshot {
        info,
        manifest,
        location: location.clone(),
    })
}

fn snapshot_error_is_soft(error: &ApiError) -> bool {
    !matches!(
        error.code.as_str(),
        "CLOUD_AUTH_REQUIRED"
            | "CLOUD_FORBIDDEN"
            | "CLOUD_UNREACHABLE"
            | "CLOUD_RATE_LIMITED"
            | "CLOUD_OUTCOME_UNKNOWN"
            | "CLOUD_QUOTA_EXCEEDED"
            | "CLOUD_CREDENTIAL_INVALID"
            | "CLOUD_CREDENTIAL_MISSING"
            | "CLOUD_CREDENTIAL_UNREADABLE"
            | "CLOUD_CREDENTIAL_UNAVAILABLE"
            | "CLOUD_CREDENTIAL_STORE_FAILED"
            | "CLOUD_TRANSPORT_UNAVAILABLE"
    )
}

fn sort_validated_snapshots(items: &mut [ValidatedCloudSnapshot]) {
    items.sort_by(|left, right| {
        let lt = chrono::DateTime::parse_from_rfc3339(&left.info.created_at).ok();
        let rt = chrono::DateTime::parse_from_rfc3339(&right.info.created_at).ok();
        rt.cmp(&lt)
            .then_with(|| right.info.created_at.cmp(&left.info.created_at))
            .then_with(|| right.info.snapshot_id.cmp(&left.info.snapshot_id))
            .then_with(|| {
                left.location
                    .game_directory
                    .cmp(&right.location.game_directory)
            })
            .then_with(|| {
                left.location
                    .snapshot_directory
                    .cmp(&right.location.snapshot_directory)
            })
    });
}

/// The same snapshotId may exist in more than one valid directory (for example a legacy
/// directory and a readable directory written before/after a rename). Keep one valid
/// copy: the first after the deterministic newest-first ordering.
fn dedupe_validated_snapshots(items: Vec<ValidatedCloudSnapshot>) -> Vec<ValidatedCloudSnapshot> {
    let mut seen: HashSet<String> = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.info.snapshot_id.clone()))
        .collect()
}

struct GameDirectoryDiscovery {
    directory_present: bool,
    items: Vec<ValidatedCloudSnapshot>,
    warnings: Vec<CloudWarning>,
}

/// Inspect every snapshot directory under one game directory (legacy or readable).
/// `expected_game_id` is `Some` for `list_cloud_snapshots`, `None` when discovering all
/// games. Manifest ids are authoritative; a manifest that does not match the directory
/// name (or the requested game) is skipped with a warning, never grouped into a game.
fn discover_game_directory(
    provider: &mut AppWebDavProvider,
    config: &QuarkWebDavConfig,
    binding_id: &str,
    game_directory: &str,
    expected_game_id: Option<&str>,
) -> AppResult<GameDirectoryDiscovery> {
    let snapshots_dir = config
        .scope()
        .resolve_readable(&format!("{CLOUD_GAMES_ROOT}/{game_directory}/snapshots"))
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(provider, &snapshots_dir)? else {
        return Ok(GameDirectoryDiscovery {
            directory_present: false,
            items: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let warning_game_id = expected_game_id.unwrap_or(game_directory);
    let mut items: Vec<ValidatedCloudSnapshot> = Vec::new();
    let mut warnings = Vec::new();
    for entry in entries {
        if entry.kind != RemoteKind::Collection {
            continue;
        }
        let snapshot_directory = entry.name;
        if !is_readable_snapshot_directory_name(&snapshot_directory) {
            warnings.push(
                CloudWarning::new(
                    "CLOUD_SNAPSHOT_NAME_INVALID",
                    "云端快照目录名不是安全的可读目录或稳定标识，已跳过且不会访问",
                )
                .for_snapshot(warning_game_id, &snapshot_directory),
            );
            continue;
        }
        let location = match snapshot_directory_paths(config, game_directory, &snapshot_directory) {
            Ok(location) => location,
            Err(error) if snapshot_error_is_soft(&error) => {
                warnings.push(
                    CloudWarning::new(&error.code, error.message)
                        .for_snapshot(warning_game_id, &snapshot_directory),
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        let inspected = list_all_children(provider, &entry.path).and_then(|files| {
            let files = files.ok_or_else(cloud_snapshot_not_found)?;
            inspect_cloud_snapshot(
                provider,
                binding_id,
                &location,
                expected_game_id,
                None,
                Some(&files),
            )
        });
        match inspected {
            Ok(item) => items.push(item),
            Err(error) if snapshot_error_is_soft(&error) => warnings.push(
                CloudWarning::new(&error.code, error.message)
                    .for_snapshot(warning_game_id, &snapshot_directory),
            ),
            Err(error) => return Err(error),
        }
    }
    sort_validated_snapshots(&mut items);
    let items = dedupe_validated_snapshots(items);
    Ok(GameDirectoryDiscovery {
        directory_present: true,
        items,
        warnings,
    })
}

struct CloudGameDiscovery {
    directory_present: bool,
    snapshots: Vec<CloudSnapshotInfo>,
    warnings: Vec<CloudWarning>,
}

/// Discover all complete snapshots of `game_id` across every legacy and readable game
/// directory in the bound account. Different directories (old name, new name, legacy
/// fixed layout) are grouped by the stable `gameId` read from each manifest.
fn discover_cloud_game(
    provider: &mut AppWebDavProvider,
    config: &QuarkWebDavConfig,
    binding_id: &str,
    game_id: &str,
) -> AppResult<CloudGameDiscovery> {
    let games_dir = config
        .scope()
        .resolve(CLOUD_GAMES_ROOT)
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(provider, &games_dir)? else {
        return Ok(CloudGameDiscovery {
            directory_present: false,
            snapshots: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let mut items: Vec<ValidatedCloudSnapshot> = Vec::new();
    let mut warnings = Vec::new();
    let mut directory_present = false;
    for entry in entries {
        if entry.kind != RemoteKind::Collection {
            continue;
        }
        if !snapshot_directory_matches_id(&entry.name, game_id) {
            continue;
        }
        if !is_readable_snapshot_directory_name(&entry.name) {
            warnings.push(
                CloudWarning::new(
                    "CLOUD_GAME_NAME_INVALID",
                    "云端游戏目录名不是安全的可读目录或稳定标识，已跳过且不会访问",
                )
                .for_game(game_id),
            );
            continue;
        }
        match discover_game_directory(provider, config, binding_id, &entry.name, Some(game_id)) {
            Ok(discovery) => {
                directory_present |= discovery.directory_present;
                warnings.extend(discovery.warnings);
                items.extend(discovery.items);
            }
            Err(error) if snapshot_error_is_soft(&error) => {
                warnings.push(CloudWarning::new(&error.code, error.message).for_game(game_id))
            }
            Err(error) => return Err(error),
        }
    }
    sort_validated_snapshots(&mut items);
    let items = dedupe_validated_snapshots(items);
    let mut snapshots = Vec::with_capacity(items.len());
    for item in items {
        snapshots.push(item.info);
    }
    Ok(CloudGameDiscovery {
        directory_present,
        snapshots,
        warnings,
    })
}

/// Permanently delete one validated cloud snapshot directory, then remove it from the
/// local cloud index. Callers must have already obtained the user's explicit confirmation.
pub fn delete_cloud_snapshot(
    data_dir: &Path,
    input: DeleteCloudSnapshotInput,
) -> AppResult<DeleteCloudSnapshotResult> {
    delete_snapshot(data_dir, input, None)
}

pub(crate) fn delete_verified_automatic(
    data_dir: &Path,
    expected: &CloudSnapshotInfo,
) -> AppResult<DeleteCloudSnapshotResult> {
    delete_snapshot(
        data_dir,
        DeleteCloudSnapshotInput {
            binding_id: Some(expected.binding_id.clone()),
            game_id: expected.game_id.clone(),
            snapshot_id: expected.snapshot_id.clone(),
        },
        Some(expected),
    )
}

fn delete_snapshot(
    data_dir: &Path,
    input: DeleteCloudSnapshotInput,
    expected: Option<&CloudSnapshotInfo>,
) -> AppResult<DeleteCloudSnapshotResult> {
    let game_id = input.game_id.trim();
    let snapshot_id = input.snapshot_id.trim();
    safe_id(game_id, "gameId")?;
    safe_id(snapshot_id, "snapshotId")?;
    let record = require_operational_binding(data_dir, input.binding_id.as_deref())?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let located = locate_cloud_snapshot(
        &mut provider,
        &config,
        &record.binding_id,
        game_id,
        snapshot_id,
    )?;
    if expected.is_some_and(|snapshot| snapshot != &located.info) {
        return Err(api_error(
            "CLOUD_SNAPSHOT_CHANGED",
            "云端版本与已验证记录不一致，已停止清理",
            "REFRESH",
        ));
    }
    let path = config
        .scope()
        .resolve_readable(&format!(
            "{CLOUD_GAMES_ROOT}/{}/snapshots/{}",
            located.location.game_directory, located.location.snapshot_directory
        ))
        .map_err(cloud_storage_error)?;
    provider.delete_scoped(&path).map_err(cloud_storage_error)?;
    let remaining_count =
        super::bindings::forget_snapshot(data_dir, &located.info).map_err(|_| {
            api_error(
                "CLOUD_DELETE_FAILED",
                "已删除云端版本，本地索引更新失败，请刷新列表",
                "RECHECK_ORIGINAL_PATH",
            )
        })?;
    Ok(DeleteCloudSnapshotResult {
        game_id: game_id.to_owned(),
        snapshot_id: snapshot_id.to_owned(),
        deleted: true,
        remaining: remaining_count,
    })
}

/// List structurally complete snapshots for one game in the bound account directory.
/// Both legacy `{gameId}/snapshots/{snapshotId}` directories and readable
/// `{name}__{gameId}/snapshots/{time}__{snapshotId}` directories are inspected.
/// The whole archive is not downloaded here; `inspect_cloud_snapshot` requires a valid
/// manifest and an archive whose size matches. Missing/empty game directories are valid
/// "no backup" results and update the offline cloud index accordingly.
pub fn list_cloud_snapshots(
    data_dir: &Path,
    input: ListCloudSnapshotsInput,
) -> AppResult<ListCloudSnapshotsResult> {
    let game_id = input.game_id.trim();
    safe_id(game_id, "gameId")?;
    let baseline = DiscoveryBaseline::capture(data_dir);
    let record = require_operational_binding(data_dir, input.binding_id.as_deref())?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let discovery = discover_cloud_game(&mut provider, &config, &record.binding_id, game_id)?;
    baseline.publish(
        data_dir,
        &record.binding_id,
        game_id,
        discovery
            .snapshots
            .first()
            .map(|snapshot| snapshot.game_name.as_str()),
        discovery.snapshots.clone(),
    )?;
    Ok(ListCloudSnapshotsResult {
        binding_id: record.binding_id,
        directory_present: discovery.directory_present,
        snapshots: discovery.snapshots,
        warnings: discovery.warnings,
        listed_at: now_rfc3339(),
    })
}

/// Locate and validate one snapshot by stable gameId/snapshotId across all matching
/// legacy/readable directories. Returns the deterministic newest-first valid candidate
/// (the same ordering used by listings); soft per-directory failures are skipped.
fn locate_cloud_snapshot(
    provider: &mut AppWebDavProvider,
    config: &QuarkWebDavConfig,
    binding_id: &str,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<ValidatedCloudSnapshot> {
    let games_dir = config
        .scope()
        .resolve(CLOUD_GAMES_ROOT)
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(provider, &games_dir)? else {
        return Err(cloud_snapshot_not_found());
    };
    let mut game_directories: Vec<String> = entries
        .into_iter()
        .filter(|entry| {
            entry.kind == RemoteKind::Collection
                && is_readable_snapshot_directory_name(&entry.name)
                && snapshot_directory_matches_id(&entry.name, game_id)
        })
        .map(|entry| entry.name)
        .collect();
    game_directories.sort();
    let mut valid: Vec<ValidatedCloudSnapshot> = Vec::new();
    let mut first_soft: Option<ApiError> = None;
    for game_directory in game_directories {
        let snapshots_dir = config
            .scope()
            .resolve_readable(&format!("{CLOUD_GAMES_ROOT}/{game_directory}/snapshots"))
            .map_err(cloud_storage_error)?;
        let Some(snapshot_entries) = list_all_children(provider, &snapshots_dir)? else {
            continue;
        };
        let mut snapshot_directories: Vec<String> = snapshot_entries
            .into_iter()
            .filter(|entry| {
                entry.kind == RemoteKind::Collection
                    && is_readable_snapshot_directory_name(&entry.name)
                    && snapshot_directory_matches_id(&entry.name, snapshot_id)
            })
            .map(|entry| entry.name)
            .collect();
        snapshot_directories.sort();
        for snapshot_directory in snapshot_directories {
            let location =
                match snapshot_directory_paths(config, &game_directory, &snapshot_directory) {
                    Ok(location) => location,
                    Err(error) => {
                        if first_soft.is_none() {
                            first_soft = Some(error);
                        }
                        continue;
                    }
                };
            match inspect_cloud_snapshot(
                provider,
                binding_id,
                &location,
                Some(game_id),
                Some(snapshot_id),
                None,
            ) {
                Ok(item) => valid.push(item),
                Err(error) if snapshot_error_is_soft(&error) => {
                    if first_soft.is_none() {
                        first_soft = Some(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
    sort_validated_snapshots(&mut valid);
    if let Some(first) = valid.into_iter().next() {
        return Ok(first);
    }
    Err(first_soft.unwrap_or_else(cloud_snapshot_not_found))
}

/// Read the validated manifest of one cloud snapshot by stable gameId/snapshotId.
pub fn read_cloud_manifest(
    data_dir: &Path,
    binding_id: Option<&str>,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<SnapshotManifest> {
    safe_id(game_id, "gameId")?;
    safe_id(snapshot_id, "snapshotId")?;
    let record = require_operational_binding(data_dir, binding_id)?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    Ok(locate_cloud_snapshot(
        &mut provider,
        &config,
        &record.binding_id,
        game_id,
        snapshot_id,
    )?
    .manifest)
}

fn game_directory_identity(directory_name: &str) -> (String, String) {
    if let Some((name, id)) = directory_name.rsplit_once("__") {
        if !name.is_empty() && !id.is_empty() {
            return (name.to_owned(), id.to_owned());
        }
    }
    (directory_name.to_owned(), directory_name.to_owned())
}

/// Recovery step 1: only list top-level game directory names. This makes exactly one
/// PROPFIND and deliberately does not enter snapshots/ or read manifests.
pub fn list_cloud_game_candidates(
    data_dir: &Path,
    input: ListCloudGamesInput,
) -> AppResult<ListCloudGameCandidatesResult> {
    let record = require_operational_binding(data_dir, input.binding_id.as_deref())?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let games_dir = config
        .scope()
        .resolve(CLOUD_GAMES_ROOT)
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(&mut provider, &games_dir)? else {
        return Ok(ListCloudGameCandidatesResult {
            binding_id: record.binding_id,
            root_present: false,
            candidates: Vec::new(),
            warnings: vec![CloudWarning::new(
                "CLOUD_NO_GAMES_ROOT",
                "网盘绑定目录中还没有 GameHub/v1/games；没有执行任何写入或创建",
            )],
            listed_at: now_rfc3339(),
        });
    };
    let mut candidates: Vec<CloudGameCandidate> = Vec::new();
    let mut warnings = Vec::new();
    for entry in entries {
        if entry.kind != RemoteKind::Collection {
            continue;
        }
        if !is_readable_snapshot_directory_name(&entry.name) {
            warnings.push(
                CloudWarning::new(
                    "CLOUD_GAME_NAME_INVALID",
                    "云端游戏目录名不是安全的可读目录或稳定标识，已跳过且不会访问",
                )
                .for_game(&entry.name),
            );
            continue;
        }
        let (game_name, game_id) = game_directory_identity(&entry.name);
        if game_id.is_empty() {
            continue;
        }
        // Hide our own live E2E/acceptance fixtures from the user-facing recovery list.
        if game_id.starts_with("game-cloud-e2e-")
            || game_id.starts_with("game-cloud-backup-live-")
            || game_name.contains("验收夹具")
        {
            continue;
        }
        if let Some(existing) = candidates.iter_mut().find(|item| item.game_id == game_id) {
            // Prefer a readable name over a legacy raw-ID directory when both exist.
            if existing.game_name == existing.game_id && game_name != game_id {
                existing.game_name = game_name;
            }
            continue;
        }
        candidates.push(CloudGameCandidate {
            game_id,
            game_name,
            binding_id: record.binding_id.clone(),
        });
    }
    candidates.sort_by(|left, right| {
        left.game_name
            .to_lowercase()
            .cmp(&right.game_name.to_lowercase())
            .then_with(|| left.game_id.cmp(&right.game_id))
    });
    Ok(ListCloudGameCandidatesResult {
        binding_id: record.binding_id,
        root_present: true,
        candidates,
        warnings,
        listed_at: now_rfc3339(),
    })
}

/// Recovery step 2: validate only the game the user selected. Other game directories
/// are never entered and no other manifests/archives are fetched.
pub fn inspect_cloud_game(
    data_dir: &Path,
    input: ListCloudSnapshotsInput,
) -> AppResult<CloudGameInfo> {
    let game_id = input.game_id.trim();
    safe_id(game_id, "gameId")?;
    let baseline = DiscoveryBaseline::capture(data_dir);
    let record = require_operational_binding(data_dir, input.binding_id.as_deref())?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let games_dir = config
        .scope()
        .resolve(CLOUD_GAMES_ROOT)
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(&mut provider, &games_dir)? else {
        return Err(ApiError::new(
            "CLOUD_GAME_NOT_FOUND",
            "网盘里还没有 GameHub 云备份目录，不能找回这个游戏",
            "REFRESH",
        ));
    };
    let mut items: Vec<ValidatedCloudSnapshot> = Vec::new();
    let mut last_soft_error: Option<ApiError> = None;
    for entry in entries {
        if entry.kind != RemoteKind::Collection
            || !is_readable_snapshot_directory_name(&entry.name)
            || !snapshot_directory_matches_id(&entry.name, game_id)
        {
            continue;
        }
        match discover_game_directory(
            &mut provider,
            &config,
            &record.binding_id,
            &entry.name,
            Some(game_id),
        ) {
            Ok(discovery) => items.extend(discovery.items),
            Err(error) if snapshot_error_is_soft(&error) => {
                if last_soft_error.is_none() {
                    last_soft_error = Some(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    sort_validated_snapshots(&mut items);
    let items = dedupe_validated_snapshots(items);
    let Some(latest) = items.first() else {
        return Err(last_soft_error.unwrap_or_else(|| {
            ApiError::new(
                "CLOUD_SNAPSHOT_NOT_FOUND",
                "这个云端游戏目录里没有结构完整、可恢复的存档快照",
                "REFRESH",
            )
        }));
    };
    let snapshots: Vec<CloudSnapshotInfo> = items.iter().map(|item| item.info.clone()).collect();
    let total_bytes = snapshots
        .iter()
        .try_fold(0u64, |sum, snapshot| sum.checked_add(snapshot.archive_size))
        .unwrap_or(u64::MAX);
    let roots = latest
        .manifest
        .roots
        .iter()
        .map(|root| CloudRootInfo {
            root_id: root.root_id.clone(),
            path: root.path.clone(),
            kind: root.kind,
        })
        .collect();
    baseline.publish(
        data_dir,
        &record.binding_id,
        game_id,
        Some(&latest.info.game_name),
        snapshots.clone(),
    )?;
    Ok(CloudGameInfo {
        game_id: latest.info.game_id.clone(),
        game_name: latest.info.game_name.clone(),
        binding_id: record.binding_id,
        snapshot_count: snapshots.len(),
        latest_snapshot_id: latest.info.snapshot_id.clone(),
        latest_created_at: latest.info.created_at.clone(),
        latest_total_bytes: latest.info.total_bytes,
        latest_archive_size: latest.info.archive_size,
        total_bytes,
        roots,
        snapshots,
    })
}

/// Discover cloud games that have at least one structurally complete snapshot. All
/// matching directories (legacy and readable, old and new game names) are grouped by the
/// manifest's stable `gameId`. The latest complete snapshot supplies display metadata
/// and root labels only; these labels are never interpreted as local filesystem paths.
pub fn list_cloud_games(
    data_dir: &Path,
    input: ListCloudGamesInput,
) -> AppResult<ListCloudGamesResult> {
    let baseline = DiscoveryBaseline::capture(data_dir);
    let record = require_operational_binding(data_dir, input.binding_id.as_deref())?;
    let config = config_for_record(&record)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let games_dir = config
        .scope()
        .resolve(CLOUD_GAMES_ROOT)
        .map_err(cloud_storage_error)?;
    let Some(entries) = list_all_children(&mut provider, &games_dir)? else {
        return Ok(ListCloudGamesResult {
            binding_id: record.binding_id,
            root_present: false,
            games: Vec::new(),
            warnings: vec![CloudWarning::new(
                "CLOUD_NO_GAMES_ROOT",
                "网盘绑定目录中还没有 GameHub/v1/games；没有执行任何写入或创建",
            )],
            listed_at: now_rfc3339(),
        });
    };
    let mut warnings = Vec::new();
    let mut groups: Vec<(String, Vec<ValidatedCloudSnapshot>)> = Vec::new();
    for entry in entries {
        if entry.kind != RemoteKind::Collection {
            continue;
        }
        if !is_readable_snapshot_directory_name(&entry.name) {
            warnings.push(
                CloudWarning::new(
                    "CLOUD_GAME_NAME_INVALID",
                    "云端游戏目录名不是安全的可读目录或稳定标识，已跳过且不会访问",
                )
                .for_game(&entry.name),
            );
            continue;
        }
        let discovery = match discover_game_directory(
            &mut provider,
            &config,
            &record.binding_id,
            &entry.name,
            None,
        ) {
            Ok(discovery) => discovery,
            Err(error) if snapshot_error_is_soft(&error) => {
                warnings.push(CloudWarning::new(&error.code, error.message).for_game(&entry.name));
                continue;
            }
            Err(error) => return Err(error),
        };
        warnings.extend(discovery.warnings);
        for item in discovery.items {
            let game_id = item.info.game_id.clone();
            match groups.iter_mut().find(|(existing, _)| *existing == game_id) {
                Some((_, items)) => items.push(item),
                None => groups.push((game_id, vec![item])),
            }
        }
    }
    let mut games = Vec::new();
    for (game_id, mut items) in groups {
        sort_validated_snapshots(&mut items);
        let items = dedupe_validated_snapshots(items);
        let Some(latest) = items.first() else {
            continue;
        };
        let snapshots: Vec<CloudSnapshotInfo> =
            items.iter().map(|item| item.info.clone()).collect();
        let total_bytes = snapshots
            .iter()
            .try_fold(0u64, |sum, snapshot| sum.checked_add(snapshot.archive_size))
            .unwrap_or(u64::MAX);
        let roots = latest
            .manifest
            .roots
            .iter()
            .map(|root| CloudRootInfo {
                root_id: root.root_id.clone(),
                path: root.path.clone(),
                kind: root.kind,
            })
            .collect();
        baseline.publish(
            data_dir,
            &record.binding_id,
            &game_id,
            Some(&latest.info.game_name),
            snapshots.clone(),
        )?;
        games.push(CloudGameInfo {
            game_id: latest.info.game_id.clone(),
            game_name: latest.info.game_name.clone(),
            binding_id: record.binding_id.clone(),
            snapshot_count: snapshots.len(),
            latest_snapshot_id: latest.info.snapshot_id.clone(),
            latest_created_at: latest.info.created_at.clone(),
            latest_total_bytes: latest.info.total_bytes,
            latest_archive_size: latest.info.archive_size,
            total_bytes,
            roots,
            snapshots,
        });
    }
    games.sort_by(|left, right| {
        let lt = chrono::DateTime::parse_from_rfc3339(&left.latest_created_at).ok();
        let rt = chrono::DateTime::parse_from_rfc3339(&right.latest_created_at).ok();
        rt.cmp(&lt)
            .then_with(|| right.latest_created_at.cmp(&left.latest_created_at))
            .then_with(|| left.game_name.cmp(&right.game_name))
    });
    Ok(ListCloudGamesResult {
        binding_id: record.binding_id,
        root_present: true,
        games,
        warnings,
        listed_at: now_rfc3339(),
    })
}

fn ensure_cache_parent(path: &Path) -> AppResult<()> {
    fs::create_dir_all(path)
        .map_err(|_| cloud_io_error("无法创建本机云快照缓存目录；没有改动游戏存档或云端对象"))
}

fn remove_dir_quiet(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

/// Download one cloud snapshot into app-data cache using a fresh provider/connection,
/// verify manifest bytes, full archive length+SHA-256, ZIP structure and every extracted
/// file against the manifest, then atomically adopt the verified cache. Any failure drops
/// the temporary files; game directories are never touched by this function.
pub fn download_cloud_snapshot_to_cache(
    data_dir: &Path,
    binding_id: Option<&str>,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<VerifiedCloudSnapshot> {
    safe_id(game_id, "gameId")?;
    safe_id(snapshot_id, "snapshotId")?;
    let record = require_operational_binding(data_dir, binding_id)?;
    let config = config_for_record(&record)?;
    let (snapshot, manifest, location, manifest_sha256) = {
        let mut provider = provider_for_record(data_dir, &record)?;
        let initial = locate_cloud_snapshot(
            &mut provider,
            &config,
            &record.binding_id,
            game_id,
            snapshot_id,
        )?;
        let digest = initial.info.manifest_sha256.clone();
        (initial.info, initial.manifest, initial.location, digest)
    };
    download_cloud_snapshot_from_initial(
        data_dir,
        &record,
        game_id,
        snapshot_id,
        snapshot,
        manifest,
        location,
        manifest_sha256,
    )
}

/// Full verification and cache adoption for a snapshot whose directory is already known.
/// Used by the upload verify step so it does not re-list the entire `/games` tree right
/// after the writes already consumed the Quark request budget. All integrity checks,
/// fresh-provider manifest/archive downloads and isolated extraction stay identical.
fn download_cloud_snapshot_from_initial(
    data_dir: &Path,
    record: &StorageBindingRecord,
    game_id: &str,
    snapshot_id: &str,
    mut snapshot: CloudSnapshotInfo,
    manifest: SnapshotManifest,
    location: SnapshotDirectory,
    manifest_sha256: String,
) -> AppResult<VerifiedCloudSnapshot> {
    let expected_size = manifest.archive.size;
    let expected_sha = manifest.archive.sha256.clone();

    let binding_root = cloud_cache_root(data_dir).join(&record.binding_id);
    let game_root = binding_root.join(game_id);
    ensure_cache_parent(&game_root)?;
    let cache_dir = game_root.join(snapshot_id);
    let temp_dir = game_root.join(format!(".download-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&temp_dir)
        .map_err(|_| cloud_io_error("无法创建云快照下载临时目录；未改动任何存档"))?;
    let temp_archive = temp_dir.join("save.zip");
    let temp_manifest = temp_dir.join("manifest.json");
    let temp_extract = temp_dir.join("verify-extract");

    let download_result = (|| -> AppResult<()> {
        // Independent new provider: upload connection state, caches and prior listings are
        // not trusted. Manifest bytes must be byte-identical to what listing inspected.
        let mut provider = provider_for_record(data_dir, &record)?;
        let manifest_bytes = provider
            .get_bounded(&location.manifest_path, 16 * 1024 * 1024)
            .map_err(cloud_storage_error)?;
        if sha256_bytes(&manifest_bytes) != manifest_sha256 {
            return Err(api_error(
                "CLOUD_INTEGRITY_MISMATCH",
                "云端 manifest.json 在列表之后发生变化，已拒绝该快照且没有改动存档",
                "REFRESH",
            ));
        }
        fs::write(&temp_manifest, &manifest_bytes)
            .map_err(|_| cloud_io_error("无法写入云快照清单临时文件"))?;
        let sha = Sha256Hex::parse(&expected_sha).map_err(cloud_storage_error)?;
        let expected = ExpectedObject {
            length: expected_size,
            sha256: sha,
            etag: None,
        };
        let mut archive_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_archive)
            .map_err(|_| cloud_io_error("无法创建云快照归档临时文件"))?;
        let readback_result = {
            let mut sink: &mut dyn Write = &mut archive_file;
            provider.readback_streaming(&location.archive_path, &expected, Some(&mut sink))
        };
        match readback_result {
            Ok(_) => {}
            Err(error) => {
                drop(archive_file);
                return Err(cloud_storage_error(error));
            }
        }
        archive_file
            .flush()
            .and_then(|_| archive_file.sync_all())
            .map_err(|_| cloud_io_error("无法把云快照归档完整写入本机缓存"))?;
        drop(archive_file);
        verify_package(
            &manifest_bytes,
            &temp_archive,
            &manifest_sha256,
            &SaveLimits::default(),
        )?;
        // Full isolated extraction checks path traversal, entry count, size limits and
        // every extracted file's SHA-256 against the manifest before the cache is adopted.
        let staged = stage_package(
            &manifest_bytes,
            &temp_archive,
            &manifest_sha256,
            &temp_extract,
            &SaveLimits::default(),
        )?;
        if staged.manifest.archive.sha256 != expected_sha || staged.archive_sha256 != expected_sha {
            return Err(api_error(
                "CLOUD_INTEGRITY_MISMATCH",
                "云快照解包校验摘要与清单不一致，已丢弃缓存",
                "RECHECK",
            ));
        }
        remove_dir_quiet(&temp_extract);
        Ok(())
    })();
    if let Err(error) = download_result {
        remove_dir_quiet(&temp_dir);
        return Err(error);
    }

    let old_dir = game_root.join(format!(".old-{}", uuid::Uuid::new_v4().simple()));
    let had_old = cache_dir.exists();
    if had_old {
        if fs::rename(&cache_dir, &old_dir).is_err() {
            remove_dir_quiet(&temp_dir);
            return Err(cloud_io_error(
                "无法替换旧的云快照缓存目录；旧缓存与游戏存档均未改动",
            ));
        }
    }
    if fs::rename(&temp_dir, &cache_dir).is_err() {
        if had_old {
            let _ = fs::rename(&old_dir, &cache_dir);
        }
        remove_dir_quiet(&temp_dir);
        return Err(cloud_io_error(
            "无法启用已校验的云快照缓存；游戏存档未被改动",
        ));
    }
    if had_old {
        remove_dir_quiet(&old_dir);
    }

    let verified_at = now_rfc3339();
    snapshot.manifest_sha256 = manifest_sha256.clone();
    snapshot.archive_sha256 = expected_sha.clone();
    // Record only after the full verified cache exists on disk.
    record_verified_cloud_snapshot(data_dir, &snapshot)?;
    Ok(VerifiedCloudSnapshot {
        binding_id: record.binding_id.clone(),
        game_id: game_id.to_owned(),
        snapshot_id: snapshot_id.to_owned(),
        manifest,
        manifest_bytes: fs::read(cache_dir.join("manifest.json"))
            .map_err(|_| cloud_io_error("无法读取已校验的云快照清单缓存"))?,
        manifest_sha256: snapshot.manifest_sha256,
        archive_path: cache_dir.join("save.zip"),
        archive_sha256: expected_sha,
        archive_size: expected_size,
        file_count: snapshot.file_count,
        total_bytes: snapshot.total_bytes,
        cache_dir,
        verified_at,
    })
}

/// OpenList/Quark can return HTTP 500 after accepting a write and expose the new object
/// only after a short visibility delay. The write MUST NOT be resent. Poll the original
/// path read-only until it either matches the frozen bytes or the bounded wait expires.
fn reconcile_lost_archive_write(
    provider: &mut AppWebDavProvider,
    paths: &crate::storage::ScopedSnapshotPaths,
    expected: &ExpectedObject,
) -> AppResult<PutOutcome> {
    let started = Instant::now();
    loop {
        match provider.readback_streaming(paths.archive(), expected, None) {
            Ok(readback) => {
                return Ok(PutOutcome::ConfirmedAfterLostResponse { readback });
            }
            Err(_) if started.elapsed() < Duration::from_secs(120) => {
                std::thread::sleep(Duration::from_secs(7));
            }
            Err(_) => {
                return Err(api_error(
                    "CLOUD_OUTCOME_UNKNOWN",
                    "上传响应丢失，且 120 秒内只读复查原路径仍未确认完整内容；没有重发上传，也没有删除本地文件",
                    "RECHECK_ORIGINAL_PATH",
                ))
            }
        }
    }
}

fn reconcile_lost_manifest_write(
    provider: &mut AppWebDavProvider,
    paths: &crate::storage::ScopedSnapshotPaths,
    manifest_bytes: &[u8],
) -> AppResult<PutOutcome> {
    let expected = ExpectedObject::from_bytes(manifest_bytes);
    // The immutable manifest is small and written with create-only semantics. If
    // OpenList returns its rate-limit error as HTTP 500, the original PUT may be
    // rejected (not merely delayed). Never resend the potentially large save.zip from
    // here; after confirming the manifest is still absent, retry only the same tiny
    // create-only manifest with slow backoff. A concurrent/late original write makes
    // the retry fail with 412, which is then satisfied by readback of identical bytes.
    const RETRY_WAITS_SECS: [u64; 5] = [3, 6, 12, 20, 30];
    for wait_secs in RETRY_WAITS_SECS {
        std::thread::sleep(Duration::from_secs(wait_secs));
        match provider.readback(paths.manifest(), &expected) {
            Ok(readback) => return Ok(PutOutcome::ConfirmedAfterLostResponse { readback }),
            Err(error) if error.kind() == StorageErrorKind::IntegrityMismatch => {
                return Err(cloud_storage_error(error));
            }
            Err(error)
                if error.code() == "OBJECT_NOT_FOUND"
                    || matches!(
                        error.kind(),
                        StorageErrorKind::Retryable
                            | StorageErrorKind::RateLimited
                            | StorageErrorKind::UnknownOutcome
                    ) => {}
            Err(error) => return Err(cloud_storage_error(error)),
        }
        match provider.put_in_prepared_directory(
            paths.manifest(),
            manifest_bytes,
            PutCondition::CreateOnly,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(error) if error.code() == "PUT_PRECONDITION_FAILED" => {
                let readback = provider
                    .readback(paths.manifest(), &expected)
                    .map_err(cloud_storage_error)?;
                return Ok(PutOutcome::AlreadyPresentVerified { readback });
            }
            Err(error)
                if matches!(
                    error.kind(),
                    StorageErrorKind::Retryable
                        | StorageErrorKind::RateLimited
                        | StorageErrorKind::UnknownOutcome
                ) => {}
            Err(error) => return Err(cloud_storage_error(error)),
        }
    }
    Err(api_error(
        "CLOUD_OUTCOME_UNKNOWN",
        "快照清单写入被限流或响应异常，已退避核对并仅重试清单 5 次仍未确认；没有重发 save.zip，本地存档未改动",
        "RECHECK_ORIGINAL_PATH",
    ))
}

fn put_manifest_create_only(
    provider: &mut AppWebDavProvider,
    paths: &crate::storage::ScopedSnapshotPaths,
    manifest_bytes: &[u8],
) -> AppResult<PutOutcome> {
    let expected = ExpectedObject::from_bytes(manifest_bytes);
    match provider.put_in_prepared_directory(
        paths.manifest(),
        manifest_bytes,
        PutCondition::CreateOnly,
    ) {
        Ok(outcome) => Ok(outcome),
        Err(error) if error.code() == "PUT_PRECONDITION_FAILED" => {
            let readback = provider
                .readback(paths.manifest(), &expected)
                .map_err(cloud_storage_error)?;
            Ok(PutOutcome::AlreadyPresentVerified { readback })
        }
        Err(error)
            if matches!(
                error.kind(),
                StorageErrorKind::UnknownOutcome
                    | StorageErrorKind::Retryable
                    | StorageErrorKind::RateLimited
            ) =>
        {
            reconcile_lost_manifest_write(provider, paths, manifest_bytes)
        }
        Err(error) => Err(cloud_storage_error(error)),
    }
}

/// Crash/restart recovery for an interrupted CLOUD_BACKUP_UPLOAD: do a full readback
/// of the already-uploaded archive first, and if it is identical to the frozen manifest,
/// ensure only the small create-only manifest exists. This never re-sends save.zip.
pub fn ensure_interrupted_cloud_manifest(
    data_dir: &Path,
    binding_id: Option<&str>,
    manifest_bytes: &[u8],
) -> AppResult<()> {
    let record = require_operational_binding(data_dir, binding_id)?;
    let config = config_for_record(&record)?;
    let manifest = parse_manifest(manifest_bytes, &SaveLimits::default())?;
    safe_id(&manifest.game_id, "gameId")?;
    safe_id(&manifest.snapshot_id, "snapshotId")?;
    if manifest.archive.path != "save.zip" {
        return Err(api_error(
            "CLOUD_MANIFEST_INVALID",
            "待恢复上传的清单 archive.path 不是 save.zip，拒绝补写清单",
            "REPLAN",
        ));
    }
    let layout = SnapshotLayout::readable(
        &manifest.game_id,
        &manifest.snapshot_id,
        &manifest.game_name,
        &manifest.created_at,
    )
    .map_err(cloud_storage_error)?;
    let paths = config
        .scope()
        .snapshot_paths(&layout)
        .map_err(cloud_storage_error)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    let expected_sha = Sha256Hex::parse(&manifest.archive.sha256).map_err(cloud_storage_error)?;
    let expected = ExpectedObject {
        length: manifest.archive.size,
        sha256: expected_sha,
        etag: None,
    };
    match provider.readback_streaming(paths.archive(), &expected, None) {
        Ok(_) => {}
        Err(error) if error.code() == "OBJECT_NOT_FOUND" => {
            return Err(api_error(
                "CLOUD_ARCHIVE_NOT_CONFIRMED",
                "中断的云备份任务在云端尚未确认 save.zip 已完整上传；不会重发大文件上传，请重新预检上传",
                "REPLAN",
            ))
        }
        Err(error) => return Err(cloud_storage_error(error)),
    }
    let _ = put_manifest_create_only(&mut provider, &paths, manifest_bytes)?;
    Ok(())
}

/// Verify a snapshot just published by CLOUD_BACKUP using the exact readable directory
/// derived from its frozen manifest. Unlike `download_cloud_snapshot_to_cache`, this does
/// not enumerate `/games` and `/games/.../snapshots` again immediately after the upload.
/// It still opens a fresh provider, rejects manifest bytes differing from the frozen
/// manifest, downloads the archive in full, checks its SHA-256 and extracts every file in
/// isolation before recording the verified cache/index entry. HTTP 500 "限流" on reads is
/// retried with slow outer backoff; a successful first attempt adds no waiting.
pub fn verify_newly_uploaded_cloud_snapshot(
    data_dir: &Path,
    binding_id: Option<&str>,
    manifest_bytes: &[u8],
) -> AppResult<VerifiedCloudSnapshot> {
    const TRANSIENT_READ_WAITS_SECS: [u64; 5] = [2, 5, 10, 20, 30];
    let mut wait_index = 0usize;
    loop {
        match verify_newly_uploaded_cloud_snapshot_once(data_dir, binding_id, manifest_bytes) {
            Ok(verified) => return Ok(verified),
            Err(error)
                if wait_index < TRANSIENT_READ_WAITS_SECS.len()
                    && matches!(
                        error.code.as_str(),
                        "CLOUD_UNREACHABLE" | "CLOUD_RATE_LIMITED" | "CLOUD_OUTCOME_UNKNOWN"
                    ) =>
            {
                std::thread::sleep(Duration::from_secs(TRANSIENT_READ_WAITS_SECS[wait_index]));
                wait_index += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

fn verify_newly_uploaded_cloud_snapshot_once(
    data_dir: &Path,
    binding_id: Option<&str>,
    manifest_bytes: &[u8],
) -> AppResult<VerifiedCloudSnapshot> {
    let record = require_operational_binding(data_dir, binding_id)?;
    let config = config_for_record(&record)?;
    let manifest = parse_manifest(manifest_bytes, &SaveLimits::default())?;
    safe_id(&manifest.game_id, "gameId")?;
    safe_id(&manifest.snapshot_id, "snapshotId")?;
    if manifest.archive.path != SNAPSHOT_ARCHIVE_FILE {
        return Err(api_error(
            "CLOUD_MANIFEST_INVALID",
            "待校验的云备份清单 archive.path 不是 save.zip，拒绝校验",
            "REPLAN",
        ));
    }
    let total_bytes = manifest.total_bytes().ok_or_else(|| {
        api_error(
            "CLOUD_MANIFEST_INVALID",
            "云端清单的展开总字节数溢出，拒绝该校验",
            "REPLAN",
        )
    })?;
    let layout = SnapshotLayout::readable(
        &manifest.game_id,
        &manifest.snapshot_id,
        &manifest.game_name,
        &manifest.created_at,
    )
    .map_err(cloud_storage_error)?;
    let location = snapshot_directory_paths(
        &config,
        layout.game_directory(),
        layout.snapshot_directory(),
    )?;
    let manifest_sha256 = sha256_bytes(manifest_bytes);
    let snapshot = CloudSnapshotInfo {
        snapshot_id: manifest.snapshot_id.clone(),
        game_id: manifest.game_id.clone(),
        game_name: manifest.game_name.clone(),
        parent_id: manifest.parent_id.clone(),
        created_at: manifest.created_at.clone(),
        file_count: manifest.file_count(),
        total_bytes,
        archive_size: manifest.archive.size,
        manifest_sha256: manifest_sha256.clone(),
        archive_sha256: manifest.archive.sha256.clone(),
        binding_id: record.binding_id.clone(),
        source: CloudSnapshotSource::Cloud,
    };
    let verified_game_id = manifest.game_id.clone();
    let verified_snapshot_id = manifest.snapshot_id.clone();
    match download_cloud_snapshot_from_initial(
        data_dir,
        &record,
        &verified_game_id,
        &verified_snapshot_id,
        snapshot,
        manifest,
        location,
        manifest_sha256,
    ) {
        Ok(verified) => Ok(verified),
        Err(error) if error.code == "CLOUD_OBJECT_NOT_FOUND" => Err(cloud_snapshot_not_found()),
        Err(error) => Err(error),
    }
}

/// Stream a locally frozen snapshot package to the bound cloud account. This performs the
/// archive-then-manifest publish with create-only conditions and streamed archive upload;
/// when OpenList loses a write response (observed as HTTP 500 after upload), it polls the
/// original path read-only for up to 120 seconds and never sends a second PUT. It does not
/// delete local files or claim response acknowledgement equals independent verification;
/// the caller must use `download_cloud_snapshot_to_cache` with a fresh provider for that.
pub fn upload_snapshot_package(
    data_dir: &Path,
    binding_id: Option<&str>,
    archive_path: &Path,
    manifest_bytes: &[u8],
) -> AppResult<CloudPublishedSnapshot> {
    let record = require_operational_binding(data_dir, binding_id)?;
    let config = config_for_record(&record)?;
    let manifest = parse_manifest(manifest_bytes, &SaveLimits::default())?;
    safe_id(&manifest.game_id, "gameId")?;
    safe_id(&manifest.snapshot_id, "snapshotId")?;
    if manifest.archive.path != "save.zip" {
        return Err(api_error(
            "CLOUD_MANIFEST_INVALID",
            "待上传清单的 archive.path 不是 save.zip，拒绝上传",
            "REPACK_SNAPSHOT",
        ));
    }
    let metadata = fs::metadata(archive_path)
        .map_err(|_| cloud_io_error("找不到待上传的本地快照归档 save.zip"))?;
    if !metadata.is_file() || metadata.len() != manifest.archive.size {
        return Err(api_error(
            "CLOUD_UPLOAD_INPUT_MISMATCH",
            "本地 save.zip 长度与冻结清单不一致，未上传任何对象",
            "REPACK_SNAPSHOT",
        ));
    }
    let actual_sha = sha256_file(archive_path)?;
    if actual_sha != manifest.archive.sha256 {
        return Err(api_error(
            "CLOUD_UPLOAD_INPUT_MISMATCH",
            "本地 save.zip SHA-256 与冻结清单不一致，未上传任何对象",
            "REPACK_SNAPSHOT",
        ));
    }
    // 新上传始终写入可读目录（游戏名__gameId / 时间__snapshotId）；旧目录不迁移、
    // 不改名，后续发现会按 manifest 的稳定 gameId 把新旧目录归为同一游戏。
    let layout = SnapshotLayout::readable(
        &manifest.game_id,
        &manifest.snapshot_id,
        &manifest.game_name,
        &manifest.created_at,
    )
    .map_err(cloud_storage_error)?;
    let paths = config
        .scope()
        .snapshot_paths(&layout)
        .map_err(cloud_storage_error)?;
    let snapshot_dir = config
        .scope()
        .resolve_readable(layout.directory_relative().as_str())
        .map_err(cloud_storage_error)?;
    let mut provider = provider_for_record(data_dir, &record)?;
    provider
        .ensure_directory_for_upload(&snapshot_dir)
        .map_err(cloud_storage_error)?;
    // Quark's connector can rate-limit a write immediately after a burst of MKCOL /
    // visibility probes. A short pause keeps the first archive PUT well-spaced.
    std::thread::sleep(Duration::from_secs(2));
    let expected_sha = Sha256Hex::parse(&manifest.archive.sha256).map_err(cloud_storage_error)?;
    let expected = ExpectedObject {
        length: manifest.archive.size,
        sha256: expected_sha,
        etag: None,
    };
    let archive_file =
        fs::File::open(archive_path).map_err(|_| cloud_io_error("无法打开待上传的本地快照归档"))?;
    let archive_outcome = match provider.put_streaming_in_prepared_directory(
        paths.archive(),
        Box::new(archive_file),
        &expected,
        PutCondition::CreateOnly,
    ) {
        Ok(outcome) => outcome,
        Err(error) if error.code() == "PUT_PRECONDITION_FAILED" => {
            let readback = provider
                .readback_streaming(paths.archive(), &expected, None)
                .map_err(cloud_storage_error)?;
            PutOutcome::AlreadyPresentVerified { readback }
        }
        Err(error) if error.kind() == StorageErrorKind::UnknownOutcome => {
            reconcile_lost_archive_write(&mut provider, &paths, &expected)?
        }
        Err(error) => return Err(cloud_storage_error(error)),
    };
    // Do not add a fixed delay on the normal success path: the manifest is tiny and
    // protected by create-only retry/reconciliation below, so a fast connection is not
    // artificially slowed down just to avoid Quark's rate limiter.
    let manifest_outcome = put_manifest_create_only(&mut provider, &paths, manifest_bytes)?;
    let outcomes = PublishedSnapshot::from_outcomes(archive_outcome, manifest_outcome);
    let manifest_sha256 = sha256_bytes(manifest_bytes);
    let total_bytes = manifest.total_bytes().unwrap_or(0);
    let snapshot = CloudSnapshotInfo {
        snapshot_id: manifest.snapshot_id.clone(),
        game_id: manifest.game_id.clone(),
        game_name: manifest.game_name.clone(),
        parent_id: manifest.parent_id.clone(),
        created_at: manifest.created_at.clone(),
        file_count: manifest.file_count(),
        total_bytes,
        archive_size: manifest.archive.size,
        manifest_sha256,
        archive_sha256: manifest.archive.sha256.clone(),
        binding_id: record.binding_id.clone(),
        source: CloudSnapshotSource::Cloud,
    };
    Ok(CloudPublishedSnapshot {
        binding_id: record.binding_id,
        snapshot,
        outcomes,
    })
}

/// 供启动状态展示的、与绑定视图无关的小工具（不是实时检查）。
pub fn storage_provider_display() -> &'static str {
    STORAGE_PROVIDER_DISPLAY
}
