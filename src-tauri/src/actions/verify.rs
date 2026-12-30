//! 重启后的核对：只读/必要回滚，绝不盲重放副作用
//!
use super::*;

pub(crate) fn verify_open_steps(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    loop {
        let log = store.get_task_log(task_id)?;
        if log.task.state == TaskState::Finished {
            return Ok(());
        }
        let Some(step) = log
            .steps
            .iter()
            .find(|step| step.status == StepStatus::Intent)
            .cloned()
        else {
            return Ok(());
        };
        verify_open_step(service, store, &log, &step, emit)?;
        let after = store.get_task_log(task_id)?;
        let still_open = after
            .steps
            .iter()
            .any(|item| item.step_id == step.step_id && item.status == StepStatus::Intent);
        if still_open || after.task.state == TaskState::WaitingUser {
            return Ok(());
        }
    }
}

pub(crate) fn fail_open_step_unknown(
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    message: impl Into<String>,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
        format!("{}；不会自动重做这一步", message.into()),
        "REPLAN",
    )
    .with_task_id(Some(log.task.task_id.clone()));
    let outcome = StepOutcome {
        failed_items: vec!["UNVERIFIED".to_owned()],
        ..StepOutcome::default()
    };
    let event =
        store.fail_step_with(&log.task.task_id, &step.step_id, outcome, error, Utc::now())?;
    emit(event);
    finish_failed(store, &log.task.task_id, emit)
}

