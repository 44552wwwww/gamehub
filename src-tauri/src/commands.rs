use crate::actions::{
    self, ListRecoveryItemsInput, ListRecoveryItemsResult, ListSnapshotsInput, ListSnapshotsResult,
    PlanActionInput, PlanActionView, StartActionInput, StartActionResult, TaskIdInput,
};
use crate::cloud::{
    AdoptCloudGameInput, CheckStorageInput, CloudGameInfo, ConnectStorageInput,
    DisconnectStorageInput, DisconnectStorageResult, ListCloudGameCandidatesResult,
    ListCloudGamesInput, ListCloudGamesResult, ListCloudSnapshotsInput, ListCloudSnapshotsResult,
    StorageBindingView,
};
use crate::embedded_openlist::{self, EmbeddedOpenListInfo};
use crate::error::{ApiError, ApiResponse, AppResult};
use crate::game_media::GameMediaView;
use crate::game_rules::{lookup_game_rule as lookup_local_game_rule, GameRuleLookup};
use crate::models::*;
use crate::{AppService, AppState};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PickDeleteTargetInput {
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickDeleteTargetResult {
    pub path: Option<String>,
}

fn bundled_openlist_exe(app: &AppHandle) -> AppResult<PathBuf> {
    if let Some(path) = std::env::var_os("GAMEHUB_OPENLIST_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }
    let resource_dir = app.path().resource_dir().map_err(|_| {
        ApiError::new(
            "EMBEDDED_OPENLIST_RESOURCE_UNAVAILABLE",
            "无法定位安装包资源目录，请重新安装内置 OpenList 版",
            "REINSTALL",
        )
    })?;
    let candidates = [
        resource_dir.join("openlist").join("openlist.exe"),
        resource_dir.join("openlist.exe"),
    ];
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            ApiError::new(
                "EMBEDDED_OPENLIST_NOT_BUNDLED",
                "安装包没有找到内置 OpenList，请安装完整的内置版安装包",
                "REINSTALL",
            )
        })
}

fn with_service<T>(
    state: State<'_, AppState>,
    operation: impl FnOnce(&mut AppService) -> AppResult<T>,
) -> ApiResponse<T> {
    let mut service = match state.service.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return ApiResponse::failure(ApiError::new(
                "BACKEND_UNAVAILABLE",
                "GameHub 本地后端状态异常，请重新启动应用",
                "RESTART_APP",
            ))
        }
    };
    ApiResponse::from_result(operation(&mut service))
}

#[tauri::command]
pub fn get_bootstrap(state: State<'_, AppState>, input: EmptyInput) -> ApiResponse<Bootstrap> {
    let EmptyInput {} = input;
    with_service(state, |service| service.get_bootstrap())
}

#[tauri::command]
pub fn list_games(state: State<'_, AppState>, input: EmptyInput) -> ApiResponse<ListGamesResult> {
    let EmptyInput {} = input;
    with_service(state, |service| service.list_games())
}

#[tauri::command]
pub fn get_game(state: State<'_, AppState>, input: GetGameInput) -> ApiResponse<GetGameResult> {
    with_service(state, |service| service.get_game(input))
}

#[tauri::command]
pub fn begin_edit(
    state: State<'_, AppState>,
    input: BeginEditInput,
) -> ApiResponse<BeginEditResult> {
    with_service(state, |service| service.begin_edit(input))
}

#[tauri::command]
pub fn cancel_edit(
    state: State<'_, AppState>,
    input: CancelEditInput,
) -> ApiResponse<CancelEditResult> {
    with_service(state, |service| service.cancel_edit(input))
}

#[tauri::command]
pub fn pick_local(
    state: State<'_, AppState>,
    input: PickLocalInput,
) -> ApiResponse<PickLocalResult> {
    with_service(state, |service| service.pick_local(input))
}

#[tauri::command]
pub fn preview_artwork(
    state: State<'_, AppState>,
    input: PreviewArtworkInput,
) -> ApiResponse<ArtworkPreview> {
    with_service(state, |service| service.preview_artwork(input))
}

