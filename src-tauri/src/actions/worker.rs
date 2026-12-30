//! 后台执行入口与任务记账（begin_step / finish_* / spawn_*）
//!
use super::*;

/// 后台线程跑一个新受理的任务；`emit` 收到的每个事件都应转发为 `taskChanged`。
pub fn run_action_task(
    service: &Arc<Mutex<AppService>>,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let store = match lock_service(service).and_then(|guard| guard.job_store()) {
        Ok(store) => store,
        Err(_) => return,
    };
    let log = match store.get_task_log(task_id) {
        Ok(log) => log,
        Err(_) => return,
    };
    if log.task.state != TaskState::Accepted {
        return;
    }
    // 原子认领：即便同一个任务被误启动两次，也只有一个线程能把 ACCEPTED 切到 RUNNING。
    match store.transition_state(task_id, TaskState::Running, Utc::now()) {
        Ok(event) => emit(event),
        Err(_) => return,
    }
    let result = execute_action(service, &store, task_id, emit);
    if let Err(error) = result {
        handle_unexpected_error(&store, task_id, error, emit);
    }
    if let Ok(final_log) = store.get_task_log(task_id) {
        if final_log.task.state == TaskState::Finished {
            cleanup_task_assets(service, &store, task_id);
        }
    }
}

/// 后台线程跑 `resumeTask`：先核对在途步骤，再只执行尚未完成的必要安全步骤。
pub fn resume_action_task(
    service: &Arc<Mutex<AppService>>,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let Ok(guard) = lock_service(service) else {
        return;
    };
    let store = match guard.job_store() {
        Ok(store) => store,
        Err(_) => return,
    };
    let log = match store.get_task_log(task_id) {
        Ok(log) => log,
        Err(_) => return,
    };
    if !matches!(log.task.state, TaskState::Checking | TaskState::WaitingUser) {
        return;
    }
    if ensure_worker_idle(&store).is_err() {
        return;
    }
    let Ok(event) = store.transition_state(task_id, TaskState::Running, Utc::now()) else {
        return;
    };
    drop(guard);
    emit(event);
    let result = (|| -> AppResult<()> {
        // 旧 OFFLOAD 任务绝不进入通用核对/执行链（那里会读 OFFLOAD 步骤并可能走向删除）。
        // 直接安全失败：不调用删除、不重发上传、不改动本地存档或云端对象。
        if log.accepted.action == JobAction::Offload {
            return retire_legacy_offload_task(&store, task_id, emit);
        }
        verify_open_steps(service, &store, task_id, emit)?;
        let after = store.get_task_log(task_id)?;
        if after.task.state == TaskState::Finished {
            return Ok(());
        }
        execute_action(service, &store, task_id, emit)
    })();
    if let Err(error) = result {
        handle_unexpected_error(&store, task_id, error, emit);
    }
    if let Ok(final_log) = store.get_task_log(task_id) {
        if final_log.task.state == TaskState::Finished {
            cleanup_task_assets(service, &store, task_id);
        }
    }
}