pub(crate) fn verify_open_step(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let task_id = log.task.task_id.clone();
    let game_id = log.accepted.game_id.clone();
    // 防御：任何旧 OFFLOAD 的步骤核对请求都只做安全失败，不读取其冻结包、不调用回读
    // 之外的任何操作，更不会删除本地文件或写入 saveState=OFFLOADED。
    if log.accepted.action == JobAction::Offload {
        return retire_legacy_offload_task(store, &task_id, emit);
    }
    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => {
            return mark_waiting_user(store, &task_id, error, emit);
        }
    };
    let intent = step.intent.clone().unwrap_or(Value::Null);
    match step.kind.as_str() {
        KIND_BACKUP => {
            let snapshot_id = intent
                .get("snapshotId")
                .and_then(Value::as_str)
                .unwrap_or("");
            match verify_local_snapshot(&data_dir, &game_id, snapshot_id) {
                Ok(info) => {
                    let outcome = StepOutcome {
                        retained_items: vec![info.snapshot_id.clone()],
                        detail: Some(json!({
                            "localOnly": true,
                            "snapshotId": info.snapshot_id,
                            "fileCount": info.file_count,
                            "totalBytes": info.total_bytes,
                            "archiveSha256": info.archive_sha256,
                            "manifestSha256": info.manifest_sha256,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("重启后核对备份快照未通过：{}", error.message),
                    emit,
                ),
            }
        }
        KIND_CLEAR => {
            let recovery_root = intent
                .get("recoveryRoot")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| recovery_dir(&data_dir, &game_id));
            let stored = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取游戏登记：{}", error.message),
                        emit,
                    );
                }
            };
            let bundles = scan_recovery_bundles(&recovery_root);
            let mut bundle = bundles
                .iter()
                .find(|bundle| {
                    bundle
                        .sidecar
                        .as_ref()
                        .map(|sidecar| sidecar.task_id == task_id)
                        .unwrap_or(false)
                })
                .cloned();
            if bundle.is_none() {
                // 先按时间和根集选候选包，关联任务前还须核对预检指纹。
                let since = step.started_at - chrono::Duration::seconds(10);
                bundle = bundles
                    .iter()
                    .filter(|bundle| bundle.sidecar.is_none() && bundle.record.undone_at.is_none())
                    .filter(|bundle| recovery_roots_match(&bundle.record, &stored.roots))
                    .filter(|bundle| {
                        DateTime::parse_from_rfc3339(&bundle.record.created_at)
                            .map(|created| created.with_timezone(&Utc) >= since)
                            .unwrap_or(false)
                    })
                    .max_by(|left, right| left.record.created_at.cmp(&right.record.created_at))
                    .cloned();
            }
            let Some(mut bundle) = bundle else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后找不到这次清空生成的恢复包，无法确认清空是否完成",
                    emit,
                );
            };
            let fingerprint = files_fingerprint(bundle.record.files.iter().map(|file| {
                (
                    file.root_id.as_str(),
                    file.path.as_str(),
                    file.size,
                    file.sha256.as_str(),
                )
            }));
            if !recovery_roots_match(&bundle.record, &stored.roots)
                || log.accepted.target_fingerprint.as_deref() != Some(fingerprint.as_str())
            {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "恢复包与清空前确认的存档不一致，无法确认清空结果",
                    emit,
                );
            }
            if bundle.record.undone_at.is_some() {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "这次清空的恢复包已经被撤销，无法确认清空结果",
                    emit,
                );
            }
            if let Err(error) = verify_recovery_bundle_files(&bundle) {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("重启后恢复包校验失败：{}", error.message),
                    emit,
                );
            }
            let remaining = scan_roots(&stored.roots, &SaveLimits::default());
            let empty = match remaining {
                Err(error) if error.code == save_codes::SAVE_EMPTY => true,
                Ok(_) => false,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法核对登记存档：{}", error.message),
                        emit,
                    );
                }
            };
            if !empty {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "登记存档里仍有文件，无法确认清空已完成（可能清空未执行或已回滚）",
                    emit,
                );
            }
            if bundle.sidecar.is_none() {
                let _ = write_recovery_sidecar(&bundle.dir, &task_id, &game_id);
                bundle.sidecar = Some(RecoveryActionSidecar {
                    task_id: task_id.clone(),
                    game_id: game_id.clone(),
                });
            }
            let outcome = StepOutcome {
                retained_items: vec![bundle.token.clone()],
                removed_bytes: bundle.record.total_bytes,
                detail: Some(json!({
                    "recoveryId": bundle.token,
                    "gameId": game_id,
                    "clearedFiles": bundle.record.files.len(),
                    "clearedBytes": bundle.record.total_bytes,
                    "restorable": true,
                    "verifiedAfterRestart": true,
                })),
                ..StepOutcome::default()
            };
            let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
            emit(event);
            Ok(())
        }
        KIND_RESTORE => {
            let rollback_dir = intent
                .get("rollbackDir")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("rollback").join(&task_id));
            let summary = match inspect_restore_journal(&rollback_dir) {
                Ok(summary) => summary,
                Err(error) if error.code == save_codes::RESTORE_JOURNAL_NOT_FOUND => {
                    // WAL 的 Begin 在任何目标写入之前落盘；没有日志视为该步骤没有触碰目标。
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        "重启后没有找到恢复日志；恢复尚未开始写入目标文件",
                        emit,
                    );
                }
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取恢复日志：{}", error.message),
                        emit,
                    );
                }
            };
            match summary.state {
                RestoreJournalState::Committed => complete_committed_restore_from_journal(
                    store,
                    log,
                    step,
                    &rollback_dir,
                    &data_dir,
                    &game_id,
                    emit,
                ),
                RestoreJournalState::RolledBack => {
                    let error = api_error(
                        jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                        "中断的恢复已按日志回滚到操作前状态，不会自动重试恢复",
                        "REPLAN",
                    )
                    .with_task_id(Some(task_id.clone()));
                    let outcome = StepOutcome {
                        failed_items: vec!["RESTORE_FILES".to_owned()],
                        detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                        ..StepOutcome::default()
                    };
                    fail_step_then_finish(store, &task_id, &step.step_id, outcome, error, emit)
                }
                RestoreJournalState::Applying | RestoreJournalState::RollbackIncomplete => {
                    match recover_restore(&rollback_dir) {
                        Ok(recovery) if recovery.already_committed => {
                            complete_committed_restore_from_journal(
                                store,
                                log,
                                step,
                                &rollback_dir,
                                &data_dir,
                                &game_id,
                                emit,
                            )
                        }
                        Ok(_) => {
                            let error = api_error(
                                jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                                "中断的恢复未能确认提交，已按日志回滚到操作前状态；不会自动重试恢复",
                                "REPLAN",
                            )
                            .with_task_id(Some(task_id.clone()));
                            let outcome = StepOutcome {
                                failed_items: vec!["RESTORE_FILES".to_owned()],
                                detail: Some(json!({ "restoredFiles": 0, "rolledBack": true })),
                                ..StepOutcome::default()
                            };
                            fail_step_then_finish(
                                store,
                                &task_id,
                                &step.step_id,
                                outcome,
                                error,
                                emit,
                            )
                        }
                        Err(error) => {
                            let waiting = api_error(
                                &error.code,
                                format!(
                                    "回滚未完成：{}。已保留原件和副本，请继续核对。",
                                    error.message
                                ),
                                "RETRY_TASK",
                            )
                            .with_task_id(Some(task_id.clone()));
                            // 保持步骤意图不关闭，下一次 resumeTask 会再次先做核对/回滚。
                            mark_waiting_user(store, &task_id, waiting, emit)
                        }
                    }
                }
            }
        }
        KIND_LAUNCH => {
            let error = api_error(
                jobs::RECOVERY_STEP_OUTCOME_UNKNOWN,
                "重启时“启动游戏”步骤的意图已记录但结果未落盘，无法确认游戏是否已启动；不会自动再次启动。存档进度已恢复，请检查游戏是否正在运行，再按需手动启动",
                "CHECK_GAME_THEN_LAUNCH",
            )
            .with_task_id(Some(task_id.clone()));
            let outcome = StepOutcome {
                failed_items: vec!["LAUNCH_OUTCOME_UNKNOWN".to_owned()],
                launch_state: Some("UNKNOWN".to_owned()),
                ..StepOutcome::default()
            };
            let event =
                store.fail_step_with(&task_id, &step.step_id, outcome, error, Utc::now())?;
            emit(event);
            finish_failed(store, &task_id, emit)
        }
        KIND_UNDO => {
            let recovery_root = intent
                .get("recoveryRoot")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| recovery_dir(&data_dir, &game_id));
            let recovery_id = log
                .accepted
                .options
                .get("recoveryId")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let token = match RecoveryToken::parse(recovery_id) {
                Ok(token) => token,
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后恢复标识无效：{}", error.message),
                        emit,
                    );
                }
            };
            // undo_clear 对“目标缺失或已经是完全相同的旧内容”是幂等的，重跑不会覆盖新进度。
            match undo_clear(&recovery_root, &token) {
                Ok(result) => {
                    let outcome = StepOutcome {
                        restored_files: result.restored_files,
                        detail: Some(json!({
                            "recoveryId": token.as_str(),
                            "restoredFiles": result.restored_files,
                            "restoredBytes": result.restored_bytes,
                            "alreadyPresentFiles": result.already_present_files,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => {
                    let outcome = StepOutcome {
                        failed_items: vec!["UNDO_CLEAR".to_owned()],
                        ..StepOutcome::default()
                    };
                    fail_step_then_finish(store, &task_id, &step.step_id, outcome, error, emit)
                }
            }
        }
        KIND_CLOUD_BACKUP_PACKAGE => {
            let Some((_binding_id, snapshot_id)) = cloud_backup_binding_ids(&log.accepted.options)
            else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后 CLOUD_BACKUP 任务缺少有效的 bindingId/snapshotId",
                    emit,
                );
            };
            match load_cloud_backup_package(&data_dir, &task_id, &game_id, &snapshot_id) {
                Ok(package) => {
                    let outcome = StepOutcome {
                        detail: Some(json!({
                            "snapshotId": snapshot_id,
                            "fileCount": package.file_count,
                            "totalBytes": package.total_bytes,
                            "archiveSize": package.archive_size,
                            "archiveSha256": package.archive_sha256,
                            "manifestSha256": package.manifest_sha256,
                            "localStagingOnly": true,
                            "keepsLocalFiles": true,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!("无法核对上传前的副本：{}", error.message),
                    emit,
                ),
            }
        }
        KIND_CLOUD_BACKUP_UPLOAD | KIND_CLOUD_BACKUP_VERIFY => {
            let Some((binding_id, snapshot_id)) = cloud_backup_binding_ids(&log.accepted.options)
            else {
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "重启后 CLOUD_BACKUP 任务缺少有效的 bindingId/snapshotId",
                    emit,
                );
            };
            let package =
                match load_cloud_backup_package(&data_dir, &task_id, &game_id, &snapshot_id) {
                    Ok(package) => package,
                    Err(error) => {
                        return fail_open_step_unknown(
                            store,
                            log,
                            step,
                            format!("重启后无法读取本任务冻结快照：{}", error.message),
                            emit,
                        )
                    }
                };
            // Read-only reconcile first. Never resend save.zip. If the archive is fully
            // readable and identical but manifest.json is absent (e.g. the manifest PUT
            // was rate-limited just before the app restarted), repair only the tiny
            // create-only manifest after that full archive verification.
            let mut verified_result = crate::cloud::verify_newly_uploaded_cloud_snapshot(
                &data_dir,
                Some(&binding_id),
                &package.manifest_bytes,
            );
            let mut repaired_manifest = false;
            if let Err(error) = &verified_result {
                if error.code == "CLOUD_SNAPSHOT_INCOMPLETE" {
                    repaired_manifest = true;
                    match crate::cloud::ensure_interrupted_cloud_manifest(
                        &data_dir,
                        Some(&binding_id),
                        &package.manifest_bytes,
                    ) {
                        Ok(()) => {
                            verified_result = crate::cloud::verify_newly_uploaded_cloud_snapshot(
                                &data_dir,
                                Some(&binding_id),
                                &package.manifest_bytes,
                            );
                        }
                        Err(repair_error) => {
                            if matches!(
                                repair_error.code.as_str(),
                                "CLOUD_UNREACHABLE"
                                    | "CLOUD_RATE_LIMITED"
                                    | "CLOUD_AUTH_REQUIRED"
                                    | "CLOUD_CREDENTIAL_UNREADABLE"
                                    | "CLOUD_CREDENTIAL_MISSING"
                                    | "CLOUD_OUTCOME_UNKNOWN"
                            ) {
                                let waiting = api_error(
                                    &repair_error.code,
                                    format!(
                                        "存档已上传，备份清单写入失败：{}。稍后继续核对，不会重复上传存档。",
                                        repair_error.message
                                    ),
                                    "RETRY_TASK",
                                )
                                .with_task_id(Some(task_id.clone()));
                                return mark_waiting_user(store, &task_id, waiting, emit);
                            }
                            return fail_open_step_unknown(
                                store,
                                log,
                                step,
                                format!(
                                    "存档已上传，备份清单补写失败：{}。未重复上传存档，本地存档未改动。",
                                    repair_error.message
                                ),
                                emit,
                            );
                        }
                    }
                }
            }
            match verified_result {
                Ok(verified) if readback_matches_package(&verified, &package) => {
                    let outcome = StepOutcome {
                        retained_items: vec![snapshot_id.clone()],
                        detail: Some(json!({
                            "snapshotId": snapshot_id,
                            "bindingId": binding_id,
                            "archiveSize": verified.archive_size,
                            "archiveSha256": verified.archive_sha256,
                            "manifestSha256": verified.manifest_sha256,
                            "fileCount": verified.file_count,
                            "totalBytes": verified.total_bytes,
                            "verifiedAt": verified.verified_at,
                            "freshConnection": true,
                            "independentReadback": "VERIFIED",
                            "keepsLocalFiles": true,
                            "verifiedAfterRestart": true,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    Ok(())
                }
                Ok(_) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "云端备份与上传前的副本不一致。未重复上传，本地存档未改动。",
                    emit,
                ),
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "CLOUD_UNREACHABLE"
                            | "CLOUD_RATE_LIMITED"
                            | "CLOUD_AUTH_REQUIRED"
                            | "CLOUD_CREDENTIAL_UNREADABLE"
                            | "CLOUD_CREDENTIAL_MISSING"
                    ) || (repaired_manifest && error.code == "CLOUD_SNAPSHOT_INCOMPLETE") =>
                {
                    let waiting = api_error(
                        &error.code,
                        format!(
                            "云端校验暂未完成：{}。连接恢复后请继续核对，不会重复上传或改动本地存档。",
                            error.message
                        ),
                        "RETRY_TASK",
                    )
                    .with_task_id(Some(task_id.clone()));
                    mark_waiting_user(store, &task_id, waiting, emit)
                }
                Err(error) => fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!(
                        "云端校验失败（{}）：{}。未重复上传，本地存档未改动。",
                        error.code, error.message
                    ),
                    emit,
                ),
            }
        }
        KIND_DELETE_FILES => {
            let candidates: Vec<DeleteCandidate> = intent
                .get("candidates")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or_default();
            let stored = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) if error.code == "GAME_NOT_FOUND" => {
                    let outcome = StepOutcome {
                        detail: Some(json!({
                            "mode": "PORTABLE",
                            "cardRemoved": true,
                            "verifiedAfterRestart": true,
                            "remainingFiles": 0,
                        })),
                        ..StepOutcome::default()
                    };
                    let event =
                        store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                    emit(event);
                    return Ok(());
                }
                Err(error) => {
                    return fail_open_step_unknown(
                        store,
                        log,
                        step,
                        format!("重启后无法读取游戏登记：{}", error.message),
                        emit,
                    )
                }
            };
            let planned_save = candidates
                .iter()
                .filter(|candidate| candidate.scope == DeleteScope::Save)
                .count();
            let install_dir = log
                .accepted
                .options
                .get("installDirectory")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let data_dir = read_data_dir(service)?;
            let others = stored_others(service, &game_id)?;
            let remaining = crate::game_delete::remaining_candidates(&candidates);
            if !remaining.is_empty() {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    format!(
                        "中断的 PORTABLE 删除只完成了一部分（{} 个候选仍存在）；不会自动继续删除，卡片保留",
                        remaining.len()
                    ),
                    emit,
                );
            }
            if crate::game_delete::program_presence(&stored) != ProgramPresence::Absent {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                return fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "候选文件已不存在，但仍能定位到游戏程序；不会自动继续删除，卡片保留",
                    emit,
                );
            }
            if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
                if let Err(error) = persist_save_state(service, &game_id, SaveState::Missing) {
                    return mark_waiting_user(store, &task_id, state_persist_error(&error), emit);
                }
            }
            let removed_bytes: u64 = candidates.iter().map(|candidate| candidate.size).sum();
            let outcome = StepOutcome {
                removed_bytes,
                detail: Some(json!({
                    "mode": "PORTABLE",
                    "cardRemoved": false,
                    "verifiedAfterRestart": true,
                    "remainingFiles": 0,
                    "alreadyRemovedFiles": candidates.len(),
                })),
                ..StepOutcome::default()
            };
            let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
            emit(event);
            Ok(())
        }
        KIND_DELETE_UNINSTALL => match read_stored_game(service, &game_id) {
            Err(error) if error.code == "GAME_NOT_FOUND" => {
                let outcome = StepOutcome {
                    launch_state: Some("ALREADY_FINALIZED".to_owned()),
                    detail: Some(json!({
                        "mode": "OFFICIAL",
                        "cardRemoved": true,
                        "verifiedAfterRestart": true,
                        "uninstallerRunCount": 0,
                    })),
                    ..StepOutcome::default()
                };
                let event = store.complete_step(&task_id, &step.step_id, outcome, Utc::now())?;
                emit(event);
                Ok(())
            }
            Ok(stored) => {
                let data_dir = read_data_dir(service)?;
                let others = stored_others(service, &game_id)?;
                let planned_save = log
                    .accepted
                    .options
                    .get("deleteCandidates")
                    .and_then(|value| {
                        serde_json::from_value::<Vec<DeleteCandidate>>(value.clone()).ok()
                    })
                    .map(|items| {
                        items
                            .iter()
                            .filter(|candidate| candidate.scope == DeleteScope::Save)
                            .count()
                    })
                    .unwrap_or(0);
                let install_dir = log
                    .accepted
                    .options
                    .get("installDirectory")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored,
                    &others,
                    planned_save,
                    install_dir.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
                fail_open_step_unknown(
                    store,
                    log,
                    step,
                    "官方卸载器可能已经在上次运行中启动，但没有记录到结果；为避免自动重调第二次，GameHub 不会再次调用卸载器。卡片保留，请核对卸载结果后重新预检",
                    emit,
                )
            }
            Err(error) => fail_open_step_unknown(
                store,
                log,
                step,
                format!("重启后无法读取游戏登记：{}", error.message),
                emit,
            ),
        },
        KIND_DELETE_FINALIZE => {
            let mode = declared_delete_mode(&log.accepted.options).unwrap_or(DeleteMode::Portable);
            close_delete_finalize(
                service,
                store,
                &task_id,
                &step.step_id,
                &game_id,
                mode,
                emit,
            )
        }
        other => fail_open_step_unknown(
            store,
            log,
            step,
            format!("重启后遇到未知步骤类型 {other}，无法核对结果"),
            emit,
        ),
    }
}