#[tauri::command]
pub fn save_game(state: State<'_, AppState>, input: SaveGameInput) -> ApiResponse<SaveGameResult> {
    with_service(state, |service| service.save_game(input))
}

#[tauri::command]
pub fn unlink_game(
    state: State<'_, AppState>,
    input: RequestInput,
) -> ApiResponse<UnlinkGameResult> {
    with_service(state, |service| service.unlink_game(input))
}

#[tauri::command]
pub fn launch_game(
    state: State<'_, AppState>,
    input: RequestInput,
) -> ApiResponse<LaunchGameResult> {
    with_service(state, |service| service.launch_game(input))
}

#[tauri::command]
pub fn terminate_game(
    state: State<'_, AppState>,
    input: RequestInput,
) -> ApiResponse<TerminateGameResult> {
    with_service(state, |service| service.terminate_game(input))
}

#[tauri::command]
pub fn open_location(
    state: State<'_, AppState>,
    input: OpenLocationInput,
) -> ApiResponse<OpenLocationResult> {
    with_service(state, |service| service.open_location(input))
}

#[tauri::command]
pub fn get_task(state: State<'_, AppState>, input: GetTaskInput) -> ApiResponse<TaskView> {
    with_service(state, |service| service.get_task(input))
}

#[tauri::command]
pub fn get_request(
    state: State<'_, AppState>,
    input: GetRequestInput,
) -> ApiResponse<crate::jobs::RequestView> {
    with_service(state, |service| service.get_request(input))
}

#[tauri::command]
pub async fn plan_action(
    state: State<'_, AppState>,
    input: PlanActionInput,
) -> Result<ApiResponse<PlanActionView>, String> {
    let service = state.service.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let work = service
            .lock()
            .map_err(|_| backend_unavailable())
            .and_then(|mut service| service.prepare_plan(input));
        ApiResponse::from_result(work.and_then(|work| work.run()))
    })
    .await
    .unwrap_or_else(|_| ApiResponse::failure(backend_unavailable())))
}

#[tauri::command]
pub fn start_action(
    app: AppHandle,
    state: State<'_, AppState>,
    input: StartActionInput,
) -> ApiResponse<StartActionResult> {
    let accepted = {
        let mut service = match state.service.lock() {
            Ok(guard) => guard,
            Err(_) => return ApiResponse::failure(backend_unavailable()),
        };
        match service.accept_action(input) {
            Ok(accepted) => accepted,
            Err(error) => return ApiResponse::failure(error),
        }
    };
    let result = StartActionResult {
        task: accepted.task.clone(),
        request_id: accepted.request_id.clone(),
        original_request_id: accepted.original_request_id.clone(),
        created: accepted.created,
    };
    if accepted.created {
        // 已受理的任务此刻已在 jobs 目录和索引里落盘；先广播受理事件，再在后台线程执行副作用。
        let emitter = app.clone();
        let _ = emitter.emit(
            "taskChanged",
            TaskChangedEvent::from_task_view(&accepted.task),
        );
        let service: Arc<std::sync::Mutex<AppService>> = Arc::clone(&state.service);
        let task_id = accepted.task.task_id.clone();
        if actions::spawn_task_worker(service, task_id, move |event| {
            let _ = emitter.emit("taskChanged", event);
        })
        .is_err()
        {
            // 线程没能启动时任务仍停留在 ACCEPTED；重启后保守恢复为 CHECKING，不会自动重跑。
            return ApiResponse::success(result);
        }
    }
    ApiResponse::success(result)
}

#[tauri::command]
pub fn resume_task(
    app: AppHandle,
    state: State<'_, AppState>,
    input: TaskIdInput,
) -> ApiResponse<TaskView> {
    let task = {
        let mut service = match state.service.lock() {
            Ok(guard) => guard,
            Err(_) => return ApiResponse::failure(backend_unavailable()),
        };
        match service.prepare_resume(&input) {
            Ok(task) => task,
            Err(error) => return ApiResponse::failure(error),
        }
    };
    let emitter = app.clone();
    let service: Arc<std::sync::Mutex<AppService>> = Arc::clone(&state.service);
    let task_id = task.task_id.clone();
    if actions::spawn_resume_worker(service, task_id, move |event| {
        let _ = emitter.emit("taskChanged", event);
    })
    .is_err()
    {
        return ApiResponse::failure(ApiError::new(
            "WORKER_START_FAILED",
            "无法启动后台核对线程；任务仍保持原状态，可稍后重试",
            "RETRY",
        ));
    }
    ApiResponse::success(task)
}

