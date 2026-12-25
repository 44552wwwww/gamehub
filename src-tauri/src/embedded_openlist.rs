//! Bundled OpenList sidecar used only as a localhost connector.
//!
//! The installer ships the unmodified OpenList binary (AGPL-3.0; see
//! `src-tauri/openlist/LICENSE` and `THIRD_PARTY_NOTICES.md`). On first use GameHub
//! creates an isolated OpenList data directory, chooses a loopback port, initializes
//! a generated admin account, and opens OpenList's own web UI. The user performs the
//! Quark authorization there; GameHub never reads browser cookies or a Quark token.
//!
//! After the user has added a working OpenList storage, `finish_embedded_openlist`
//! creates a dedicated scoped WebDAV user + `GameHub/runs` folder inside that storage,
//! sets native-proxy WebDAV mode and immediate directory visibility, then calls the
//! existing verified `cloud::connect_storage` (DPAPI-protected binding). Generated
//! admin and WebDAV passwords are never written in plaintext to state/logs/returned
//! install artifacts; the admin password is stored only as a DPAPI ciphertext file
//! and returned once to GameHub's own settings UI so the user can log into OpenList.

use crate::cloud::{self, ConnectStorageInput};
use crate::error::{ApiError, AppResult};
use crate::storage::{read_protected_password_file, write_protected_password_file};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static CHILD: OnceLock<Mutex<Option<Child>>> = OnceLock::new();

fn child_slot() -> &'static Mutex<Option<Child>> {
    CHILD.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedOpenListInfo {
    /// `RUNNING` (awaiting the user's OpenList storage setup) or `CONNECTED`.
    pub phase: String,
    pub port: u16,
    pub base_url: String,
    /// OpenList's own web UI, opened externally by the user's default browser.
    pub ui_url: String,
    pub admin_username: String,
    /// Generated local-only admin password for the embedded OpenList web UI.
    pub admin_password: String,
    pub binding_id: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConnectorState {
    port: u16,
    admin_username: String,
}

fn api_error(code: &str, message: impl Into<String>, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

fn connector_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("embedded-openlist")
}
fn state_path(data_dir: &Path) -> PathBuf {
    connector_dir(data_dir).join("connector.json")
}
fn password_path(data_dir: &Path) -> PathBuf {
    connector_dir(data_dir).join("admin.password.dpapi")
}
fn log_path(data_dir: &Path) -> PathBuf {
    connector_dir(data_dir).join("log.log")
}

fn load_state(data_dir: &Path) -> Option<ConnectorState> {
    let bytes = fs::read(state_path(data_dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_state(data_dir: &Path, state: &ConnectorState) -> AppResult<()> {
    let text = serde_json::to_vec_pretty(state).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_STATE_FAILED",
            "无法保存内置连接器状态",
            "RETRY",
        )
    })?;
    let path = state_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_STATE_FAILED",
            "无法写入内置连接器状态文件",
            "RETRY",
        )
    })?;
    fs::rename(&tmp, &path).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_STATE_FAILED",
            "无法替换内置连接器状态文件",
            "RETRY",
        )
    })?;
    Ok(())
}

fn free_loopback_port() -> AppResult<u16> {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|_| {
            api_error(
                "EMBEDDED_OPENLIST_PORT_FAILED",
                "无法为内置 OpenList 选择本机回环端口",
                "RETRY",
            )
        })
}

fn ensure_config(data_dir: &Path, port: u16) -> AppResult<()> {
    let config_path = connector_dir(data_dir).join("config.json");
    let temp_dir = connector_dir(data_dir).join("temp");
    fs::create_dir_all(&temp_dir).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_CONFIG_FAILED",
            "无法创建内置 OpenList 临时目录",
            "RETRY",
        )
    })?;
    let mut config = if config_path.exists() {
        let bytes = fs::read(&config_path).map_err(|_| {
            api_error(
                "EMBEDDED_OPENLIST_CONFIG_FAILED",
                "无法读取内置 OpenList 配置",
                "RETRY",
            )
        })?;
        serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    if !config.is_object() {
        config = json!({});
    }
    config["scheme"] = json!({
        "address": "127.0.0.1",
        "http_port": port,
        "https_port": -1,
        "force_https": false,
        "enable_h2c": false,
        "enable_h3": false
    });
    config["temp_dir"] = json!(temp_dir.to_string_lossy());
    if config.get("database").is_none() {
        config["database"] = json!({"type": "sqlite3", "db_file": "data.db", "table_prefix": "x_"});
    }
    if config.get("log").is_none() {
        config["log"] = json!({"enable": true, "name": "log.log"});
    }
    let bytes = serde_json::to_vec_pretty(&config).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_CONFIG_FAILED",
            "无法生成内置 OpenList 配置",
            "RETRY",
        )
    })?;
    fs::write(&config_path, bytes).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_CONFIG_FAILED",
            "无法写入内置 OpenList 配置",
            "RETRY",
        )
    })
}

