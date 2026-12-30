pub mod actions;
mod artwork;
mod auto_backup;
pub mod cloud;
mod commands;
mod drop_intake;
pub mod embedded_openlist;
mod error;
mod external_openlist;
pub mod game_delete;
mod game_media;
mod game_rules;
mod gamepad;
pub mod jobs;
mod models;
mod path_policy;
mod persistence;
pub mod platform;
mod playtime;
mod process;
pub mod saves;
mod service;
mod snapshot_marks;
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
            // Starting OpenList (and probing the port) must never hold up the first window.
            // Spawn it in the background after the app state is ready.
            let shared_service = app.state::<AppState>().service.clone();
            let data_dir = shared_service
                .lock()
                .map(|service| service.data_dir.clone())
                .unwrap_or_default();
            if !data_dir.as_os_str().is_empty() {
                std::thread::spawn(move || crate::external_openlist::ensure_started(&data_dir));
            }
            let handle = app.handle().clone();
            storage::on_cooldown(move |millis| {
                let _ = handle.emit("cloudCooldown", millis);
            });
            gamepad::spawn(app.handle().clone());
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
            gamepad::current_gamepad,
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
            commands::terminate_game,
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
            commands::list_cloud_game_candidates,
            commands::inspect_cloud_game,
            commands::open_external_url,
            commands::fetch_latest_release,
            commands::lookup_game_rule,
            commands::register_suggested_root,
            commands::register_program_path,
            commands::discover_save_candidates,
            commands::get_game_media,
            commands::fetch_game_media,
            commands::get_process_statuses,
            commands::get_play_history,
            commands::get_auto_backup,
            commands::set_auto_backup,
            commands::prepare_auto_backup,
            commands::list_snapshot_marks,
            commands::set_snapshot_mark,
            commands::create_auto_backup_after_exit,
            commands::list_auto_backup_queue,
            commands::attach_auto_backup_task,
            commands::delete_cloud_snapshot,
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
