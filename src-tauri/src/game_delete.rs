//! DELETE_GAME：删除游戏本体（PORTABLE）或调用官方卸载器（OFFICIAL）、清理登记的本地存档、
//! 最后移除本机卡片。本模块只包含可单测的只读计划、执行原语与官方卸载器抽象；任务持久化、
//! 幂等和卡片写回由 `actions` 复用既有 JobStore 链路完成。
//!
//! 安全边界：
//! * 计划阶段零写入（只做 metadata/read_dir/哈希摘要），候选通过不可变计划持久化；
//! * 不跟随符号链接/重解析点；遇到即拒绝；
//! * PORTABLE 只删除“专属安装目录内的普通文件 + 已登记存档文件”，随后只回收变空的、
//!   已经验证过的专属目录；
//! * OFFICIAL 直接 `Command::new(uninstaller)`（无 shell、继承控制台/窗口、不隐藏），
//!   只等待一次退出结果；结果未知/失败绝不自动重调；成功且程序确实消失后才清存档并移卡；
//! * 任何本地快照、清空恢复包、云端索引/快照都不在本模块的删除范围内。

use crate::error::{ApiError, AppResult};
use crate::models::{RootKind, SaveRoot, SaveState, StoredGame};
use crate::path_policy::{
    canonical_existing_no_link, canonical_program, is_forbidden_save_root, is_same_or_descendant,
    paths_overlap,
};
use crate::saves::util::{is_link_like, sha256_bytes, walk_regular_files, WalkCodes};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

pub const CONFIRM_DELETE_GAME: &str = "DELETE_GAME";
pub const CONFIRM_WITHOUT_CLOUD_BACKUP: &str = "DELETE_WITHOUT_CLOUD_BACKUP";

pub const ERR_INVALID_OPTIONS: &str = "DELETE_GAME_INVALID_OPTIONS";
pub const ERR_PATH_FORBIDDEN: &str = "DELETE_GAME_PATH_FORBIDDEN";
pub const ERR_SHARED_DIRECTORY: &str = "DELETE_GAME_SHARED_DIRECTORY";
pub const ERR_PROGRAM_OUTSIDE: &str = "DELETE_GAME_PROGRAM_OUTSIDE";
pub const ERR_PROGRAM_MISSING: &str = "DELETE_GAME_PROGRAM_MISSING";
pub const ERR_PROGRAM_REMAINS: &str = "DELETE_GAME_PROGRAM_REMAINS";
pub const ERR_LINK: &str = "DELETE_GAME_LINK_NOT_ALLOWED";
pub const ERR_SCAN: &str = "DELETE_GAME_SCAN_FAILED";
pub const ERR_PLAN_STALE: &str = "DELETE_GAME_PLAN_STALE";
pub const ERR_UNINSTALLER_INVALID: &str = "DELETE_GAME_UNINSTALLER_INVALID";
pub const ERR_UNINSTALLER_FAILED: &str = "DELETE_GAME_UNINSTALLER_FAILED";
pub const ERR_UNINSTALLER_NOT_STARTED: &str = "DELETE_GAME_UNINSTALLER_NOT_STARTED";
pub const ERR_UNINSTALLER_UNKNOWN: &str = "DELETE_GAME_UNINSTALLER_RESULT_UNKNOWN";
pub const ERR_FILES_INCOMPLETE: &str = "DELETE_GAME_FILES_INCOMPLETE";
pub const ERR_INTERRUPTED: &str = "DELETE_GAME_INTERRUPTED";

pub const WARN_NO_CLOUD_BACKUP: &str = "NO_CONFIRMED_CLOUD_BACKUP";
pub const WARN_BACKUPS_RETAINED: &str = "LOCAL_BACKUPS_AND_CLOUD_INDEX_RETAINED";
pub const WARN_OFFICIAL_OWNS_INSTALL: &str = "OFFICIAL_UNINSTALLER_HANDLES_INSTALL_FILES";
pub const WARN_LINKS_SKIPPED: &str = "LINKS_SKIPPED_IN_INFORMATIONAL_PREVIEW";