#[tauri::command]
pub fn cancel_task(
    app: AppHandle,
    state: State<'_, AppState>,
    input: TaskIdInput,
) -> ApiResponse<TaskView> {
    let result = {
        let mut service = match state.service.lock() {
            Ok(guard) => guard,
            Err(_) => return ApiResponse::failure(backend_unavailable()),
        };
        service.cancel_task(input)
    };
    match result {
        Ok(task) => {
            let _ = app.emit("taskChanged", TaskChangedEvent::from_task_view(&task));
            ApiResponse::success(task)
        }
        Err(error) => ApiResponse::failure(error),
    }
}

#[tauri::command]
pub fn list_recovery_items(
    state: State<'_, AppState>,
    input: ListRecoveryItemsInput,
) -> ApiResponse<ListRecoveryItemsResult> {
    with_service(state, |service| service.list_recovery_items(input))
}

#[tauri::command]
pub fn list_snapshots(
    state: State<'_, AppState>,
    input: ListSnapshotsInput,
) -> ApiResponse<ListSnapshotsResult> {
    with_service(state, |service| service.list_snapshots(input))
}

static STORAGE_CONFIGURATION: Mutex<()> = Mutex::new(());

fn run_cloud_operation<T>(
    service: &Mutex<AppService>,
    configure: bool,
    operation: impl FnOnce(&Path) -> AppResult<T>,
) -> AppResult<T> {
    let _configuration =
        if configure {
            Some(STORAGE_CONFIGURATION.try_lock().map_err(|_| {
                ApiError::new("STORAGE_BUSY", "网盘连接正在变更，请稍后再试", "RETRY")
            })?)
        } else {
            None
        };
    let directory = {
        let service = service.lock().map_err(|_| backend_unavailable())?;
        service.check_ready()?;
        service.data_dir.clone()
    };
    operation(&directory)
}

async fn cloud_command<T: Send + 'static>(
    state: State<'_, AppState>,
    configure: bool,
    operation: impl FnOnce(&Path) -> AppResult<T> + Send + 'static,
) -> Result<ApiResponse<T>, String> {
    let service = state.service.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run_cloud_operation(&service, configure, operation)
    })
    .await
    .unwrap_or_else(|_| Err(backend_unavailable()));
    Ok(ApiResponse::from_result(result))
}

