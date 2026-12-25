use crate::error::{ApiError, ApiResponse, AppResult};
use crate::models::*;
use crate::{AppService, AppState};
use tauri::State;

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