fn api(code: &str, message: impl Into<String>, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

// ---------------------------------------------------------------------------------------
// 契约类型
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeleteMode {
    Official,
    Portable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeleteScope {
    Install,
    Save,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCandidate {
    pub path: String,
    pub size: u64,
    pub scope: DeleteScope,
    #[serde(default)]
    pub modified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteIssue {
    pub code: String,
    pub message: String,
}

impl DeleteIssue {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeletePreview {
    pub mode: DeleteMode,
    pub install_directory: Option<String>,
    pub uninstaller_path: Option<String>,
    pub program_path: String,
    /// PORTABLE：GameHub 自己会删除的文件；OFFICIAL：仅供展示的安装目录文件清单。
    pub install_candidates: Vec<DeleteCandidate>,
    /// 已登记的本地存档文件。PORTABLE 里已经算在安装目录内的文件只出现一次（scope=INSTALL）。
    pub save_candidates: Vec<DeleteCandidate>,
    pub total_files: usize,
    pub total_bytes: u64,
    pub has_cloud_backup: bool,
    pub cloud_backup_snapshot_count: usize,
    pub required_confirmations: Vec<String>,
    /// 返回给前端的成功计划里恒为空；被阻塞的计划会以 ApiError 拒绝，不创建计划。
    pub blockers: Vec<DeleteIssue>,
    pub warnings: Vec<DeleteIssue>,
    pub candidate_digest: String,
    pub roots_digest: String,
    /// `GAMEHUB`（PORTABLE 自删）或 `OFFICIAL_UNINSTALLER`（由官方卸载器处理安装文件）。
    pub install_handled_by: String,
}

#[derive(Debug, Clone)]
pub struct DeleteRequest {
    pub mode: DeleteMode,
    pub install_directory: Option<PathBuf>,
    pub uninstaller_path: Option<PathBuf>,
}

/// 解析 `planAction.options`。`strict=true` 用于前端输入（拒绝未知字段）；
/// `strict=false` 用于后端自己持久化在计划里的 options。
pub fn parse_request(options: &Value, strict: bool) -> AppResult<DeleteRequest> {
    let map = options.as_object().ok_or_else(|| {
        api(
            ERR_INVALID_OPTIONS,
            "DELETE_GAME 的 options 必须是 JSON 对象",
            "FIX_INPUT",
        )
    })?;
    if strict {
        for key in map.keys() {
            if !matches!(
                key.as_str(),
                "mode" | "installDirectory" | "uninstallerPath"
            ) {
                return Err(api(
                    ERR_INVALID_OPTIONS,
                    format!("DELETE_GAME 不接受 options.{key}"),
                    "FIX_INPUT",
                ));
            }
        }
    }
    let mode_text = map
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            api(
                ERR_INVALID_OPTIONS,
                "DELETE_GAME 需要 options.mode（OFFICIAL 或 PORTABLE）",
                "FIX_INPUT",
            )
        })?;
    let mode = match mode_text.to_ascii_uppercase().as_str() {
        "OFFICIAL" => DeleteMode::Official,
        "PORTABLE" => DeleteMode::Portable,
        _ => {
            return Err(api(
                ERR_INVALID_OPTIONS,
                "DELETE_GAME 的 options.mode 只能是 OFFICIAL 或 PORTABLE",
                "FIX_INPUT",
            ))
        }
    };
    let text = |key: &str| -> Option<String> {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    match mode {
        DeleteMode::Portable => {
            if strict && map.get("uninstallerPath").is_some() {
                return Err(api(
                    ERR_INVALID_OPTIONS,
                    "PORTABLE 模式不接受 uninstallerPath",
                    "FIX_INPUT",
                ));
            }
            let dir = text("installDirectory").ok_or_else(|| {
                api(
                    ERR_INVALID_OPTIONS,
                    "PORTABLE 模式需要 options.installDirectory（该游戏专属安装目录）",
                    "FIX_INPUT",
                )
            })?;
            Ok(DeleteRequest {
                mode,
                install_directory: Some(PathBuf::from(dir)),
                uninstaller_path: None,
            })
        }
        DeleteMode::Official => {
            if strict && map.get("installDirectory").is_some() {
                return Err(api(
                    ERR_INVALID_OPTIONS,
                    "OFFICIAL 模式不接受 installDirectory；安装目录由程序和卸载器的位置推导",
                    "FIX_INPUT",
                ));
            }
            let exe = text("uninstallerPath").ok_or_else(|| {
                api(
                    ERR_INVALID_OPTIONS,
                    "OFFICIAL 模式需要 options.uninstallerPath（游戏官方卸载程序 .exe）",
                    "FIX_INPUT",
                )
            })?;
            Ok(DeleteRequest {
                mode,
                install_directory: None,
                uninstaller_path: Some(PathBuf::from(exe)),
            })
        }
    }
}

// ---------------------------------------------------------------------------------------
// 官方卸载器抽象（生产实现真实、不隐藏窗口；测试可注入 fake）
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OfficialOutcome {
    ExitedZero,
    ExitedNonZero,
    LaunchFailed,
    WaitFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OfficialRunResult {
    pub outcome: OfficialOutcome,
    pub exit_code: Option<u32>,
    pub message: Option<String>,
    pub duration_ms: u64,
}

impl OfficialRunResult {
    pub fn success(&self) -> bool {
        self.outcome == OfficialOutcome::ExitedZero
    }

    pub fn detail(&self) -> Value {
        json!({
            "outcome": self.outcome,
            "exitCode": self.exit_code,
            "message": self.message,
            "durationMs": self.duration_ms,
        })
    }
}

pub trait OfficialUninstaller: Send + Sync {
    /// 调用一次卸载器并等待退出结果。实现不得自动重试、不得隐藏窗口、不得经 shell 拼接。
    fn run(&self, uninstaller: &Path) -> OfficialRunResult;
}

/// 生产实现：直接 `Command::new(exe)`，**无参数、无 shell、继承 stdio**，
/// 不设置 CREATE_NO_WINDOW / 不重定向到 null，因此控制台/GUI 窗口照常显示。
/// 这里没有超时：卸载器不退出时任务会一直等待（不会重调）；用户可在卸载器界面完成或取消。
pub struct SystemOfficialUninstaller;

impl OfficialUninstaller for SystemOfficialUninstaller {
    fn run(&self, uninstaller: &Path) -> OfficialRunResult {
        let started = Instant::now();
        let elapsed = || started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut child = match Command::new(uninstaller).spawn() {
            Ok(child) => child,
            Err(error) => {
                return OfficialRunResult {
                    outcome: OfficialOutcome::LaunchFailed,
                    exit_code: None,
                    message: Some(format!("启动官方卸载器失败: {error}")),
                    duration_ms: elapsed(),
                }
            }
        };
        match child.wait() {
            Ok(status) => OfficialRunResult {
                outcome: if status.success() {
                    OfficialOutcome::ExitedZero
                } else {
                    OfficialOutcome::ExitedNonZero
                },
                exit_code: status.code().map(|code| code as u32),
                message: None,
                duration_ms: elapsed(),
            },
            Err(error) => OfficialRunResult {
                outcome: OfficialOutcome::WaitFailed,
                exit_code: None,
                message: Some(format!("等待官方卸载器退出失败，结果未知: {error}")),
                duration_ms: elapsed(),
            },
        }
    }
}

// ---------------------------------------------------------------------------------------
// 路径与候选扫描
// ---------------------------------------------------------------------------------------

fn normalize_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalize_key(&left.to_string_lossy()) == normalize_key(&right.to_string_lossy())
}

fn canonical_loose(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|path| canonical_loose(&path))
}

fn modified_stamp(metadata: &Metadata) -> Option<String> {
    metadata
        .modified()
        .ok()
        .map(|time| DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Nanos, true))
}

fn candidate_from_meta(
    path: &Path,
    metadata: &Metadata,
    scope: DeleteScope,
    root_id: Option<String>,
) -> DeleteCandidate {
    DeleteCandidate {
        path: path.to_string_lossy().into_owned(),
        size: metadata.len(),
        scope,
        modified_at: modified_stamp(metadata),
        root_id,
    }
}

fn scope_key(scope: DeleteScope) -> &'static str {
    match scope {
        DeleteScope::Install => "INSTALL",
        DeleteScope::Save => "SAVE",
    }
}

pub fn candidates_digest(candidates: &[DeleteCandidate]) -> String {
    let mut lines: Vec<String> = candidates
        .iter()
        .map(|candidate| {
            format!(
                "{}\t{}\t{}\t{}\t{}",
                scope_key(candidate.scope),
                normalize_key(&candidate.path),
                candidate.size,
                candidate.modified_at.as_deref().unwrap_or(""),
                candidate
                    .root_id
                    .as_deref()
                    .map(str::to_lowercase)
                    .unwrap_or_default()
            )
        })
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

fn roots_digest(roots: &[SaveRoot]) -> String {
    let mut lines: Vec<String> = roots
        .iter()
        .map(|root| {
            let kind = match root.kind {
                RootKind::Directory => "DIRECTORY",
                RootKind::File => "FILE",
            };
            format!(
                "{}\t{}\t{}",
                root.root_id.to_lowercase(),
                kind,
                normalize_key(&root.path)
            )
        })
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

/// 从 cloud index 缓存中确认该游戏的云快照数量。只读、不联网、不写 index。
/// 任一已知绑定下存在结构完整的已缓存快照才算“确认有云备份”；否则一律按没有处理。
pub fn confirmed_cloud_backup_count(data_dir: &Path, game_id: &str) -> usize {
    let Ok(bindings) = crate::cloud::load_bindings(data_dir) else {
        return 0;
    };
    bindings
        .bindings
        .iter()
        .map(|binding| {
            crate::cloud::cached_cloud_snapshots(data_dir, game_id, Some(&binding.binding_id)).len()
        })
        .sum()
}

/// 把用户指定的目录规范化；不存在/是文件返回 FORBIDDEN，经过重解析点返回 LINK。
fn canonical_directory(raw: &Path) -> AppResult<PathBuf> {
    let canonical = canonical_existing_no_link(raw).map_err(|error| {
        if error.code == "PATH_LINK_NOT_ALLOWED" {
            api(
                ERR_LINK,
                "安装目录经过符号链接、目录联接或其他重解析点，已拒绝",
                "CHOOSE_ANOTHER",
            )
        } else {
            api(
                ERR_PATH_FORBIDDEN,
                format!("安装目录不存在、不可读或不是目录: {}", raw.display()),
                "CHOOSE_ANOTHER",
            )
        }
    })?;
    let metadata = fs::symlink_metadata(&canonical).map_err(|_| {
        api(
            ERR_PATH_FORBIDDEN,
            "无法读取安装目录的元数据",
            "CHOOSE_ANOTHER",
        )
    })?;
    if is_link_like(&metadata) || !metadata.is_dir() {
        return Err(api(
            ERR_PATH_FORBIDDEN,
            "安装目录必须是普通的真实目录（不能是符号链接/重解析点）",
            "CHOOSE_ANOTHER",
        ));
    }
    Ok(canonical)
}

fn system_exe_name_is_forbidden(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "wscript.exe"
            | "cscript.exe"
            | "rundll32.exe"
            | "regsvr32.exe"
            | "reg.exe"
            | "sc.exe"
            | "net.exe"
            | "taskkill.exe"
            | "explorer.exe"
            | "svchost.exe"
            | "lsass.exe"
            | "winlogon.exe"
            | "msiexec.exe"
            | "gamehub.exe"
    )
}

fn validate_uninstaller(uninstaller: &Path) -> AppResult<()> {
    if let Some(name) = uninstaller.file_name().and_then(|value| value.to_str()) {
        if system_exe_name_is_forbidden(name) {
            return Err(api(
                ERR_UNINSTALLER_INVALID,
                "官方卸载器不能是系统关键程序、GameHub 自身或 shell 解释器",
                "CHOOSE_OTHER",
            ));
        }
    }
    if let Ok(current) = env::current_exe() {
        if same_path(&canonical_loose(&current), uninstaller) {
            return Err(api(
                ERR_UNINSTALLER_INVALID,
                "官方卸载器不能是 GameHub 自身",
                "CHOOSE_OTHER",
            ));
        }
    }
    Ok(())
}

/// 拒绝盘符根、Windows/ProgramData/公共目录、用户主目录本身及其宽泛上级；
/// Program Files 本身及其公共子目录拒绝，但其下“专属于此游戏”的子目录允许。
/// 允许 `%LOCALAPPDATA%\\Programs\\MyGame` 这类用户自己的专属子目录。
fn validate_dedicated_directory(
    candidate: &Path,
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
) -> AppResult<()> {
    let forbidden = |message: &str| api(ERR_PATH_FORBIDDEN, message, "CHOOSE_ANOTHER");
    let shared = |message: &str| api(ERR_SHARED_DIRECTORY, message, "CHOOSE_ANOTHER");
    if candidate.parent().is_none() {
        return Err(forbidden("不能删除盘符根目录"));
    }
    let windows = ["SystemRoot", "windir"]
        .iter()
        .filter_map(|name| env_path(name))
        .collect::<Vec<_>>();
    let program_files = ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(|name| env_path(name))
        .collect::<Vec<_>>();
    let program_data = env_path("ProgramData").into_iter().collect::<Vec<_>>();
    let public = env_path("PUBLIC").into_iter().collect::<Vec<_>>();
    // Windows / ProgramData / Public：内部、相等、上级一律拒绝。
    for protected in windows
        .iter()
        .chain(program_data.iter())
        .chain(public.iter())
    {
        if paths_overlap(candidate, protected) {
            return Err(forbidden(
                "不能删除 Windows、ProgramData 或公共目录（及其内部或上级）",
            ));
        }
    }
    for root in &program_files {
        if is_same_or_descendant(candidate, root) {
            return Err(forbidden("不能删除 Program Files 公共目录或其上级"));
        }
        for common in ["Common Files", "WindowsApps", "Internet Explorer"] {
            let shared_root = root.join(common);
            if paths_overlap(candidate, &shared_root) {
                return Err(forbidden("不能删除 Program Files 的公共子目录"));
            }
        }
    }
    let home = env_path("USERPROFILE").or_else(|| env_path("HOME"));
    if let Some(home) = &home {
        if is_same_or_descendant(candidate, home) {
            return Err(forbidden("不能删除用户主目录或其上级"));
        }
        for common in [
            "Documents",
            "Desktop",
            "Downloads",
            "OneDrive",
            "Public",
            "AppData",
        ] {
            let common = canonical_loose(&home.join(common));
            if is_same_or_descendant(candidate, &common) {
                return Err(forbidden("不能删除用户主目录的公共文件夹或其上级"));
            }
        }
    }
    for name in ["APPDATA", "LOCALAPPDATA", "PUBLIC"] {
        if let Some(root) = env_path(name) {
            if is_same_or_descendant(candidate, &root) {
                return Err(forbidden("不能删除 AppData 或公共目录（及其上级）"));
            }
        }
    }
    let gamehub_default = env_path("LOCALAPPDATA").map(|root| root.join("GameHub"));
    if paths_overlap(candidate, data_dir)
        || gamehub_default
            .as_ref()
            .is_some_and(|root| paths_overlap(candidate, root))
    {
        return Err(forbidden(
            "不能删除 GameHub 数据目录、备份目录或其上级/内部路径",
        ));
    }
    // 其他游戏：候选目录不能包含其程序或存档根，也不能与其重叠。
    for other in others.iter().filter(|game| game.game_id != stored.game_id) {
        let other_program = canonical_loose(Path::new(&other.program_path));
        if paths_overlap(candidate, &other_program) {
            return Err(shared(
                "该目录包含其他已登记游戏的程序，是共享目录，不能删除",
            ));
        }
        for root in &other.roots {
            let other_root = canonical_loose(Path::new(&root.path));
            if paths_overlap(candidate, &other_root) {
                return Err(shared("该目录与其他已登记游戏的存档位置重叠，不能删除"));
            }
        }
    }
    // 本游戏登记存档根如果是安装目录的上级，删除会波及无关内容，拒绝。
    for root in &stored.roots {
        let root_path = canonical_loose(Path::new(&root.path));
        if is_same_or_descendant(&root_path, candidate) && !same_path(&root_path, candidate) {
            return Err(shared(
                "登记的存档根是安装目录的上级目录，不能把共享上级当安装目录删除",
            ));
        }
    }
    Ok(())
}

fn scan_install_strict(dir: &Path) -> AppResult<Vec<DeleteCandidate>> {
    let codes = WalkCodes {
        link: ERR_LINK,
        io: ERR_SCAN,
        special: ERR_SCAN,
        next: "CHECK_PATH",
    };
    let mut files = Vec::new();
    walk_regular_files(dir, &codes, &mut |path, metadata| {
        files.push(candidate_from_meta(
            path,
            metadata,
            DeleteScope::Install,
            None,
        ));
        Ok(())
    })?;
    files.sort_by(|left, right| normalize_key(&left.path).cmp(&normalize_key(&right.path)));
    Ok(files)
}

/// 只用于 OFFICIAL 的信息性预览：不跟随链接；遇到链接/特殊文件跳过并置 skipped。
fn scan_install_informational(dir: &Path) -> (Vec<DeleteCandidate>, bool) {
    let mut files = Vec::new();
    let mut skipped = false;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            skipped = true;
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                skipped = true;
                continue;
            };
            if is_link_like(&metadata) {
                skipped = true;
                continue;
            }
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file() {
                files.push(candidate_from_meta(
                    &path,
                    &metadata,
                    DeleteScope::Install,
                    None,
                ));
            } else {
                skipped = true;
            }
        }
    }
    files.sort_by(|left, right| normalize_key(&left.path).cmp(&normalize_key(&right.path)));
    (files, skipped)
}

