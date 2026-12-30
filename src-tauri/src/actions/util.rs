//! 小工具：错误构造、路径布局、指纹与状态守卫
//!
use super::*;

pub(crate) fn api_error(code: &str, message: impl Into<String>, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

pub(crate) fn bad_input(message: impl Into<String>) -> ApiError {
    api_error(jobs::ERR_INVALID_INPUT, message, "FIX_INPUT")
}

pub(crate) fn now_local_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

pub(crate) fn is_safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

pub(crate) fn lock_service(service: &Arc<Mutex<AppService>>) -> AppResult<MutexGuard<'_, AppService>> {
    service.lock().map_err(|_| {
        api_error(
            "BACKEND_UNAVAILABLE",
            "GameHub 本地后端状态异常，请重新启动应用",
            "RESTART_APP",
        )
    })
}

pub(crate) fn task_busy_error(task_id: &str) -> ApiError {
    api_error(
        jobs::ERR_TASK_BUSY,
        "请先处理未完成的任务",
        "WAIT_OR_VIEW_TASK",
    )
    .with_task_id(Some(task_id.to_owned()))
}

pub(crate) fn blocks_action(task: &TaskView, game_id: &str, action: JobAction, options: &Value) -> bool {
    if task.state == TaskState::Finished {
        return false;
    }
    let independent_backup = action == JobAction::CloudBackup
        && options.get("automatic").and_then(Value::as_bool) == Some(true)
        && task.game_id != game_id
        && task.action == JobAction::CloudBackup.as_str()
        && matches!(task.state, TaskState::Checking | TaskState::WaitingUser);
    !independent_backup
}

pub(crate) fn ensure_worker_idle(store: &JobStore) -> AppResult<()> {
    if let Some(active) = store.list_tasks()?.into_iter().find(|task| {
        matches!(
            task.state,
            TaskState::Accepted | TaskState::Running | TaskState::RollingBack
        )
    }) {
        return Err(task_busy_error(&active.task_id));
    }
    Ok(())
}

pub(crate) fn display_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64 / 1024.0;
    let mut index = 0;
    while size >= 1024.0 && index + 1 < units.len() {
        size /= 1024.0;
        index += 1;
    }
    let precision = if size >= 100.0 { 0 } else { 2 };
    format!("{size:.precision$} {}", units[index])
}

pub(crate) fn disabled_action_error(action: JobAction) -> ApiError {
    match action {
        JobAction::Offload => offload_removed_error(),
        JobAction::Uninstall => api_error(
            ERR_UNINSTALL_NOT_AUTHORIZED,
            "真实卸载与残留清理尚未启用且未获得单独授权；没有调用卸载器，也没有删除任何文件。请使用 Windows 卸载入口或只读卸载计划。",
            "OPEN_UNINSTALLER",
        ),
        _ => bad_input("该动作不支持这个操作"),
    }
}

/// `OFFLOAD`（上传后删除本地存档）已整体下线。所有入口共用这个明确的业务错误：
/// 不创建计划/任务、不改动本地或云端任何文件。`next = REPLAN` 指引调用方重新预检
/// `CLOUD_BACKUP`（上传云备份，保留本地）。
pub(crate) fn offload_removed_error() -> ApiError {
    api_error(
        ERR_OFFLOAD_REMOVED,
        "已停用“上传后删除本地存档”。请改用云备份，本地存档会保留。",
        "REPLAN",
    )
}

pub(crate) fn not_configured_error() -> ApiError {
    api_error(
        "SAVE_NOT_CONFIGURED",
        "请先在“编辑游戏”中添加存档位置",
        "EDIT_GAME",
    )
}

/// 本地清空/备份只接受明确具有本地进度的状态；`OFFLOADED`/`MISSING`/`UNKNOWN` 不能被
/// 普通操作悄悄降级为 `LOCAL`。
pub(crate) fn ensure_local_progress_state(save_state: SaveState, operation: &str) -> AppResult<()> {
    match save_state {
        SaveState::Local | SaveState::NewGame => Ok(()),
        SaveState::Offloaded | SaveState::Missing => Err(api_error(
            "SAVE_OFFLOADED",
            format!("本地进度状态为仅云端/缺失，不能直接{operation}；请先恢复或重新核对本地存档"),
            "RESTORE_FROM_CLOUD",
        )),
        SaveState::Unknown => Err(api_error(
            "SAVE_STATE_UNKNOWN",
            format!("本地进度状态尚未核对，不能直接{operation}；请先检查存档位置"),
            "CHECK_PATH",
        )),
        SaveState::NotConfigured => Err(not_configured_error()),
    }
}

pub(crate) fn ensure_only_options(options: &Value, allowed: &[&str]) -> AppResult<()> {
    let Some(map) = options.as_object() else {
        return Err(bad_input("options 必须是 JSON 对象"));
    };
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(bad_input(format!(
                "该动作不接受 options.{key}；不支持任意路径、清理范围或目标目录"
            )));
        }
    }
    Ok(())
}

pub(crate) fn scan_fingerprint(scanned: &ScannedSave) -> String {
    files_fingerprint(scanned.files.iter().map(|file| {
        (
            file.root_id.as_str(),
            file.path.as_str(),
            file.size,
            file.sha256.as_str(),
        )
    }))
}

pub(crate) fn files_fingerprint<'file>(
    files: impl Iterator<Item = (&'file str, &'file str, u64, &'file str)>,
) -> String {
    let mut lines: Vec<String> = files
        .map(|(root, path, size, digest)| format!("{root}/{path}\t{size}\t{digest}"))
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

pub(crate) fn kind_key(kind: RootKind) -> &'static str {
    match kind {
        RootKind::Directory => "DIRECTORY",
        RootKind::File => "FILE",
    }
}

/// 登记根集（rootId + 类型 + 规范化路径）的摘要。受理时用它确认“预检之后没换过存档位置”。
pub(crate) fn roots_digest(roots: &[SaveRoot]) -> String {
    let mut lines: Vec<String> = roots
        .iter()
        .map(|root| {
            format!(
                "{}\t{}\t{}",
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path)
            )
        })
        .collect();
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

/// 快照根目录：`dataDir/snapshots`（仅本地受管快照；不是网盘缓存）。
pub(crate) fn snapshots_root(data_dir: &Path) -> PathBuf {
    data_dir.join("snapshots")
}

pub(crate) fn snapshot_dir(data_dir: &Path, game_id: &str, snapshot_id: &str) -> PathBuf {
    snapshots_root(data_dir).join(game_id).join(snapshot_id)
}

pub(crate) fn previews_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("actions").join("previews")
}

pub(crate) fn staging_dir(data_dir: &Path, preview_id: &str) -> PathBuf {
    data_dir.join("staging").join(preview_id)
}

pub(crate) fn recovery_dir(data_dir: &Path, game_id: &str) -> PathBuf {
    data_dir.join("recovery").join(game_id)
}

pub(crate) fn cloud_backup_task_dir(data_dir: &Path, task_id: &str) -> PathBuf {
    data_dir.join("staging").join("cloud-backup").join(task_id)
}

pub(crate) fn next_step_id(steps: &[StepRecord], base: &str) -> String {
    let prefix = format!("{base}-");
    let count = steps
        .iter()
        .filter(|step| step.step_id == base || step.step_id.starts_with(&prefix))
        .count();
    format!("{base}-{}", count + 1)
}