fn http_client() -> AppResult<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| {
            api_error(
                "EMBEDDED_OPENLIST_HTTP_FAILED",
                "无法创建本机 OpenList HTTP 客户端",
                "RETRY",
            )
        })
}

fn loopback_url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

fn openlist_envelope(response: reqwest::blocking::Response) -> AppResult<Value> {
    let status = response.status();
    let status_code = status.as_u16();
    let value: Value = response.json().unwrap_or(Value::Null);
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .unwrap_or(i64::from(status_code));
    if status.is_success() && code == 200 {
        Ok(value.get("data").cloned().unwrap_or(Value::Null))
    } else {
        // Deliberately do not include arbitrary server strings: storage rows returned
        // by OpenList can contain private connector tokens. The numeric status is safe.
        Err(api_error(
            "EMBEDDED_OPENLIST_API_FAILED",
            format!("OpenList 本机接口暂时返回错误（状态 {code}）；请重试，若仍失败请查看内置连接器日志"),
            "RETRY",
        ))
    }
}

fn health(client: &reqwest::blocking::Client, port: u16) -> bool {
    match client
        .get(loopback_url(port, "/api/public/init_status"))
        .send()
    {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    }
}

fn wait_health(client: &reqwest::blocking::Client, port: u16, timeout: Duration) -> bool {
    let started = Instant::now();
    loop {
        if health(client, port) {
            return true;
        }
        if started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Stop the sidecar owned by this process. Called on GameHub exit. Safe to call when
/// no child was started. Any OpenList state files remain in the app data directory.
pub fn stop_managed() {
    if let Ok(mut guard) = child_slot().lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_sidecar(data_dir: &Path, exe_path: &Path, port: u16) -> AppResult<()> {
    let mut command = Command::new(exe_path);
    command
        .arg("--data")
        .arg(connector_dir(data_dir))
        .arg("server")
        .current_dir(connector_dir(data_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let child = command.spawn().map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_START_FAILED",
            "无法启动安装包内置的 OpenList；请确认安装完整并重试",
            "RETRY",
        )
    })?;
    let mut guard = child_slot().lock().map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_STATE_FAILED",
            "内置连接器进程状态异常",
            "RESTART_APP",
        )
    })?;
    if let Some(mut previous) = guard.take() {
        let _ = previous.kill();
        let _ = previous.wait();
    }
    *guard = Some(child);
    // The config was written before spawn; this only documents the chosen loopback port.
    let _ = port;
    Ok(())
}