/// 扫描已登记的本地存档根。缺失的根 = 没有文件（不算错误）；存在但经链接/类型不符/与其他
/// 游戏或 GameHub 数据重叠 = 拒绝。`install_directory` 存在时拒绝“是安装目录上级”的根。
pub fn scan_save_candidates(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    program: &Path,
    install_directory: Option<&Path>,
) -> AppResult<Vec<DeleteCandidate>> {
    let mut files: Vec<DeleteCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for root in &stored.roots {
        let raw = PathBuf::from(&root.path);
        if !raw.is_absolute() {
            return Err(api(
                ERR_PATH_FORBIDDEN,
                "登记的存档根不是绝对路径",
                "CHECK_PATH",
            ));
        }
        let metadata = match fs::symlink_metadata(&raw) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(api(
                    ERR_SCAN,
                    format!("无法读取存档根 {}: {error}", raw.display()),
                    "CHECK_PATH",
                ))
            }
        };
        if is_link_like(&metadata) {
            return Err(api(
                ERR_LINK,
                "登记的存档根是符号链接/重解析点，已拒绝",
                "CHECK_PATH",
            ));
        }
        let canonical = match canonical_existing_no_link(&raw) {
            Ok(path) => path,
            Err(error) if error.code == "PATH_NOT_FOUND" => continue,
            Err(error) if error.code == "PATH_LINK_NOT_ALLOWED" => {
                return Err(api(
                    ERR_LINK,
                    "登记的存档根经过符号链接/重解析点，已拒绝",
                    "CHECK_PATH",
                ))
            }
            Err(error) => return Err(api(ERR_SCAN, error.message, "CHECK_PATH")),
        };
        let canonical_meta = fs::symlink_metadata(&canonical)
            .map_err(|_| api(ERR_SCAN, "无法读取规范化后的存档根", "CHECK_PATH"))?;
        if is_link_like(&canonical_meta) {
            return Err(api(
                ERR_LINK,
                "存档根是符号链接/重解析点，已拒绝",
                "CHECK_PATH",
            ));
        }
        let kind_ok = match root.kind {
            RootKind::Directory => canonical_meta.is_dir(),
            RootKind::File => canonical_meta.is_file(),
        };
        if !kind_ok {
            return Err(api(
                ERR_SCAN,
                format!("存档根 {} 的类型与登记不一致", root.root_id),
                "CHECK_PATH",
            ));
        }
        if is_forbidden_save_root(&canonical) || paths_overlap(&canonical, data_dir) {
            return Err(api(
                ERR_PATH_FORBIDDEN,
                "登记的存档根位于 GameHub 数据、系统或受保护目录，拒绝删除",
                "CHECK_PATH",
            ));
        }
        if is_same_or_descendant(&canonical, program) {
            return Err(api(
                ERR_SHARED_DIRECTORY,
                "存档根覆盖了游戏程序所在目录，拒绝删除",
                "CHECK_PATH",
            ));
        }
        if let Some(install) = install_directory {
            if is_same_or_descendant(&canonical, install) && !same_path(&canonical, install) {
                return Err(api(
                    ERR_SHARED_DIRECTORY,
                    "登记的存档根是安装目录的上级共享目录，拒绝删除",
                    "CHECK_PATH",
                ));
            }
        }
        for other in others.iter().filter(|game| game.game_id != stored.game_id) {
            let other_program = canonical_loose(Path::new(&other.program_path));
            if paths_overlap(&canonical, &other_program) {
                return Err(api(
                    ERR_SHARED_DIRECTORY,
                    "存档根包含其他已登记游戏的程序，拒绝删除",
                    "CHECK_PATH",
                ));
            }
            for other_root in &other.roots {
                let other_root = canonical_loose(Path::new(&other_root.path));
                if paths_overlap(&canonical, &other_root) {
                    return Err(api(
                        ERR_SHARED_DIRECTORY,
                        "存档根与其他已登记游戏的存档位置重叠，拒绝删除",
                        "CHECK_PATH",
                    ));
                }
            }
        }
        match root.kind {
            RootKind::Directory => {
                let codes = WalkCodes {
                    link: ERR_LINK,
                    io: ERR_SCAN,
                    special: ERR_SCAN,
                    next: "CHECK_PATH",
                };
                let mut collected: Vec<DeleteCandidate> = Vec::new();
                walk_regular_files(&canonical, &codes, &mut |path, metadata| {
                    collected.push(candidate_from_meta(
                        path,
                        metadata,
                        DeleteScope::Save,
                        Some(root.root_id.clone()),
                    ));
                    Ok(())
                })?;
                for item in collected {
                    if seen.insert(normalize_key(&item.path)) {
                        files.push(item);
                    }
                }
            }
            RootKind::File => {
                if same_path(&canonical, program) {
                    return Err(api(
                        ERR_PATH_FORBIDDEN,
                        "游戏程序文件不能作为存档文件被删除",
                        "CHECK_PATH",
                    ));
                }
                let item = candidate_from_meta(
                    &canonical,
                    &canonical_meta,
                    DeleteScope::Save,
                    Some(root.root_id.clone()),
                );
                if seen.insert(normalize_key(&item.path)) {
                    files.push(item);
                }
            }
        }
    }
    files.sort_by(|left, right| normalize_key(&left.path).cmp(&normalize_key(&right.path)));
    Ok(files)
}