#[tauri::command]
pub async fn connect_storage(
    state: State<'_, AppState>,
    input: ConnectStorageInput,
) -> Result<ApiResponse<StorageBindingView>, String> {
    cloud_command(state, true, move |dir| {
        crate::cloud::connect_storage(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn check_storage(
    state: State<'_, AppState>,
    input: CheckStorageInput,
) -> Result<ApiResponse<StorageBindingView>, String> {
    cloud_command(state, true, move |dir| {
        crate::cloud::check_storage(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn disconnect_storage(
    state: State<'_, AppState>,
    input: DisconnectStorageInput,
) -> Result<ApiResponse<DisconnectStorageResult>, String> {
    cloud_command(state, true, move |dir| {
        crate::cloud::disconnect_storage(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn list_cloud_snapshots(
    state: State<'_, AppState>,
    input: ListCloudSnapshotsInput,
) -> Result<ApiResponse<ListCloudSnapshotsResult>, String> {
    cloud_command(state, false, move |dir| {
        crate::cloud::list_cloud_snapshots(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn list_cloud_games(
    state: State<'_, AppState>,
    input: ListCloudGamesInput,
) -> Result<ApiResponse<ListCloudGamesResult>, String> {
    cloud_command(state, false, move |dir| {
        crate::cloud::list_cloud_games(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn list_cloud_game_candidates(
    state: State<'_, AppState>,
    input: ListCloudGamesInput,
) -> Result<ApiResponse<ListCloudGameCandidatesResult>, String> {
    cloud_command(state, false, move |dir| {
        crate::cloud::list_cloud_game_candidates(dir, input)
    })
    .await
}

#[tauri::command]
pub async fn inspect_cloud_game(
    state: State<'_, AppState>,
    input: ListCloudSnapshotsInput,
) -> Result<ApiResponse<CloudGameInfo>, String> {
    cloud_command(state, false, move |dir| {
        crate::cloud::inspect_cloud_game(dir, input)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenExternalUrlInput {
    pub url: String,
}

#[tauri::command]
pub fn open_external_url(input: OpenExternalUrlInput) -> ApiResponse<bool> {
    // Update dialog only needs to open GameHub's own GitHub Release pages/assets.
    if !input
        .url
        .starts_with("https://github.com/44552wwwww/gamehub/releases/")
    {
        return ApiResponse::failure(ApiError::new(
            "EXTERNAL_URL_NOT_ALLOWED",
            "只能打开 GameHub 的 GitHub Release 链接",
            "CLOSE",
        ));
    }
    let opened = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", &input.url])
        .spawn()
        .is_ok();
    if opened {
        ApiResponse::success(true)
    } else {
        ApiResponse::failure(ApiError::new(
            "OPEN_BROWSER_FAILED",
            "无法打开默认浏览器，请手动访问 GitHub Release 页面",
            "RETRY",
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupGameRuleInput {
    pub program_path: String,
}

#[tauri::command]
pub async fn lookup_game_rule(input: LookupGameRuleInput) -> ApiResponse<GameRuleLookup> {
    match tauri::async_runtime::spawn_blocking(move || lookup_local_game_rule(&input.program_path))
        .await
    {
        Ok(result) => ApiResponse::success(result),
        Err(_) => ApiResponse::failure(backend_unavailable()),
    }
}

#[tauri::command]
pub fn get_play_history(state: State<'_, AppState>) -> ApiResponse<crate::playtime::PlayHistory> {
    with_service(state, AppService::get_play_history)
}

#[tauri::command]
pub fn get_process_statuses(state: State<'_, AppState>) -> ApiResponse<ProcessStatusResult> {
    with_service(state, |service| service.get_process_statuses())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameIdSettingInput {
    pub game_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAutoBackupInput {
    pub game_id: String,
    pub enabled: bool,
}

#[tauri::command]
pub fn get_auto_backup(
    state: State<'_, AppState>,
    input: GameIdSettingInput,
) -> ApiResponse<crate::auto_backup::AutoBackupSettingView> {
    with_service(state, |service| service.get_auto_backup(&input.game_id))
}

#[tauri::command]
pub fn set_auto_backup(
    state: State<'_, AppState>,
    input: SetAutoBackupInput,
) -> ApiResponse<crate::auto_backup::AutoBackupSettingView> {
    with_service(state, |service| {
        service.set_auto_backup(&input.game_id, input.enabled)
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSnapshotMarksInput {
    pub game_id: String,
}

#[tauri::command]
pub fn list_snapshot_marks(
    state: State<'_, AppState>,
    input: ListSnapshotMarksInput,
) -> ApiResponse<Vec<crate::snapshot_marks::SnapshotMark>> {
    with_service(state, |service| service.list_snapshot_marks(&input.game_id))
}

#[tauri::command]
pub fn set_snapshot_mark(
    state: State<'_, AppState>,
    input: crate::snapshot_marks::SetSnapshotMarkInput,
) -> ApiResponse<crate::snapshot_marks::SnapshotMark> {
    with_service(state, |service| service.set_snapshot_mark(input))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupAfterExitInput {
    pub game_id: String,
}

#[tauri::command]
pub fn create_auto_backup_after_exit(
    state: State<'_, AppState>,
    input: AutoBackupAfterExitInput,
) -> ApiResponse<crate::auto_backup::AutoBackupExitResult> {
    with_service(state, |service| {
        service.create_exit_auto_snapshot(&input.game_id)
    })
}

#[tauri::command]
pub fn list_auto_backup_queue(
    state: State<'_, AppState>,
) -> ApiResponse<crate::auto_backup::AutoBackupQueueView> {
    with_service(state, |service| service.list_auto_backup_queue())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachAutoBackupTaskInput {
    pub game_id: String,
    pub snapshot_id: String,
    pub request_id: String,
    pub task_id: String,
}

#[tauri::command]
pub fn attach_auto_backup_task(
    state: State<'_, AppState>,
    input: AttachAutoBackupTaskInput,
) -> ApiResponse<()> {
    with_service(state, |service| {
        service.attach_auto_backup_task(
            &input.game_id,
            &input.snapshot_id,
            &input.request_id,
            &input.task_id,
        )
    })
}

#[tauri::command]
pub async fn prepare_auto_backup(
    state: State<'_, AppState>,
    input: GameIdSettingInput,
) -> Result<ApiResponse<crate::auto_backup::AutoBackupState>, String> {
    let service = state.service.clone();
    let response = match tauri::async_runtime::spawn_blocking(move || {
        ApiResponse::from_result((|| {
            let service = service.lock().map_err(|_| backend_unavailable())?;
            service.check_ready()?;
            let stored = service.stored_game(&input.game_id)?;
            let dir = service.data_dir.clone();
            drop(service);
            crate::auto_backup::evaluate(&dir, &stored)
        })())
    })
    .await
    {
        Ok(response) => response,
        Err(_) => ApiResponse::failure(ApiError::new(
            "AUTO_BACKUP_PREPARE_FAILED",
            "检查存档变化失败，本次不会自动上传",
            "RETRY",
        )),
    };
    Ok(response)
}

#[tauri::command]
pub async fn delete_cloud_snapshot(
    state: State<'_, AppState>,
    input: crate::cloud::DeleteCloudSnapshotInput,
) -> Result<ApiResponse<crate::cloud::DeleteCloudSnapshotResult>, String> {
    let service = state.service.clone();
    let response = match tauri::async_runtime::spawn_blocking(move || {
        ApiResponse::from_result((|| {
            let service = service.lock().map_err(|_| backend_unavailable())?;
            service.check_ready()?;
            let dir = service.data_dir.clone();
            drop(service);
            crate::cloud::delete_cloud_snapshot(&dir, input)
        })())
    })
    .await
    {
        Ok(response) => response,
        Err(_) => ApiResponse::failure(ApiError::new(
            "CLOUD_DELETE_FAILED",
            "删除云端快照的后台任务异常，请刷新列表确认结果",
            "REFRESH",
        )),
    };
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterSuggestedRootInput {
    pub edit_id: String,
    pub path: String,
    pub kind: crate::models::RootKind,
}

#[tauri::command]
pub fn register_suggested_root(
    state: State<'_, AppState>,
    input: RegisterSuggestedRootInput,
) -> ApiResponse<crate::models::LocalSelection> {
    with_service(state, |service| service.register_suggested_root(input))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterProgramPathInput {
    pub edit_id: String,
    pub path: String,
}

#[tauri::command]
pub fn register_program_path(
    state: State<'_, AppState>,
    input: RegisterProgramPathInput,
) -> ApiResponse<LocalSelection> {
    with_service(state, |service| {
        service.register_program_path(&input.edit_id, &input.path)
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverSaveCandidatesInput {
    pub program_path: String,
    pub game_name: String,
}

#[tauri::command]
pub fn discover_save_candidates(
    state: State<'_, AppState>,
    input: DiscoverSaveCandidatesInput,
) -> ApiResponse<Vec<crate::game_rules::SuggestedRoot>> {
    with_service(state, |service| {
        Ok(service.discover_save_candidates(&input.program_path, &input.game_name))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetGameMediaInput {
    pub game_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchGameMediaInput {
    pub game_id: String,
    pub steam_id: u32,
}

#[tauri::command]
pub async fn get_game_media(
    state: State<'_, AppState>,
    input: GetGameMediaInput,
) -> Result<ApiResponse<GameMediaView>, String> {
    let shared = state.service.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        ApiResponse::from_result((|| {
            let service = shared.lock().map_err(|_| backend_unavailable())?;
            service.check_ready()?;
            let dir = service.data_dir.clone();
            let appearance = service.stored_game(&input.game_id)?.appearance;
            drop(service);
            crate::game_media::read_game_media(&dir, &input.game_id, &appearance)
        })())
    })
    .await
    .unwrap_or_else(|_| ApiResponse::failure(backend_unavailable())))
}

#[tauri::command]
pub async fn fetch_game_media(
    state: State<'_, AppState>,
    input: FetchGameMediaInput,
) -> Result<ApiResponse<GameMediaView>, String> {
    let service = state.service.clone();
    let shared = service.clone();
    let response = match tauri::async_runtime::spawn_blocking(move || {
        ApiResponse::from_result((|| {
            let service = service.lock().map_err(|_| backend_unavailable())?;
            service.check_ready()?;
            service.stored_game(&input.game_id)?;
            let dir = service.data_dir.clone();
            drop(service);
            crate::game_media::fetch_game_media(&dir, &input.game_id, input.steam_id)?;
            let state = shared.lock().map_err(|_| backend_unavailable())?;
            let appearance = state.stored_game(&input.game_id)?.appearance;
            drop(state);
            crate::game_media::read_game_media(&dir, &input.game_id, &appearance)
        })())
    })
    .await
    {
        Ok(response) => response,
        Err(_) => ApiResponse::failure(ApiError::new(
            "GAME_MEDIA_UNAVAILABLE",
            "暂时无法获取游戏素材，不影响添加和启动游戏",
            "CONTINUE",
        )),
    };
    Ok(response)
}

fn xml_text(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn between<'a>(value: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = value.split_once(start)?.1;
    Some(rest.split_once(end)?.0)
}

/// Fallback when GitHub's unauthenticated API quota is exhausted: the public
/// releases.atom feed is an official GitHub endpoint without that API quota.
fn atom_latest_release(client: &reqwest::blocking::Client) -> Result<serde_json::Value, String> {
    let response = client
        .get("https://github.com/44552wwwww/gamehub/releases.atom")
        .header(reqwest::header::ACCEPT, "application/atom+xml")
        .send()
        .map_err(|_| "无法连接 GitHub，请检查网络后重试".to_owned())?;
    if !response.status().is_success() {
        return Err(format!(
            "GitHub 返回错误（HTTP {}）",
            response.status().as_u16()
        ));
    }
    let xml = response
        .text()
        .map_err(|_| "GitHub 返回的数据无法解析".to_owned())?;
    let entry = between(&xml, "<entry>", "</entry>").ok_or("GitHub Release 数据不完整")?;
    let link =
        between(entry, "type=\"text/html\" href=\"", "\"").ok_or("GitHub Release 数据不完整")?;
    let tag = link
        .rsplit('/')
        .next()
        .filter(|value| !value.is_empty())
        .ok_or("GitHub Release 数据不完整")?;
    let name = between(entry, "<title>", "</title>")
        .map(xml_text)
        .unwrap_or_else(|| tag.to_owned());
    let published = between(entry, "<updated>", "</updated>").unwrap_or("");
    let html = between(entry, "type=\"html\">", "</content>")
        .map(xml_text)
        .unwrap_or_default();
    let mut plain = String::new();
    let mut in_tag = false;
    for character in html.chars() {
        match character {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                plain.push('\n');
            }
            _ if !in_tag => plain.push(character),
            _ => {}
        }
    }
    let notes = xml_text(&plain)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(serde_json::json!({
        "tag_name": tag,
        "name": name.trim(),
        "body": notes,
        "html_url": link,
        "published_at": published,
        "assets": [],
    }))
}

#[tauri::command]
pub async fn fetch_latest_release() -> Result<ApiResponse<serde_json::Value>, String> {
    let result = tauri::async_runtime::spawn_blocking(|| -> Result<serde_json::Value, String> {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(8))
            .timeout(std::time::Duration::from_secs(15))
            .user_agent(format!("GameHub/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| "无法初始化网络请求".to_owned())?;
        let api_response = client
            .get("https://api.github.com/repos/44552wwwww/gamehub/releases/latest")
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send();
        if let Ok(response) = api_response {
            if response.status().is_success() {
                if let Ok(value) = response.json::<serde_json::Value>() {
                    return Ok(value);
                }
            }
        }
        atom_latest_release(&client)
    })
    .await;
    let result = match result {
        Ok(result) => result,
        Err(_) => Err("检查更新的后台任务异常，请重试".to_owned()),
    };
    Ok(match result {
        Ok(data) => ApiResponse::success(data),
        Err(message) => {
            ApiResponse::failure(ApiError::new("UPDATE_CHECK_FAILED", &message, "RETRY"))
        }
    })
}

#[tauri::command]
pub async fn adopt_cloud_game(
    state: State<'_, AppState>,
    input: AdoptCloudGameInput,
) -> Result<ApiResponse<GameDetail>, String> {
    let service = state.service.clone();
    cloud_command(state, true, move |dir| {
        let binding_id = service
            .lock()
            .map_err(|_| backend_unavailable())?
            .validate_cloud_adoption(&input)?;
        let manifest = crate::cloud::read_cloud_manifest(
            dir,
            Some(&binding_id),
            input.game_id.trim(),
            &input.snapshot_id,
        )?;
        let mut service = service.lock().map_err(|_| backend_unavailable())?;
        service.finish_cloud_adoption(input, &binding_id, manifest)
    })
    .await
}

async fn embedded_command(
    app: AppHandle,
    state: State<'_, AppState>,
    operation: fn(&Path, &Path) -> AppResult<EmbeddedOpenListInfo>,
) -> Result<ApiResponse<EmbeddedOpenListInfo>, String> {
    cloud_command(state, true, move |dir| {
        operation(dir, &bundled_openlist_exe(&app)?)
    })
    .await
}

#[tauri::command]
pub async fn start_embedded_openlist(
    app: AppHandle,
    state: State<'_, AppState>,
    input: EmptyInput,
) -> Result<ApiResponse<EmbeddedOpenListInfo>, String> {
    let EmptyInput {} = input;
    embedded_command(app, state, embedded_openlist::start_embedded).await
}

#[tauri::command]
pub async fn finish_embedded_openlist(
    app: AppHandle,
    state: State<'_, AppState>,
    input: EmptyInput,
) -> Result<ApiResponse<EmbeddedOpenListInfo>, String> {
    let EmptyInput {} = input;
    embedded_command(app, state, embedded_openlist::finish_embedded).await
}

#[tauri::command]
pub async fn open_embedded_openlist(
    app: AppHandle,
    state: State<'_, AppState>,
    input: EmptyInput,
) -> Result<ApiResponse<EmbeddedOpenListInfo>, String> {
    let EmptyInput {} = input;
    embedded_command(app, state, embedded_openlist::open_ui).await
}

#[tauri::command]
pub fn pick_delete_target(input: PickDeleteTargetInput) -> ApiResponse<PickDeleteTargetResult> {
    let picked = match input.kind.as_str() {
        "UNINSTALLER" => rfd::FileDialog::new()
            .set_title("选择此游戏的官方卸载程序")
            .add_filter("游戏卸载程序", &["exe", "com", "bat", "cmd"])
            .pick_file(),
        "INSTALL_DIRECTORY" => rfd::FileDialog::new()
            .set_title("选择此游戏专属的安装目录（将只读列出其中文件）")
            .pick_folder(),
        _ => {
            return ApiResponse::failure(ApiError::new(
                "INVALID_DELETE_PICK_KIND",
                "删除游戏路径选择类型无效",
                "CHOOSE_ANOTHER",
            ))
        }
    };
    ApiResponse::from_result(Ok(PickDeleteTargetResult {
        path: picked.map(|path| path.to_string_lossy().into_owned()),
    }))
}

fn backend_unavailable() -> ApiError {
    ApiError::new(
        "BACKEND_UNAVAILABLE",
        "GameHub 本地后端状态异常，请重新启动应用",
        "RESTART_APP",
    )
}
