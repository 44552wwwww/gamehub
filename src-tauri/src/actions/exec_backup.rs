//! BACKUP：本地受管快照
//!
use super::*;

pub(crate) fn execute_backup(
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
    let Some(snapshot_id) = log
        .accepted
        .options
        .get("snapshotId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            bad_input("计划缺少有效的 snapshotId，请重新预检"),
            emit,
        );
    };
    let data_dir = read_data_dir(service)?;
    let completed = log
        .steps
        .iter()
        .rev()
        .find(|step| step.kind == KIND_BACKUP && step.status == StepStatus::Completed);
    if completed.is_some() {
        // 重启后只核对已生成的快照，不重做打包。
        if let Err(error) = verify_local_snapshot(&data_dir, &game_id, &snapshot_id) {
            return finish_failed_with(store, task_id, error, emit);
        }
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        if stored.save_state == SaveState::NewGame {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        return finish_succeeded(store, task_id, emit);
    }

    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if let Err(error) = ensure_local_progress_state(stored.save_state, "备份本地存档") {
        return finish_failed_with(store, task_id, error, emit);
    }
    if stored.roots.is_empty() {
        return finish_failed_with(store, task_id, not_configured_error(), emit);
    }
    let step_id = next_step_id(&log.steps, "backup-snapshot");
    let intent = json!({
        "snapshotId": snapshot_id,
        "gameId": game_id,
        "localOnly": true,
        "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
    });
    begin_step(store, task_id, &step_id, KIND_BACKUP, intent, emit)?;
    let meta = SnapshotMeta {
        game_id: game_id.clone(),
        game_name: stored.name.clone(),
        snapshot_id: snapshot_id.clone(),
        parent_id: None,
        created_at: Some(now_local_rfc3339()),
    };
    let limits = SaveLimits::default();
    let output_dir = snapshot_dir(&data_dir, &game_id, &snapshot_id);
    match create_snapshot(&stored.roots, &meta, &output_dir, &limits) {
        Ok(package) => {
            let outcome = StepOutcome {
                retained_items: vec![snapshot_id.clone()],
                detail: Some(json!({
                    "localOnly": true,
                    "snapshotId": snapshot_id,
                    "snapshotDir": format!("snapshots/{game_id}/{snapshot_id}"),
                    "fileCount": package.file_count,
                    "totalBytes": package.total_bytes,
                    "archiveSha256": package.archive_sha256,
                    "manifestSha256": package.manifest_sha256,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            if stored.save_state == SaveState::NewGame {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Local) {
                    return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
                }
            }
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["CREATE_SNAPSHOT".to_owned()],
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}