pub fn save_directory_prune_roots(stored: &StoredGame) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in stored
        .roots
        .iter()
        .filter(|root| root.kind == RootKind::Directory)
    {
        let raw = PathBuf::from(&root.path);
        let Ok(metadata) = fs::symlink_metadata(&raw) else {
            continue;
        };
        if is_link_like(&metadata) || !metadata.is_dir() {
            continue;
        }
        let Ok(canonical) = canonical_existing_no_link(&raw) else {
            continue;
        };
        if !roots.iter().any(|existing| same_path(existing, &canonical)) {
            roots.push(canonical);
        }
    }
    roots
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramPresence {
    Absent,
    Present,
    Unknown,
}

/// 依据已登记程序路径的真实文件系统事实判断游戏程序是否仍存在。
pub fn program_presence(stored: &StoredGame) -> ProgramPresence {
    match canonical_program(Path::new(&stored.program_path)) {
        Ok(_) => ProgramPresence::Present,
        Err(error) if error.code == "INVALID_PROGRAM" => ProgramPresence::Absent,
        Err(_) => ProgramPresence::Unknown,
    }
}

fn summarize_candidates(install: &[DeleteCandidate], save: &[DeleteCandidate]) -> (usize, u64) {
    let mut keys: HashSet<String> = HashSet::new();
    let mut total = 0u64;
    let mut count = 0usize;
    for candidate in install.iter().chain(save.iter()) {
        if keys.insert(normalize_key(&candidate.path)) {
            count += 1;
            total = total.saturating_add(candidate.size);
        }
    }
    (count, total)
}

