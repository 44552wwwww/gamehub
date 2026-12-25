//! 应用内云存储操作：连接/探针，以及（后续）发现、下载、上传。
//!
//! 所有网络访问都经由 `LoopbackHttpTransport`（只回环、无重定向、无代理、无 TLS），
//! 密码只在发送请求时通过 `DpapiCredentialSource` 解密并以 Basic 头使用；不进入
//! 配置、日志、错误文本或任何返回结构。

use std::fs;
use std::path::Path;

use super::bindings::{
    credential_path, credentials_dir, load_bindings, now_rfc3339, remove_binding_index,
    resolve_binding, save_bindings, validate_binding_record, StorageBindingRecord,
    StorageBindingsFile,
};
use super::types::{
    CheckStorageInput, ConnectStorageInput, DisconnectStorageInput, DisconnectStorageResult,
    SeedStorageBindingInput, StorageBindingView, BINDING_PROVIDER_ID, STORAGE_PROVIDER_DISPLAY,
};
use crate::error::{ApiError, AppResult};
use crate::storage::{
    read_protected_password_hex_file, unprotect_password_hex, validate_password,
    write_protected_password_file, write_protected_password_hex_file, CredentialError,
    DpapiCredentialSource, LoopbackHttpTransport, QuarkWebDavConfig, StorageError,
    StorageErrorKind, WebDavProvider,
};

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
    let config = QuarkWebDavConfig::with_base_url(base_url, test_prefix, username).map_err(|error| {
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
            "无法连接本机 WebDAV 服务或读取超时；请确认 OpenList 已启动且回环地址可访问",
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

fn find_existing_binding(file: &StorageBindingsFile, prepared: &NormalizedBinding) -> Option<usize> {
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
    credentials_dir(data_dir).join(format!(
        ".pending-{}.dpapi",
        uuid::Uuid::new_v4().simple()
    ))
}

/// 连接网盘：校验输入 → DPAPI 加密到临时凭据文件 → 只读 PROPFIND 探针 → 成功后
/// 才保存绑定并设为 active。探针失败时删除临时密文，不把未验证绑定写成 connected。
pub fn connect_storage(data_dir: &Path, input: ConnectStorageInput) -> AppResult<StorageBindingView> {
    let prepared = normalize_connect(
        &input.base_url,
        &input.test_prefix,
        &input.username,
        input.label.as_deref(),
    )?;
    validate_password(&input.password).map_err(credential_error_to_api)?;
    let pending = pending_credential_path(data_dir);
    write_protected_password_file(&pending, &input.password)
        .map_err(credential_error_to_api)?;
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

/// 供启动状态展示的、与绑定视图无关的小工具（不是实时检查）。
pub fn storage_provider_display() -> &'static str {
    STORAGE_PROVIDER_DISPLAY
}