fn ensure_started(
    data_dir: &Path,
    exe_path: &Path,
) -> AppResult<(ConnectorState, String, reqwest::blocking::Client)> {
    if !exe_path.is_file() {
        return Err(api_error(
            "EMBEDDED_OPENLIST_NOT_BUNDLED",
            "当前安装包没有找到内置 OpenList 可执行文件，请安装完整的内置版安装包或使用手动连接",
            "REINSTALL",
        ));
    }
    fs::create_dir_all(connector_dir(data_dir)).map_err(|_| {
        api_error(
            "EMBEDDED_OPENLIST_CONFIG_FAILED",
            "无法创建内置 OpenList 数据目录",
            "RETRY",
        )
    })?;
    let client = http_client()?;
    let mut state = load_state(data_dir);
    if let Some(existing) = &state {
        if health(&client, existing.port) {
            let password = read_protected_password_file(&password_path(data_dir))
                .map_err(|_| {
                    api_error(
                        "EMBEDDED_OPENLIST_ADMIN_UNRECOVERABLE",
                        "内置 OpenList 正在运行，但本机管理员密文无法解密；请使用手动连接或重置内置连接器",
                        "OPEN_SETTINGS",
                    )
                })?
                .expose()
                .to_owned();
            return Ok((existing.clone(), password, client));
        }
    }
    if state.is_none() {
        state = Some(ConnectorState {
            port: free_loopback_port()?,
            admin_username: "admin".to_owned(),
        });
    }
    let mut state = state.expect("state set above");
    if TcpListener::bind(("127.0.0.1", state.port)).is_err() {
        state.port = free_loopback_port()?;
    }
    save_state(data_dir, &state)?;
    ensure_config(data_dir, state.port)?;

    // Only create the admin credential when no encrypted credential exists yet.
    let admin_password = if password_path(data_dir).exists() {
        read_protected_password_file(&password_path(data_dir))
            .map_err(|_| {
                api_error(
                    "EMBEDDED_OPENLIST_ADMIN_UNRECOVERABLE",
                    "内置 OpenList 管理员密文无法解密；请使用手动连接或以新的应用数据目录重试",
                    "OPEN_SETTINGS",
                )
            })?
            .expose()
            .to_owned()
    } else {
        let generated = format!(
            "Gh-{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        write_protected_password_file(&password_path(data_dir), &generated).map_err(|_| {
            api_error(
                "EMBEDDED_OPENLIST_ADMIN_SAVE_FAILED",
                "无法用 Windows DPAPI 保存内置 OpenList 管理员密码",
                "RETRY",
            )
        })?;
        generated
    };

    spawn_sidecar(data_dir, exe_path, state.port)?;
    if !wait_health(&client, state.port, Duration::from_secs(20)) {
        stop_managed();
        return Err(api_error(
            "EMBEDDED_OPENLIST_START_TIMEOUT",
            format!(
                "内置 OpenList 未能在 20 秒内就绪；本机回环端口 {} 可能被占用。请重试或使用手动连接。日志：{}",
                state.port,
                log_path(data_dir).display()
            ),
            "RETRY",
        ));
    }

    // OpenList v4.2.7+ no longer auto-creates an admin account. Initialize it with a
    // generated password through the same public setup endpoint used by its wizard.
    let init_status = openlist_envelope(
        client
            .get(loopback_url(state.port, "/api/public/init_status"))
            .send()
            .map_err(|_| {
                api_error(
                    "EMBEDDED_OPENLIST_HTTP_FAILED",
                    "无法读取内置 OpenList 初始化状态",
                    "RETRY",
                )
            })?,
    )?;
    let initialized = init_status
        .get("initialized")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !initialized {
        let setup = json!({
            "username": state.admin_username,
            "password": admin_password,
            "site_title": "GameHub 内置 OpenList"
        });
        let _ = openlist_envelope(
            client
                .post(loopback_url(state.port, "/api/public/init/setup"))
                .json(&setup)
                .send()
                .map_err(|_| {
                    api_error(
                        "EMBEDDED_OPENLIST_HTTP_FAILED",
                        "无法初始化内置 OpenList 管理员",
                        "RETRY",
                    )
                })?,
        )?;
    }
    Ok((state, admin_password, client))
}

fn info_for(
    data_dir: &Path,
    state: &ConnectorState,
    admin_password: String,
    phase: &str,
    binding_id: Option<String>,
    message: impl Into<String>,
) -> EmbeddedOpenListInfo {
    let _ = data_dir;
    let port = state.port;
    EmbeddedOpenListInfo {
        phase: phase.to_owned(),
        port,
        base_url: loopback_url(port, "/dav"),
        ui_url: loopback_url(port, "/"),
        admin_username: state.admin_username.clone(),
        admin_password,
        binding_id,
        message: message.into(),
    }
}

/// Start (or reuse) the embedded OpenList server and initialize its generated admin
/// account if needed. Does not create or read any cloud storage itself.
pub fn start_embedded(data_dir: &Path, exe_path: &Path) -> AppResult<EmbeddedOpenListInfo> {
    let (state, password, _client) = ensure_started(data_dir, exe_path)?;
    Ok(info_for(
        data_dir,
        &state,
        password,
        "RUNNING",
        None,
        "内置 OpenList 已启动。请在打开的 OpenList 页面中登录并添加/启用一个正常的夸克存储（驱动按你已有的授权方式选择），保存后回到 GameHub 点击“我已完成，自动连接”。",
    ))
}

