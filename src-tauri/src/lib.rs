mod artwork;
mod commands;
mod error;
pub mod jobs;
mod models;
mod path_policy;
mod persistence;
pub mod platform;
mod process;
pub mod saves;
mod service;
pub mod storage;

use std::sync::Mutex;
use tauri::{Emitter, Manager};

pub use error::{ApiError, ApiResponse, AppResult};
pub use service::AppService;

pub struct AppState {
    pub service: Mutex<AppService>,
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
                service: Mutex::new(service),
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
        ])
        .run(tauri::generate_context!())
        .expect("failed to run GameHub");
}