/// 从已受理任务的 options 中取回不可变差异预览（previewId + previewDigest 仍须一致）。
pub(crate) fn restore_preview_from_task(data_dir: &Path, options: &Value) -> AppResult<RestorePlan> {
    let preview_id = options
        .get("previewId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))
        .ok_or_else(|| preview_error("任务缺少有效的恢复预览标识，无法核对该恢复结果"))?;
    let preview_digest = options
        .get("previewDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| preview_error("任务缺少恢复预览摘要，无法核对该恢复结果"))?;
    load_restore_preview(data_dir, preview_id, preview_digest)
}

/// 读取恢复来源的本地快照清单，并确认它没有被替换（摘要必须等于计划/预览记录的 manifestSha256）。
pub(crate) fn load_restore_manifest(
    data_dir: &Path,
    game_id: &str,
    preview: &RestorePlan,
    options: &Value,
) -> AppResult<SnapshotManifest> {
    if options
        .get("cloudBindingId")
        .and_then(Value::as_str)
        .is_some()
    {
        let preview_id = options
            .get("previewId")
            .and_then(Value::as_str)
            .filter(|value| is_safe_segment(value))
            .ok_or_else(|| preview_error("任务缺少有效的恢复预览标识，无法核对云端恢复结果"))?;
        let manifest_path = preview_manifest_path(data_dir, preview_id);
        let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
            api_error(
                ERR_SNAPSHOT_NOT_FOUND,
                format!("无法读取云端恢复的已校验清单快照: {error}"),
                "REPLAN",
            )
        })?;
        if sha256_bytes(&manifest_bytes) != preview.manifest_sha256 {
            return Err(api_error(
                save_codes::RESTORE_PLAN_MISMATCH,
                "云端恢复的校验清单与预检摘要不一致，无法核对恢复结果",
                "REPLAN",
            ));
        }
        let manifest = parse_manifest(&manifest_bytes, &SaveLimits::default())?;
        if manifest.game_id != game_id || manifest.snapshot_id != preview.snapshot_id {
            return Err(api_error(
                save_codes::RESTORE_PLAN_MISMATCH,
                "恢复计划与云端清单归属不一致，无法核对恢复结果",
                "REPLAN",
            ));
        }
        return Ok(manifest);
    }
    let dir = snapshot_dir(data_dir, game_id, &preview.snapshot_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照清单: {error}"),
            "REPLAN",
        )
    })?;
    if sha256_bytes(&manifest_bytes) != preview.manifest_sha256 {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "本地快照清单在预检后发生变化（摘要不同），无法核对恢复结果",
            "REPLAN",
        ));
    }
    let manifest = parse_manifest(&manifest_bytes, &SaveLimits::default())?;
    if manifest.game_id != game_id || manifest.snapshot_id != preview.snapshot_id {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "恢复计划与本地快照清单不一致，无法核对恢复结果",
            "REPLAN",
        ));
    }
    Ok(manifest)
}