fn add_token_header(
    builder: reqwest::blocking::RequestBuilder,
    token: &str,
) -> reqwest::blocking::RequestBuilder {
    // OpenList returns a complete JWT which its admin middleware expects in the raw
    // Authorization header; do not add a "Bearer " prefix.
    builder.header("Authorization", token)
}

fn login_token(
    client: &reqwest::blocking::Client,
    port: u16,
    username: &str,
    password: &str,
) -> AppResult<String> {
    let body = json!({"username": username, "password": password});
    let mut last_error = None;
    for attempt in 0..12 {
        match client
            .post(loopback_url(port, "/api/auth/login"))
            .json(&body)
            .send()
        {
            Ok(response) => match openlist_envelope(response) {
                Ok(data) => {
                    if let Some(token) = data.get("token").and_then(Value::as_str) {
                        return Ok(token.to_owned());
                    }
                    last_error = Some(api_error(
                        "EMBEDDED_OPENLIST_LOGIN_FAILED",
                        "内置 OpenList 登录没有返回管理令牌",
                        "RETRY",
                    ));
                }
                Err(error) => last_error = Some(error),
            },
            Err(_) => {
                last_error = Some(api_error(
                    "EMBEDDED_OPENLIST_HTTP_FAILED",
                    "无法登录本机内置 OpenList",
                    "RETRY",
                ))
            }
        }
        if attempt < 11 {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    Err(last_error.unwrap_or_else(|| {
        api_error(
            "EMBEDDED_OPENLIST_LOGIN_FAILED",
            "无法登录本机内置 OpenList",
            "RETRY",
        )
    }))
}

fn openlist_path_join(mount_path: &str, suffix: &str) -> String {
    let mount = mount_path.trim().trim_end_matches('/');
    let suffix = suffix.trim_matches('/');
    if mount.is_empty() || mount == "/" {
        format!("/{suffix}")
    } else {
        format!("{mount}/{suffix}")
    }
}

fn mkdir_ignore_existing(client: &reqwest::blocking::Client, port: u16, token: &str, path: &str) {
    let _ = client
        .post(loopback_url(port, "/api/fs/mkdir"))
        .header("Authorization", token)
        .json(&json!({"path": path}))
        .send();
}

/// After the user has added a working storage in the embedded OpenList UI, automatically
/// prepare a scoped WebDAV user/folder and create a verified GameHub cloud binding.
pub fn finish_embedded(data_dir: &Path, exe_path: &Path) -> AppResult<EmbeddedOpenListInfo> {
    let (state, admin_password, client) = ensure_started(data_dir, exe_path)?;
    let token = login_token(&client, state.port, &state.admin_username, &admin_password)?;
    let storages_value = openlist_envelope(
        add_token_header(
            client.get(loopback_url(state.port, "/api/admin/storage/list")),
            &token,
        )
        .send()
        .map_err(|_| {
            api_error(
                "EMBEDDED_OPENLIST_HTTP_FAILED",
                "无法读取内置 OpenList 的存储列表",
                "RETRY",
            )
        })?,
    )?;
    let storages = storages_value
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let working: Vec<&Value> = storages
        .iter()
        .filter(|storage| {
            storage.get("status").and_then(Value::as_str) == Some("work")
                && !storage
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
        })
        .collect();
    if working.is_empty() {
        return Err(api_error(
            "EMBEDDED_OPENLIST_STORAGE_MISSING",
            "内置 OpenList 里还没有状态“正常”的网盘存储。请先在打开的 OpenList 页面里添加并启用你的夸克存储（授权由你本人在 OpenList 页面完成），保存后再点“我已完成，自动连接”。",
            "OPEN_OPENLIST_UI",
        ));
    }
    // Prefer a Quark driver when several storages exist; otherwise use the first normal one.
    let chosen = working
        .iter()
        .find(|storage| {
            storage
                .get("driver")
                .and_then(Value::as_str)
                .is_some_and(|driver| driver.to_ascii_lowercase().starts_with("quark"))
        })
        .copied()
        .unwrap_or(working[0]);
    let mount_path = chosen
        .get("mount_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if mount_path.is_empty() || !mount_path.starts_with('/') {
        return Err(api_error(
            "EMBEDDED_OPENLIST_STORAGE_INVALID",
            "选中的 OpenList 存储挂载路径无效，无法自动建立 GameHub 专用目录",
            "OPEN_OPENLIST_UI",
        ));
    }
    let storage_id = chosen.get("id").and_then(Value::as_i64).unwrap_or(0);
    if storage_id <= 0 {
        return Err(api_error(
            "EMBEDDED_OPENLIST_STORAGE_INVALID",
            "选中的 OpenList 存储缺少有效 ID，无法自动配置",
            "OPEN_OPENLIST_UI",
        ));
    }

    // New storage rows may default to a redirect WebDAV policy and 30 minute directory
    // cache. Both make the verified GameHub flow fail safely. Set the tested settings
    // through OpenList's own admin API. The payload is never logged or returned.
    let mut updated = chosen.clone();
    if let Some(object) = updated.as_object_mut() {
        object.insert("cache_expiration".into(), json!(0));
        object.insert("webdav_policy".into(), json!("native_proxy"));
        object.insert("web_proxy".into(), json!(false));
    }
    let _ = openlist_envelope(
        client
            .post(loopback_url(state.port, "/api/admin/storage/update"))
            .header("Authorization", &token)
            .json(&updated)
            .send()
            .map_err(|_| {
                api_error(
                    "EMBEDDED_OPENLIST_HTTP_FAILED",
                    "无法配置内置 OpenList 存储的 WebDAV 策略",
                    "RETRY",
                )
            })?,
    )?;

    let base_path = openlist_path_join(&mount_path, "GameHub");
    let prefix_path = openlist_path_join(&base_path, "runs");
    // Idempotent directory creation; an already-present directory may return a business
    // error, which the subsequent scoped WebDAV probe verifies for real.
    mkdir_ignore_existing(&client, state.port, &token, &base_path);
    mkdir_ignore_existing(&client, state.port, &token, &prefix_path);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let webdav_username = format!("gamehub-{}", &suffix[..12]);
    let webdav_password = format!(
        "Gh-{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let user_body = json!({
        "id": 0,
        "username": webdav_username,
        "password": webdav_password,
        "base_path": base_path,
        "role": 0,
        "permission": 904,
        "disabled": false,
        "sso_id": "",
        "otp_secret": ""
    });
    let _ = openlist_envelope(
        client
            .post(loopback_url(state.port, "/api/admin/user/create"))
            .header("Authorization", &token)
            .json(&user_body)
            .send()
            .map_err(|_| {
                api_error(
                    "EMBEDDED_OPENLIST_HTTP_FAILED",
                    "无法创建内置 OpenList 的专用 WebDAV 用户",
                    "RETRY",
                )
            })?,
    )?;

    // Reuse the already-verified connect + DPAPI storage path. It runs a real PROPFIND
    // against the loopback /dav endpoint with the scoped user before marking CONNECTED.
    let view = cloud::connect_storage(
        data_dir,
        ConnectStorageInput {
            base_url: loopback_url(state.port, "/dav"),
            test_prefix: "runs".to_owned(),
            username: webdav_username,
            password: webdav_password,
            label: Some("内置 OpenList · 夸克".to_owned()),
        },
    )?;
    Ok(info_for(
        data_dir,
        &state,
        admin_password,
        "CONNECTED",
        Some(view.binding_id),
        "已自动创建 GameHub 专用 WebDAV 用户和目录，并通过真实回环连接检查。现在可以在游戏存档页上传并释放或从云端恢复。",
    ))
}

/// Open the local OpenList UI in the user's default browser. The URL is built solely
/// from numeric loopback port state; no user-supplied string reaches the shell.
pub fn open_ui(data_dir: &Path, exe_path: &Path) -> AppResult<EmbeddedOpenListInfo> {
    let info = start_embedded(data_dir, exe_path)?;
    #[cfg(windows)]
    {
        let _ = Command::new("rundll32.exe")
            .arg("url.dll,FileProtocolHandler")
            .arg(&info.ui_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::openlist_path_join;

    #[test]
    fn openlist_virtual_paths_are_joined_under_the_chosen_mount() {
        assert_eq!(
            openlist_path_join("/quark-open", "GameHub"),
            "/quark-open/GameHub"
        );
        assert_eq!(
            openlist_path_join("/quark-open/", "/GameHub/runs/"),
            "/quark-open/GameHub/runs"
        );
        assert_eq!(openlist_path_join("/", "GameHub/runs"), "/GameHub/runs");
    }
}