#[derive(Debug)]
pub struct DeleteAnalysis {
    pub preview: DeletePreview,
    pub request: DeleteRequest,
    pub program_path: PathBuf,
    pub install_directory: Option<PathBuf>,
    pub uninstaller_path: Option<PathBuf>,
    /// GameHub 本次真正会删除的候选（PORTABLE：安装+存档；OFFICIAL：仅登记的存档）。
    pub candidates: Vec<DeleteCandidate>,
    pub delete_digest: String,
    pub prune_roots: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct DeletePlanMaterial {
    pub preview: DeletePreview,
    pub plan_options: Value,
    pub required_confirmations: Vec<String>,
    pub target_fingerprint: String,
    pub analysis: DeleteAnalysis,
}

fn analyze(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    request: &DeleteRequest,
    cloud_backup_count: usize,
) -> AppResult<DeleteAnalysis> {
    let program = canonical_program(Path::new(&stored.program_path)).map_err(|error| {
        if error.code == "PATH_LINK_NOT_ALLOWED" {
            error
        } else {
            api(
                ERR_PROGRAM_MISSING,
                "找不到已登记的游戏程序，无法确认安装目录归属，不能生成删除计划",
                "RELINK_PROGRAM",
            )
        }
    })?;
    let has_cloud = cloud_backup_count > 0;
    let mut required_confirmations = vec![CONFIRM_DELETE_GAME.to_owned()];
    if !has_cloud {
        required_confirmations.push(CONFIRM_WITHOUT_CLOUD_BACKUP.to_owned());
    }
    let mut warnings = vec![DeleteIssue::new(
        WARN_BACKUPS_RETAINED,
        "本地快照、清空恢复包与云端快照/索引不在删除范围，会原样保留",
    )];
    if !has_cloud {
        warnings.push(DeleteIssue::new(
            WARN_NO_CLOUD_BACKUP,
            "没有可确认的云备份；删除后无法从网盘找回，需要额外确认 DELETE_WITHOUT_CLOUD_BACKUP",
        ));
    }

    match request.mode {
        DeleteMode::Portable => {
            let raw = request.install_directory.as_deref().ok_or_else(|| {
                api(
                    ERR_INVALID_OPTIONS,
                    "PORTABLE 模式需要 installDirectory",
                    "FIX_INPUT",
                )
            })?;
            let install_dir = canonical_directory(raw)?;
            validate_dedicated_directory(&install_dir, data_dir, stored, others)?;
            if !is_same_or_descendant(&install_dir, &program) {
                return Err(api(
                    ERR_PROGRAM_OUTSIDE,
                    "安装目录必须包含已登记的游戏程序（程序需要位于该目录下）",
                    "CHOOSE_ANOTHER",
                ));
            }
            let install_files = scan_install_strict(&install_dir)?;
            let install_keys: HashSet<String> = install_files
                .iter()
                .map(|candidate| normalize_key(&candidate.path))
                .collect();
            let save_files: Vec<DeleteCandidate> =
                scan_save_candidates(data_dir, stored, others, &program, Some(&install_dir))?
                    .into_iter()
                    .filter(|candidate| !install_keys.contains(&normalize_key(&candidate.path)))
                    .collect();
            let mut candidates = install_files.clone();
            candidates.extend(save_files.clone());
            candidates
                .sort_by(|left, right| normalize_key(&left.path).cmp(&normalize_key(&right.path)));
            let delete_digest = candidates_digest(&candidates);
            let (total_files, total_bytes) = summarize_candidates(&install_files, &save_files);
            let mut prune_roots = vec![install_dir.clone()];
            for root in save_directory_prune_roots(stored) {
                if !prune_roots
                    .iter()
                    .any(|existing| same_path(existing, &root))
                {
                    prune_roots.push(root);
                }
            }
            let preview = DeletePreview {
                mode: DeleteMode::Portable,
                install_directory: Some(install_dir.to_string_lossy().into_owned()),
                uninstaller_path: None,
                program_path: program.to_string_lossy().into_owned(),
                install_candidates: install_files,
                save_candidates: save_files,
                total_files,
                total_bytes,
                has_cloud_backup: has_cloud,
                cloud_backup_snapshot_count: cloud_backup_count,
                required_confirmations,
                blockers: Vec::new(),
                warnings,
                candidate_digest: delete_digest.clone(),
                roots_digest: roots_digest(&stored.roots),
                install_handled_by: "GAMEHUB".to_owned(),
            };
            Ok(DeleteAnalysis {
                preview,
                request: DeleteRequest {
                    mode: DeleteMode::Portable,
                    install_directory: Some(install_dir.clone()),
                    uninstaller_path: None,
                },
                program_path: program,
                install_directory: Some(install_dir),
                uninstaller_path: None,
                candidates,
                delete_digest,
                prune_roots,
            })
        }
        DeleteMode::Official => {
            let raw = request.uninstaller_path.as_deref().ok_or_else(|| {
                api(
                    ERR_INVALID_OPTIONS,
                    "OFFICIAL 模式需要 uninstallerPath",
                    "FIX_INPUT",
                )
            })?;
            let uninstaller = canonical_program(raw).map_err(|error| {
                if error.code == "PATH_LINK_NOT_ALLOWED" {
                    error
                } else {
                    api(
                        ERR_UNINSTALLER_INVALID,
                        format!(
                            "官方卸载器必须是实际存在的本机普通 .exe 文件: {}",
                            raw.display()
                        ),
                        "CHOOSE_OTHER",
                    )
                }
            })?;
            if same_path(&uninstaller, &program) {
                return Err(api(
                    ERR_UNINSTALLER_INVALID,
                    "官方卸载器不能就是已登记的游戏程序本身",
                    "CHOOSE_OTHER",
                ));
            }
            validate_uninstaller(&uninstaller)?;
            let mut scope = program.parent().map(Path::to_path_buf);
            while let Some(ref dir) = scope {
                if is_same_or_descendant(&dir, &uninstaller) {
                    break;
                }
                scope = dir.parent().map(Path::to_path_buf);
            }
            let scope = scope.ok_or_else(|| {
                api(
                    ERR_UNINSTALLER_INVALID,
                    "无法从程序和卸载器的位置推导出专属游戏目录",
                    "CHOOSE_OTHER",
                )
            })?;
            let scope = canonical_directory(&scope)?;
            validate_dedicated_directory(&scope, data_dir, stored, others)?;
            if !is_same_or_descendant(&scope, &program)
                || !is_same_or_descendant(&scope, &uninstaller)
            {
                return Err(api(
                    ERR_UNINSTALLER_INVALID,
                    "官方卸载器必须位于该游戏程序所在的专属目录内",
                    "CHOOSE_OTHER",
                ));
            }
            let (install_info, skipped_links) = scan_install_informational(&scope);
            let save_files =
                scan_save_candidates(data_dir, stored, others, &program, Some(&scope))?;
            let mut all_informational = install_info.clone();
            all_informational.extend(save_files.clone());
            let preview_digest = candidates_digest(&all_informational);
            let delete_digest = candidates_digest(&save_files);
            let (total_files, total_bytes) = summarize_candidates(&install_info, &save_files);
            warnings.push(DeleteIssue::new(
                WARN_OFFICIAL_OWNS_INSTALL,
                "安装目录内的文件由官方卸载器处理（GameHub 不会自行删除它们，也不会隐藏卸载器窗口）；卸载器成功退出且游戏程序确实消失后，GameHub 只清理登记的本地存档并移除卡片",
            ));
            if skipped_links {
                warnings.push(DeleteIssue::new(
                    WARN_LINKS_SKIPPED,
                    "官方安装目录预览跳过了符号链接/重解析点/特殊文件（不会跟随它们）",
                ));
            }
            let prune_roots = save_directory_prune_roots(stored);
            let preview = DeletePreview {
                mode: DeleteMode::Official,
                install_directory: Some(scope.to_string_lossy().into_owned()),
                uninstaller_path: Some(uninstaller.to_string_lossy().into_owned()),
                program_path: program.to_string_lossy().into_owned(),
                install_candidates: install_info,
                save_candidates: save_files.clone(),
                total_files,
                total_bytes,
                has_cloud_backup: has_cloud,
                cloud_backup_snapshot_count: cloud_backup_count,
                required_confirmations,
                blockers: Vec::new(),
                warnings,
                candidate_digest: preview_digest,
                roots_digest: roots_digest(&stored.roots),
                install_handled_by: "OFFICIAL_UNINSTALLER".to_owned(),
            };
            Ok(DeleteAnalysis {
                preview,
                request: DeleteRequest {
                    mode: DeleteMode::Official,
                    install_directory: Some(scope.clone()),
                    uninstaller_path: Some(uninstaller.clone()),
                },
                program_path: program,
                install_directory: Some(scope),
                uninstaller_path: Some(uninstaller),
                candidates: save_files,
                delete_digest,
                prune_roots,
            })
        }
    }
}

/// 计划阶段：只读校验 + 候选清单；零写入。
pub fn build_delete_plan(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    options: &Value,
    cloud_backup_count: usize,
) -> AppResult<DeletePlanMaterial> {
    let request = parse_request(options, true)?;
    let analysis = analyze(data_dir, stored, others, &request, cloud_backup_count)?;
    let required_confirmations = analysis.preview.required_confirmations.clone();
    let plan_options = json!({
        "mode": analysis.preview.mode,
        "installDirectory": analysis.preview.install_directory,
        "uninstallerPath": analysis.preview.uninstaller_path,
        "programPath": analysis.preview.program_path,
        "rootsDigest": analysis.preview.roots_digest,
        "deleteDigest": analysis.delete_digest,
        "candidateDigest": analysis.preview.candidate_digest,
        "deleteCandidates": analysis.candidates,
        "hasCloudBackup": analysis.preview.has_cloud_backup,
        "cloudBackupSnapshotCount": analysis.preview.cloud_backup_snapshot_count,
        "requiredConfirmations": required_confirmations,
    });
    Ok(DeletePlanMaterial {
        target_fingerprint: analysis.preview.candidate_digest.clone(),
        preview: analysis.preview.clone(),
        plan_options,
        required_confirmations,
        analysis,
    })
}

fn stale(message: &str) -> ApiError {
    api(ERR_PLAN_STALE, message, "REPLAN")
}

/// 受理/执行前重新扫描并与不可变计划对比；任何候选文件身份、路径、大小、修改时间、
/// 根集、程序路径、专属目录或云备份状态的不一致都会拒绝（尚未产生任何删除副作用）。
pub fn verify_delete_plan(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    plan_options: &Value,
) -> AppResult<DeleteAnalysis> {
    let request = parse_request(plan_options, false)?;
    let cloud_backup_count = confirmed_cloud_backup_count(data_dir, &stored.game_id);
    let analysis = analyze(data_dir, stored, others, &request, cloud_backup_count)?;
    let stored_text = |key: &str| {
        plan_options
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    if stored_text("programPath").as_deref() != Some(analysis.preview.program_path.as_str()) {
        return Err(stale("预检之后登记的游戏程序发生了变化，请重新预检"));
    }
    if stored_text("rootsDigest").as_deref() != Some(analysis.preview.roots_digest.as_str()) {
        return Err(stale("预检之后登记的存档位置发生了变化，请重新预检"));
    }
    if stored_text("deleteDigest").as_deref() != Some(analysis.delete_digest.as_str()) {
        return Err(stale(
            "预检之后待删除文件（路径/大小/修改时间）发生了变化，请重新预检后再删除",
        ));
    }
    let expected_dir = stored_text("installDirectory").map(|value| normalize_key(&value));
    let current_dir = analysis
        .preview
        .install_directory
        .as_deref()
        .map(normalize_key);
    if expected_dir != current_dir {
        return Err(stale(
            "预检之后安装目录或专属目录边界发生了变化，请重新预检",
        ));
    }
    let expected_uninstaller = stored_text("uninstallerPath").map(|value| normalize_key(&value));
    let current_uninstaller = analysis
        .preview
        .uninstaller_path
        .as_deref()
        .map(normalize_key);
    if expected_uninstaller != current_uninstaller {
        return Err(stale("预检之后官方卸载器路径发生了变化，请重新预检"));
    }
    let planned_had_cloud = plan_options
        .get("hasCloudBackup")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if planned_had_cloud && !analysis.preview.has_cloud_backup {
        return Err(stale(
            "预检之后云备份索引状态发生了变化（现在无法确认有云备份），请重新预检并完成无云备份确认",
        ));
    }
    Ok(analysis)
}

// ---------------------------------------------------------------------------------------
// 删除原语
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteFailure {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteReport {
    pub planned_files: usize,
    pub planned_bytes: u64,
    pub deleted_files: usize,
    pub deleted_bytes: u64,
    pub already_missing_files: usize,
    pub failed: Vec<DeleteFailure>,
    pub remaining_files: usize,
    pub remaining_bytes: u64,
    pub pruned_dirs: usize,
}

impl DeleteReport {
    pub fn all_removed(&self) -> bool {
        self.remaining_files == 0 && self.failed.is_empty()
    }
}

fn prune_empty_tree(dir: &Path, removed_dirs: &mut usize) -> bool {
    let Ok(metadata) = fs::symlink_metadata(dir) else {
        return false;
    };
    if is_link_like(&metadata) || !metadata.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut has_remaining = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            has_remaining = true;
            continue;
        };
        if is_link_like(&metadata) {
            has_remaining = true;
            continue;
        }
        if metadata.is_dir() {
            if !prune_empty_tree(&path, removed_dirs) {
                has_remaining = true;
            }
        } else {
            has_remaining = true;
        }
    }
    if !has_remaining && fs::remove_dir(dir).is_ok() {
        *removed_dirs += 1;
        true
    } else {
        false
    }
}

pub fn remaining_candidates(candidates: &[DeleteCandidate]) -> Vec<DeleteCandidate> {
    candidates
        .iter()
        .filter(|candidate| fs::symlink_metadata(Path::new(&candidate.path)).is_ok())
        .cloned()
        .collect()
}

/// 逐个删除候选普通文件：删除前再次核对该路径的元数据（仍是普通文件、大小/修改时间一致），
/// 遇到链接、替换、缺失或删除失败都如实记录，绝不递归删除未知内容。之后只回收给定根内
/// 已经变空的子目录（包括该根自己，如果它已经为空），不触碰根以上的任何目录。
pub fn delete_candidates(candidates: &[DeleteCandidate], prune_roots: &[PathBuf]) -> DeleteReport {
    let mut report = DeleteReport {
        planned_files: candidates.len(),
        planned_bytes: candidates.iter().map(|candidate| candidate.size).sum(),
        ..DeleteReport::default()
    };
    for candidate in candidates {
        let path = Path::new(&candidate.path);
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                report.already_missing_files += 1;
                continue;
            }
            Err(error) => {
                report.failed.push(DeleteFailure {
                    path: candidate.path.clone(),
                    message: format!("无法读取文件元数据: {error}"),
                });
                continue;
            }
        };
        if is_link_like(&metadata) {
            report.failed.push(DeleteFailure {
                path: candidate.path.clone(),
                message: "文件已变成符号链接/重解析点，拒绝删除".to_owned(),
            });
            continue;
        }
        if !metadata.is_file() {
            report.failed.push(DeleteFailure {
                path: candidate.path.clone(),
                message: "文件已变成目录或特殊文件，拒绝删除".to_owned(),
            });
            continue;
        }
        if metadata.len() != candidate.size || modified_stamp(&metadata) != candidate.modified_at {
            report.failed.push(DeleteFailure {
                path: candidate.path.clone(),
                message: "文件在预检后发生了变化（大小/修改时间不一致），拒绝删除".to_owned(),
            });
            continue;
        }
        match fs::remove_file(path) {
            Ok(()) => {
                report.deleted_files += 1;
                report.deleted_bytes = report.deleted_bytes.saturating_add(candidate.size);
            }
            Err(error) => report.failed.push(DeleteFailure {
                path: candidate.path.clone(),
                message: format!("删除失败: {error}"),
            }),
        }
    }
    let remaining = remaining_candidates(candidates);
    report.remaining_files = remaining.len();
    report.remaining_bytes = remaining.iter().map(|candidate| candidate.size).sum();
    let mut pruned = 0usize;
    for root in prune_roots {
        prune_empty_tree(root, &mut pruned);
    }
    report.pruned_dirs = pruned;
    report
}

