pub mod actions;
mod artwork;
pub mod cloud;
mod commands;
pub mod embedded_openlist;
mod external_openlist;
mod error;
pub mod game_delete;
pub mod jobs;
mod models;
mod path_policy;
mod persistence;
pub mod platform;
mod playtime;
mod process;
pub mod saves;
mod service;
pub mod storage;

use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};

pub use error::{ApiError, ApiResponse, AppResult};
pub use service::AppService;

pub struct AppState {
    /// 动作线程与 Tauri 命令共享同一个服务；线程只在写回 `library.json` 状态或启动游戏时短暂加锁。
    pub service: Arc<Mutex<AppService>>,
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .setup(|app| {
            let service = AppService::open_default().map_err(std::io::Error::other)?;
            app.manage(AppState {
                service: Arc::new(Mutex::new(service)),
            });
            let recovered_events = {
                let state = app.state::<AppState>();
                let service = state.service.lock().expect("startup state lock");
                service.recover_task_events()
            };
            for event in recovered_events {
                let _ = app.emit("taskChanged", event);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap,
            commands::list_games,
            commands::get_game,
            commands::begin_edit,
            commands::cancel_edit,
            commands::pick_local,
            commands::preview_artwork,
            commands::save_game,
            commands::unlink_game,
            commands::launch_game,
            commands::open_location,
            commands::get_task,
            commands::get_request,
            commands::plan_action,
            commands::start_action,
            commands::resume_task,
            commands::cancel_task,
            commands::list_recovery_items,
            commands::list_snapshots,
            commands::connect_storage,
            commands::check_storage,
            commands::disconnect_storage,
            commands::list_cloud_snapshots,
            commands::list_cloud_games,
            commands::adopt_cloud_game,
            commands::start_embedded_openlist,
            commands::finish_embedded_openlist,
            commands::open_embedded_openlist,
            commands::pick_delete_target,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build GameHub")
        .run(|_app_handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                embedded_openlist::stop_managed();
            }
        });
}
