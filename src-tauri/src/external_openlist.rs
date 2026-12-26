use serde::Deserialize;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalOpenListConfig {
    exe_path: String,
    data_dir: String,
    #[serde(default = "default_address")]
    address: String,
}

fn default_address() -> String {
    "127.0.0.1:5244".to_owned()
}

fn listening(address: &str) -> bool {
    let Ok(addr) = address.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Optional external OpenList launcher. A machine-local config in GameHub's storage dir
/// points to the user's existing OpenList installation/data directory. If the configured
/// loopback port is not open, GameHub starts that same OpenList process (without replacing
/// the bundled connector or touching its data). No config = no behavior.
pub fn ensure_started(gamehub_data_dir: &Path) {
    let config_path: PathBuf = gamehub_data_dir
        .join("storage")
        .join("external-openlist.json");
    let Ok(text) = fs::read_to_string(&config_path) else {
        return;
    };
    let Ok(config) = serde_json::from_str::<ExternalOpenListConfig>(&text) else {
        return;
    };
    if listening(&config.address) {
        return;
    }
    if !Path::new(&config.exe_path).is_file() || !Path::new(&config.data_dir).is_dir() {
        return;
    }
    let work_dir = Path::new(&config.data_dir)
        .parent()
        .unwrap_or_else(|| Path::new(&config.data_dir));
    let mut command = Command::new(&config.exe_path);
    command
        .arg("server")
        .arg("--data")
        .arg(&config.data_dir)
        .current_dir(work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command.spawn();
}
