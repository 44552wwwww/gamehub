//! UNDO_CLEAR：用恢复包还原本地存档
//!
use super::*;

pub(crate) fn execute_undo(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let data_dir = read_data_dir(service)?;
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let completed = log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_UNDO && step.status == StepStatus::Completed);
    if completed {
        if stored.save_state != SaveState::Local {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }
    let Some(recovery_id) = log
        .accepted
        .options
        .get("recoveryId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            bad_input("计划缺少 options.recoveryId，请重新预检"),
            emit,
        );
    };
    let token = match RecoveryToken::parse(&recovery_id) {
        Ok(token) => token,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "撤销清空") {
        return finish_failed_with(store, task_id, error, emit);
    }
    let bundle = match find_recovery_bundle(&data_dir, &game_id, token.as_str()) {
        Ok(bundle) => bundle,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if bundle.record.undone_at.is_some() {
        return finish_failed_with(store, task_id, recovery_already_used(), emit);
    }
    if !recovery_roots_match(&bundle.record, &stored.roots) {
        return finish_failed_with(store, task_id, recovery_target_changed(), emit);
    }
    if let Err(error) = verify_recovery_bundle_files(&bundle) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let step_id = next_step_id(&log.steps, "undo-clear-restore");
    let recovery_root = recovery_dir(&data_dir, &game_id);
    let intent = json!({
        "recoveryId": token.as_str(),
        "recoveryRoot": recovery_root.to_string_lossy(),
        "gameId": game_id,
    });
    begin_step(store, task_id, &step_id, KIND_UNDO, intent, emit)?;
    match undo_clear(&recovery_root, &token) {
        Ok(result) => {
            let outcome = StepOutcome {
                restored_files: result.restored_files,
                detail: Some(json!({
                    "recoveryId": token.as_str(),
                    "restoredFiles": result.restored_files,
                    "restoredBytes": result.restored_bytes,
                    "alreadyPresentFiles": result.already_present_files,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if stored.save_state != SaveState::Local {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                    return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
                }
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["UNDO_CLEAR".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}
