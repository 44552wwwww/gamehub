//! RESTORE / RESTORE_AND_LAUNCH：从本地快照或已校验云端缓存恢复
//!
use super::*;

pub(crate) fn is_rollback_incomplete(error: &ApiError) -> bool {
    matches!(
        error.code.as_str(),
        code if code == save_codes::RESTORE_ROLLBACK_FAILED
            || code == save_codes::RESTORE_RECOVERY_REQUIRED
            || code == save_codes::RESTORE_JOURNAL_FAILED
    )
}

pub(crate) fn execute_restore_action(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    let action = log.accepted.action;
    let game_id = log.accepted.game_id.clone();
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    if log
        .steps
        .iter()
        .rev()
        .any(|step| step.kind == KIND_RESTORE && step.status == StepStatus::Completed)
    {
        // 步骤结果已落盘但进程在状态写回前中断：重启后写 saveState 前必须重新核对最终文件事实。
        return finish_restore_remaining(service, store, task_id, action, &game_id, true, emit);
    }

    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let options = log.accepted.options.clone();
    let Some(preview_id) = options
        .get("previewId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            preview_error("计划缺少有效的恢复预览标识，请重新预检"),
            emit,
        );
    };
    let Some(preview_digest) = options
        .get("previewDigest")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return finish_failed_with(
            store,
            task_id,
            preview_error("计划缺少恢复预览摘要，请重新预检"),
            emit,
        );
    };
    if let Err(error) = read_stored_game(service, &game_id) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let preview = match load_restore_preview(&data_dir, &preview_id, &preview_digest) {
        Ok(preview) => preview,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let staged_result = if let Some(binding_id) = options
        .get("cloudBindingId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        emit(store.update_progress(task_id, "VERIFYING", 0, 0, Utc::now())?);
        let snapshot_id = options
            .get("cloudSnapshotId")
            .and_then(Value::as_str)
            .filter(|value| is_safe_segment(value))
            .map(str::to_owned);
        match snapshot_id {
            Some(snapshot_id) => ensure_staged_cloud_snapshot(
                &data_dir,
                &game_id,
                &preview_id,
                &preview,
                binding_id,
                &snapshot_id,
            ),
            None => Err(preview_error("计划缺少有效的云端快照标识，请重新预检")),
        }
    } else {
        ensure_staged_snapshot(&data_dir, &game_id, &preview_id, &preview)
    };
    let staged = match staged_result {
        Ok(staged) => staged,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    emit(store.update_progress(task_id, "RESTORING", 0, 0, Utc::now())?);
    let step_id = next_step_id(&log.steps, "restore-files");
    let rollback_dir = data_dir.join("rollback").join(task_id);
    let intent = json!({
        "previewId": preview_id,
        "snapshotId": preview.snapshot_id,
        "rollbackDir": rollback_dir.to_string_lossy(),
        "itemCount": preview.items.len(),
    });
    begin_step(store, task_id, &step_id, KIND_RESTORE, intent, emit)?;
    match execute_restore(&preview, &staged, &rollback_dir) {
        Ok(outcome) => {
            let retained: Vec<String> = outcome
                .backups
                .iter()
                .map(|backup| backup.archive_path.clone())
                .collect();
            let step_outcome = StepOutcome {
                retained_items: retained,
                removed_bytes: outcome.removed_bytes,
                restored_files: outcome.restored_files,
                detail: Some(json!({
                    "restoreId": outcome.restore_id,
                    "snapshotId": outcome.snapshot_id,
                    "createdFiles": outcome.created_files,
                    "replacedFiles": outcome.replaced_files,
                    "deletedFiles": outcome.deleted_files,
                    "unchangedFiles": outcome.unchanged_files,
                    "restoredBytes": outcome.restored_bytes,
                    "removedBytes": outcome.removed_bytes,
                    "backupDir": rollback_dir.to_string_lossy(),
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, step_outcome, emit)?;
            // 刚由 execute_restore 内部核对过恢复结果，这里不重复全量哈希；状态写回后即成功。
            finish_restore_remaining(service, store, task_id, action, &game_id, false, emit)
        }
        Err(error) if is_rollback_incomplete(&error) => {
            // 目标可能部分改动或回滚未完成：保留步骤意图与回滚日志，等 resumeTask 先核对/回滚。
            mark_waiting_user(store, task_id, error, emit)
        }
        Err(error) => {
            let outcome = StepOutcome {
                failed_items: vec!["RESTORE_FILES".to_owned()],
                detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                ..StepOutcome::default()
            };
            fail_step_then_finish(store, task_id, &step_id, outcome, error, emit)
        }
    }
}

pub(crate) fn finish_restore_remaining(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    action: JobAction,
    game_id: &str,
    verify_final: bool,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    if verify_final {
        // 重启后已标记 Completed 的恢复步骤：只读核对目标文件仍等于清单，绝不重放恢复。
        let verified = (|| -> AppResult<()> {
            let data_dir = read_data_dir(service)?;
            let log = store.get_task_log(task_id)?;
            let preview = restore_preview_from_task(&data_dir, &log.accepted.options)?;
            verify_committed_restore_facts(&data_dir, game_id, &preview, &log.accepted.options)
        })();
        if let Err(error) = verified {
            return fail_completed_restore_verification(store, task_id, error, emit);
        }
    }
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    if stored.save_state != SaveState::Local {
        if let Err(error) = persist_save_state(service, game_id, SaveState::Local) {
            return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
        }
    }
    if action == JobAction::Restore {
        return finish_succeeded(store, task_id, emit);
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_LAUNCH && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let step_id = next_step_id(&log.steps, "launch-game");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_LAUNCH,
        json!({ "gameId": game_id }),
        emit,
    )?;
    let launched = {
        let mut guard = match lock_service(service) {
            Ok(guard) => guard,
            Err(error) => {
                let outcome = StepOutcome {
                    failed_items: vec!["LAUNCH".to_owned()],
                    launch_state: Some("NOT_LAUNCHED".to_owned()),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        };
        guard.launch_registered(&stored)
    };
    match launched {
        Ok(result) => {
            let outcome = StepOutcome {
                launch_state: Some("LAUNCHED".to_owned()),
                detail: Some(json!({ "pid": result.pid, "processState": "RUNNING" })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => {
            let launch_error = api_error(
                ERR_LAUNCH_FAILED,
                format!("存档已恢复，游戏未启动：{}", error.message),
                "RETRY_LAUNCH_ONLY",
            )
            .with_task_id(Some(task_id.to_owned()));
            let outcome = StepOutcome {
                failed_items: vec!["LAUNCH".to_owned()],
                launch_state: Some("NOT_LAUNCHED".to_owned()),
                detail: Some(json!({
                    "restored": true,
                    "launched": false,
                    "retry": "LAUNCH_ONLY",
                })),
                ..StepOutcome::default()
            };
            let event =
                store.fail_step_with(task_id, &step_id, outcome, launch_error, Utc::now())?;
            emit(event);
            let event = store.finish_task(task_id, TaskOutcome::Partial, Utc::now())?;
            emit(event);
            Ok(())
        }
    }
}