/// 只读最终事实核验：按清单/计划的目标映射逐文件核对，绝不写文件、绝不重放恢复。
pub(crate) fn verify_committed_restore_facts(
    data_dir: &Path,
    game_id: &str,
    preview: &RestorePlan,
    options: &Value,
) -> AppResult<()> {
    let manifest = load_restore_manifest(data_dir, game_id, preview, options)?;
    verify_restore_result(preview, &manifest)
}

/// 在途步骤（Intent）已提交 WAL 但最终事实不再等于快照：关闭步骤并结束为失败（可查询）。
pub(crate) fn fail_restore_intent_verification(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        error.code.as_str(),
        format!(
            "恢复结果核对失败：{}。未重复写入文件，请重新预检。",
            error.message
        ),
        "REPLAN",
    )
    .with_task_id(Some(task_id.to_owned()));
    let outcome = StepOutcome {
        failed_items: vec!["RESTORE_VERIFY_FINAL".to_owned()],
        detail: Some(json!({
            "finalVerification": "FAILED",
            "restoredFiles": 0,
            "rolledBack": false,
            "stateWritten": false,
        })),
        ..StepOutcome::default()
    };
    fail_step_then_finish(store, task_id, step_id, outcome, error, emit)
}

/// 已记录的 Completed 恢复步骤在重启后核对失败：不写 saveState，结束为失败并保留原错误信息。
pub(crate) fn fail_completed_restore_verification(
    store: &JobStore,
    task_id: &str,
    error: ApiError,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let error = api_error(
        error.code.as_str(),
        format!(
            "恢复结果核对失败：{}。未重复写入文件，请重新预检。",
            error.message
        ),
        "REPLAN",
    )
    .with_task_id(Some(task_id.to_owned()));
    mark_waiting_user(store, task_id, error, emit)?;
    finish_failed(store, task_id, emit)
}

