//! CLEAR_LOCAL：清空本地存档并生成可撤销恢复包
//!
use super::*;

pub(crate) fn execute_clear(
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
    let completed = log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_CLEAR && step.status == StepStatus::Completed);
    if completed {
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        if stored.save_state != SaveState::NewGame {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::NewGame) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "清空本地存档") {
        return finish_failed_with(store, task_id, error, emit);
    }
    if stored.roots.is_empty() {
        return finish_failed_with(store, task_id, not_configured_error(), emit);
    }
    let limits = SaveLimits::default();
    let scanned = match scan_roots(&stored.roots, &limits) {
        Ok(scanned) => scanned,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if log.accepted.target_fingerprint.as_deref() != Some(scan_fingerprint(&scanned).as_str())
        || log
            .accepted
            .options
            .get("rootsDigest")
            .and_then(Value::as_str)
            != Some(roots_digest(&stored.roots).as_str())
    {
        let error = api_error(
            "PLAN_TARGET_CHANGED",
            "存档已变化，未清空任何文件，请重新预检",
            "REPLAN",
        );
        return finish_failed_with(store, task_id, error, emit);
    }
    let step_id = next_step_id(&log.steps, "clear-local-files");
    let recovery_root = recovery_dir(&data_dir, &game_id);
    let intent = json!({
        "gameId": game_id,
        "recoveryRoot": recovery_root.to_string_lossy(),
        "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
    });
    begin_step(store, task_id, &step_id, KIND_CLEAR, intent, emit)?;
    let mut probe = ExclusiveOpenProbe;
    match clear_scanned(&stored.roots, &recovery_root, &limits, &mut probe, scanned) {
        Ok(result) => {
            let token = result.token.as_str().to_owned();
            // 侧车只是把令牌关联到任务，失败也不影响 recovery.json 记录的撤销能力。
            let _ = write_recovery_sidecar(&result.backup_dir, task_id, &game_id);
            let outcome = StepOutcome {
                retained_items: vec![token.clone()],
                removed_bytes: result.cleared_bytes,
                detail: Some(json!({
                    "recoveryId": token,
                    "gameId": game_id,
                    "clearedFiles": result.cleared_files,
                    "clearedBytes": result.cleared_bytes,
                    "recoveryDir": format!("recovery/{game_id}/{token}"),
                    "restorable": true,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if let Err(error) = persist_save_state(service, &game_id, SaveState::NewGame) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["CLEAR_LOCAL".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}