/// 根据“计划中的存档文件数 vs 现在仍存在的存档文件数”给出如实的 saveState。
/// 返回 None 表示状态无需改变（或无法确定时保守返回 Unknown 由调用方写入）。
pub fn save_state_after_delete(
    stored: &StoredGame,
    planned_save_count: usize,
    remaining_save_count: usize,
) -> Option<SaveState> {
    if remaining_save_count == 0 {
        if stored.roots.is_empty() || stored.save_state == SaveState::Missing {
            None
        } else {
            Some(SaveState::Missing)
        }
    } else if remaining_save_count != planned_save_count {
        Some(SaveState::Unknown)
    } else {
        None
    }
}

/// 把残留的存档候选（例如部分失败后）转成如实的 saveState（不跟随链接，仅元数据）。
pub fn save_state_for_remaining_files(
    stored: &StoredGame,
    remaining_save_count: usize,
) -> Option<SaveState> {
    if remaining_save_count == 0 {
        if stored.roots.is_empty() || stored.save_state == SaveState::Missing {
            None
        } else {
            Some(SaveState::Missing)
        }
    } else if stored.save_state == SaveState::Local || stored.save_state == SaveState::NewGame {
        Some(SaveState::Unknown)
    } else {
        None
    }
}

/// 当前时刻的系统时间（供 actions 组装卸载器的结果详情/时间戳时使用）。
pub fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