/// WAL 状态为 Committed（或恢复流程确认已提交）时，先只读核对目标文件仍是清单内容，
/// 通过后才补记步骤完成；不通过则失败结束且不写 saveState、不重放恢复。
pub(crate) fn complete_committed_restore_from_journal(
    store: &JobStore,
    log: &TaskLogView,
    step: &StepRecord,
    rollback_dir: &Path,
    data_dir: &Path,
    game_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let task_id = log.task.task_id.as_str();
    let verified = (|| -> AppResult<()> {
        let preview = restore_preview_from_task(data_dir, &log.accepted.options)?;
        verify_committed_restore_facts(data_dir, game_id, &preview, &log.accepted.options)
    })();
    if let Err(error) = verified {
        return fail_restore_intent_verification(store, task_id, &step.step_id, error, emit);
    }
    complete_restored_step_from_journal(store, task_id, &step.step_id, rollback_dir, emit)
}

pub(crate) fn complete_restored_step_from_journal(
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    rollback_dir: &Path,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let records = read_restore_journal(rollback_dir)?;
    let mut intents: HashMap<usize, (RestoreAction, Option<u64>, Option<u64>)> = HashMap::new();
    let mut applied: Vec<usize> = Vec::new();
    for record in &records {
        match record {
            JournalRecord::Intent {
                index,
                action,
                new_size,
                previous_size,
                ..
            } => {
                intents.insert(*index, (*action, *new_size, *previous_size));
            }
            JournalRecord::Applied { index } => applied.push(*index),
            _ => {}
        }
    }
    let mut restored_files = 0u64;
    let mut removed_bytes = 0u64;
    let mut replaced_or_created_bytes = 0u64;
    for index in &applied {
        if let Some((action, new_size, previous_size)) = intents.get(index) {
            match action {
                RestoreAction::Create | RestoreAction::Replace => {
                    restored_files = restored_files.saturating_add(1);
                    replaced_or_created_bytes =
                        replaced_or_created_bytes.saturating_add(new_size.unwrap_or(0));
                }
                RestoreAction::Delete => {
                    removed_bytes = removed_bytes.saturating_add(previous_size.unwrap_or(0));
                }
            }
        }
    }
    let outcome = StepOutcome {
        restored_files,
        removed_bytes,
        detail: Some(json!({
            "restoredFiles": restored_files,
            "restoredBytes": replaced_or_created_bytes,
            "removedBytes": removed_bytes,
            "verifiedAfterRestart": true,
            "committed": true,
            "backupDir": rollback_dir.to_string_lossy(),
        })),
        ..StepOutcome::default()
    };
    let event = store.complete_step(task_id, step_id, outcome, Utc::now())?;
    emit(event);
    Ok(())
}