/// 在独立线程运行新任务；Tauri 命令用它 + `app.emit("taskChanged", ...)`。
pub fn spawn_task_worker<F>(
    service: Arc<Mutex<AppService>>,
    task_id: String,
    emit: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(TaskChangedEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("gamehub-action".to_owned())
        .spawn(move || {
            let mut sink = emit;
            run_action_task(&service, &task_id, &mut sink);
        })
}

/// 在独立线程运行 `resumeTask` 的核对/剩余步骤。
pub fn spawn_resume_worker<F>(
    service: Arc<Mutex<AppService>>,
    task_id: String,
    emit: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(TaskChangedEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("gamehub-resume".to_owned())
        .spawn(move || {
            let mut sink = emit;
            resume_action_task(&service, &task_id, &mut sink);
        })
}

pub(crate) fn handle_unexpected_error(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) {
    let Ok(log) = store.get_task_log(task_id) else {
        return;
    };
    if log.task.state == TaskState::Finished {
        return;
    }
    if let Some(step) = log
        .steps
        .iter()
        .find(|step| step.status == StepStatus::Intent)
    {
        let outcome = StepOutcome {
            failed_items: vec!["UNEXPECTED_ERROR".to_owned()],
            ..StepOutcome::default()
        };
        if let Ok(event) = store.fail_step_with(task_id, &step.step_id, outcome, error, Utc::now())
        {
            emit(event);
            if let Ok(event) = store.finish_task(task_id, TaskOutcome::Failed, Utc::now()) {
                emit(event);
            }
        }
    } else if let Ok(event) = store.mark_waiting_user(task_id, error, Utc::now()) {
        emit(event);
    }
}

pub(crate) fn cleanup_task_assets(service: &Arc<Mutex<AppService>>, store: &JobStore, task_id: &str) {
    let Ok(log) = store.get_task_log(task_id) else {
        return;
    };
    // 旧 OFFLOAD 任务即使结束也不清理其本地冻结包（只读保留，可能仍可用于人工恢复核对），
    // 更不会触碰云端对象。
    if log.accepted.action == JobAction::Offload {
        return;
    }
    if log.accepted.action == JobAction::CloudBackup {
        if log.task.state == TaskState::Finished && log.task.error.is_none() {
            let data_dir = match lock_service(service) {
                Ok(guard) => guard.data_dir.clone(),
                Err(_) => return,
            };
            let _ = fs::remove_dir_all(cloud_backup_task_dir(&data_dir, task_id));
        }
        return;
    }
    if !matches!(
        log.accepted.action,
        JobAction::Restore | JobAction::RestoreAndLaunch
    ) {
        return;
    }
    let Some(preview_id) = log
        .accepted
        .options
        .get("previewId")
        .and_then(Value::as_str)
    else {
        return;
    };
    let data_dir = match lock_service(service) {
        Ok(guard) => guard.data_dir.clone(),
        Err(_) => return,
    };
    cleanup_preview(&data_dir, preview_id);
}

pub(crate) fn begin_step(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    kind: &str,
    intent: Value,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.begin_step(task_id, step_id, kind, Some(intent), Utc::now())?;
    emit(event);
    Ok(())
}

pub(crate) fn complete_step(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    outcome: StepOutcome,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.complete_step(task_id, step_id, outcome, Utc::now())?;
    emit(event);
    Ok(())
}

pub(crate) fn finish_succeeded(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.finish_task(task_id, TaskOutcome::Succeeded, Utc::now())?;
    emit(event);
    Ok(())
}

pub(crate) fn finish_failed(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.finish_task(task_id, TaskOutcome::Failed, Utc::now())?;
    emit(event);
    Ok(())
}

pub(crate) fn finish_failed_with(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

pub(crate) fn fail_step_then_finish(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    outcome: StepOutcome,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.fail_step_with(task_id, step_id, outcome, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

pub(crate) fn mark_waiting_user(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    Ok(())
}

pub(crate) fn state_persist_error(error: &ApiError) -> ApiError {
    api_error(
        ERR_STATE_PERSIST_FAILED,
        format!(
            "存档文件已处理，但游戏状态保存失败：{}。请检查磁盘和权限后继续核对。",
            error.message
        ),
        "RETRY_TASK",
    )
}

pub(crate) fn persist_save_state(
    service: &Arc<Mutex<AppService>>,
    game_id: &str,
    save_state: SaveState,
) -> AppResult<()> {
    let mut guard = lock_service(service)?;
    guard.update_save_state(game_id, save_state)?;
    Ok(())
}

pub(crate) fn read_stored_game(service: &Arc<Mutex<AppService>>, game_id: &str) -> AppResult<StoredGame> {
    let guard = lock_service(service)?;
    guard.stored_game(game_id)
}

pub(crate) fn read_data_dir(service: &Arc<Mutex<AppService>>) -> AppResult<PathBuf> {
    Ok(lock_service(service)?.data_dir.clone())
}

pub(crate) fn execute_action(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    match log.accepted.action {
        JobAction::Backup => execute_backup(service, store, task_id, emit),
        JobAction::CloudBackup => execute_cloud_backup(service, store, task_id, emit),
        JobAction::Restore | JobAction::RestoreAndLaunch => {
            execute_restore_action(service, store, task_id, emit)
        }
        JobAction::ClearLocal => execute_clear(service, store, task_id, emit),
        JobAction::UndoClear => execute_undo(service, store, task_id, emit),
        JobAction::Offload => retire_legacy_offload_task(store, task_id, emit),
        JobAction::DeleteGame => execute_delete_game(service, store, task_id, emit),
        JobAction::Uninstall => finish_failed_with(
            store,
            task_id,
            disabled_action_error(log.accepted.action),
            emit,
        ),
    }
}