pub fn elapsed_ms(started: SystemTime) -> u64 {
    started
        .elapsed()
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{StoredAppearance, StoredGame};

    fn stored(game_id: &str, program: &Path, roots: Vec<SaveRoot>) -> StoredGame {
        let stamp = "2026-12-25T12:00:00Z".to_owned();
        StoredGame {
            game_id: game_id.to_owned(),
            revision: 1,
            name: "删除边界测试".to_owned(),
            program_path: program.to_string_lossy().into_owned(),
            roots,
            appearance: StoredAppearance::default(),
            rules_version: 1,
            save_state: SaveState::Local,
            created_at: stamp.clone(),
            updated_at: stamp,
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn save_root(id: &str, path: &Path, kind: RootKind) -> SaveRoot {
        SaveRoot {
            root_id: id.to_owned(),
            kind,
            path: path.to_string_lossy().into_owned(),
        }
    }

    #[cfg(windows)]
    fn make_junction(link: &Path, target: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink /J");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn portable_plan_rejects_roots_shared_other_games_backups_and_junctions() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let game_dir = base.join("Game");
        let program = game_dir.join("Demo.exe");
        write(&program, b"MZ-test");
        write(&game_dir.join("data.bin"), b"asset");
        let saves = base.join("Saves");
        write(&saves.join("slot.dat"), b"save");
        let data_dir = base.join("data");
        write(&data_dir.join("library.json"), b"{}");
        let snapshot = data_dir.join("snapshots").join("game-1").join("snap");
        write(&snapshot.join("save.zip"), b"snapshot");
        let game = stored(
            "game-1",
            &program,
            vec![save_root("root-1", &saves, RootKind::Directory)],
        );

        // 正常计划只读且有候选。
        let material = build_delete_plan(
            &data_dir,
            &game,
            &[],
            &json!({"mode":"PORTABLE","installDirectory": game_dir.to_string_lossy()}),
            0,
        )
        .unwrap();
        assert_eq!(material.preview.install_candidates.len(), 2);
        assert_eq!(material.preview.save_candidates.len(), 1);
        assert_eq!(material.preview.total_files, 3);
        assert!(program.is_file());
        assert!(saves.join("slot.dat").is_file());

        let mut forbidden_candidates: Vec<PathBuf> = vec![
            PathBuf::from(r"C:\"),
            data_dir.clone(),
            data_dir.join("snapshots"),
            snapshot.clone(),
        ];
        for var in ["USERPROFILE", "ProgramFiles", "SystemRoot", "ProgramData"] {
            if let Some(path) = env_path(var) {
                forbidden_candidates.push(path);
            }
        }
        for candidate in forbidden_candidates {
            let result = build_delete_plan(
                &data_dir,
                &game,
                &[],
                &json!({"mode":"PORTABLE","installDirectory": candidate.to_string_lossy()}),
                0,
            );
            let error = result
                .err()
                .unwrap_or_else(|| panic!("candidate {} must be rejected", candidate.display()));
            assert!(
                error.code == ERR_PATH_FORBIDDEN || error.code == ERR_LINK,
                "unexpected rejection for {}: {:?}",
                candidate.display(),
                error
            );
        }

        // 包含其他已登记游戏程序的共享目录被拒绝，且所有文件保持不变。
        let other_program = game_dir.join("Other").join("Other.exe");
        write(&other_program, b"MZ-other");
        let other_saves = base.join("OtherSaves");
        write(&other_saves.join("other.dat"), b"other");
        let other = stored(
            "game-2",
            &other_program,
            vec![save_root("root-2", &other_saves, RootKind::Directory)],
        );
        let shared = build_delete_plan(
            &data_dir,
            &game,
            std::slice::from_ref(&other),
            &json!({"mode":"PORTABLE","installDirectory": game_dir.to_string_lossy()}),
            0,
        )
        .unwrap_err();
        assert_eq!(shared.code, ERR_SHARED_DIRECTORY);
        assert!(program.is_file());
        assert!(other_program.is_file());
        assert!(other_saves.join("other.dat").is_file());
        assert!(saves.join("slot.dat").is_file());
        fs::remove_file(&other_program).unwrap();

        #[cfg(windows)]
        {
            // 安装目录里的 junction（不跟随）与把 junction 本身当安装目录都被拒绝。
            let outside = base.join("Outside");
            write(&outside.join("keep.txt"), b"outside");
            let junction = game_dir.join("link");
            make_junction(&junction, &outside);
            let error = build_delete_plan(
                &data_dir,
                &game,
                &[],
                &json!({"mode":"PORTABLE","installDirectory": game_dir.to_string_lossy()}),
                0,
            )
            .unwrap_err();
            assert_eq!(error.code, ERR_LINK);
            assert!(outside.join("keep.txt").is_file());
            assert!(program.is_file());
            fs::remove_dir(&junction).unwrap();

            let game_link = base.join("GameLink");
            make_junction(&game_link, &game_dir);
            let error = build_delete_plan(
                &data_dir,
                &game,
                &[],
                &json!({"mode":"PORTABLE","installDirectory": game_link.to_string_lossy()}),
                0,
            )
            .unwrap_err();
            assert_eq!(error.code, ERR_LINK);
            assert!(program.is_file());
            fs::remove_dir(&game_link).unwrap();
        }
    }
}
