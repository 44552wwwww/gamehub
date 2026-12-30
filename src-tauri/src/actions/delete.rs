//! DELETE_GAME：PORTABLE 自删 / OFFICIAL 官方卸载器 -> 清理登记存档 -> 移除卡片
//!
use super::*;

pub(crate) fn declared_delete_mode(options: &Value) -> AppResult<DeleteMode> {
    Ok(crate::game_delete::parse_request(options, false)?.mode)
}

pub(crate) fn stored_others(service: &Arc<Mutex<AppService>>, game_id: &str) -> AppResult<Vec<StoredGame>> {
    let guard = lock_service(service)?;
    Ok(guard
        .all_stored_games()
        .into_iter()
        .filter(|game| game.game_id != game_id)
        .collect())
}

/// 删除失败/中断后依据当前文件事实给出如实的 saveState（缺失→MISSING；部分→UNKNOWN）。
pub(crate) fn refresh_save_state_after_delete(
    data_dir: &Path,
    stored: &StoredGame,
    others: &[StoredGame],
    planned_save_count: usize,
    install_directory: Option<&Path>,
) -> Option<SaveState> {
    match crate::game_delete::scan_save_candidates(
        data_dir,
        stored,
        others,
        Path::new(&stored.program_path),
        install_directory,
    ) {
        Ok(remaining) => {
            crate::game_delete::save_state_after_delete(stored, planned_save_count, remaining.len())
        }
        Err(_) => {
            if stored.save_state == SaveState::Unknown {
                None
            } else {
                Some(SaveState::Unknown)
            }
        }
    }
}

pub(crate) fn execute_delete_game(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let mode = match declared_delete_mode(&log.accepted.options) {
        Ok(mode) => mode,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    match mode {
        DeleteMode::Portable => execute_delete_portable(service, store, task_id, emit),
        DeleteMode::Official => execute_delete_official(service, store, task_id, emit),
    }
}

pub(crate) fn execute_delete_portable(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    let files_done = log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FILES && step.status == StepStatus::Completed);
    if !files_done {
        let data_dir = match read_data_dir(service) {
            Ok(dir) => dir,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let others = match stored_others(service, &game_id) {
            Ok(others) => others,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let analysis = match crate::game_delete::verify_delete_plan(
            &data_dir,
            &stored,
            &others,
            &log.accepted.options,
        ) {
            Ok(analysis) => analysis,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let step_id = next_step_id(&log.steps, "delete-game-files");
        let intent = json!({
            "mode": "PORTABLE",
            "gameId": game_id,
            "installDirectory": analysis.preview.install_directory,
            "deleteDigest": analysis.delete_digest,
            "candidates": analysis.candidates,
        });
        begin_step(store, task_id, &step_id, KIND_DELETE_FILES, intent, emit)?;
        let report =
            crate::game_delete::delete_candidates(&analysis.candidates, &analysis.prune_roots);
        let planned_save = analysis
            .candidates
            .iter()
            .filter(|candidate| candidate.scope == DeleteScope::Save)
            .count();
        if !report.all_removed() {
            if let Some(state) = refresh_save_state_after_delete(
                &data_dir,
                &stored,
                &others,
                planned_save,
                analysis.install_directory.as_deref(),
            ) {
                let _ = persist_save_state(service, &game_id, state);
            }
            let error = api_error(
                crate::game_delete::ERR_FILES_INCOMPLETE,
                format!(
                    "删除只完成了一部分：已删除 {} 个文件，仍有 {} 个文件（失败 {} 个）。卡片与登记保留，失败的删除不会自动重试",
                    report.deleted_files, report.remaining_files, report.failed.len()
                ),
                "CHECK_PERMISSIONS_THEN_REPLAN",
            );
            let outcome = StepOutcome {
                removed_bytes: report.deleted_bytes,
                failed_items: report
                    .failed
                    .iter()
                    .map(|failure| failure.path.clone())
                    .collect(),
                detail: Some(json!({
                    "mode": "PORTABLE",
                    "cardRemoved": false,
                    "plannedFiles": report.planned_files,
                    "plannedBytes": report.planned_bytes,
                    "deletedFiles": report.deleted_files,
                    "deletedBytes": report.deleted_bytes,
                    "remainingFiles": report.remaining_files,
                    "remainingBytes": report.remaining_bytes,
                    "failedFiles": report.failed,
                    "prunedDirs": report.pruned_dirs,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
        }
        if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
            if let Err(error) = persist_save_state(service, &game_id, SaveState::Missing) {
                return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
            }
        }
        let outcome = StepOutcome {
            removed_bytes: report.deleted_bytes,
            detail: Some(json!({
                "mode": "PORTABLE",
                "cardRemoved": false,
                "plannedFiles": report.planned_files,
                "plannedBytes": report.planned_bytes,
                "deletedFiles": report.deleted_files,
                "deletedBytes": report.deleted_bytes,
                "remainingFiles": report.remaining_files,
                "remainingBytes": report.remaining_bytes,
                "failedFiles": report.failed,
                "prunedDirs": report.pruned_dirs,
                "verified": true,
            })),
            ..StepOutcome::default()
        };
        complete_step(store, task_id, &step_id, outcome, emit)?;
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let step_id = next_step_id(&log.steps, "delete-game-finalize");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_DELETE_FINALIZE,
        json!({ "mode": "PORTABLE", "gameId": game_id }),
        emit,
    )?;
    close_delete_finalize(
        service,
        store,
        task_id,
        &step_id,
        &game_id,
        DeleteMode::Portable,
        emit,
    )
}

pub(crate) fn execute_delete_official(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let game_id = log.accepted.game_id.clone();
    let uninstall_done = log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_UNINSTALL && step.status == StepStatus::Completed);
    if !uninstall_done {
        if log
            .steps
            .iter()
            .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
        {
            return finish_succeeded(store, task_id, emit);
        }
        let data_dir = match read_data_dir(service) {
            Ok(dir) => dir,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let stored = match read_stored_game(service, &game_id) {
            Ok(stored) => stored,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let others = match stored_others(service, &game_id) {
            Ok(others) => others,
            Err(error) => return mark_waiting_user(store, task_id, error, emit),
        };
        let analysis = match crate::game_delete::verify_delete_plan(
            &data_dir,
            &stored,
            &others,
            &log.accepted.options,
        ) {
            Ok(analysis) => analysis,
            Err(error) => return finish_failed_with(store, task_id, error, emit),
        };
        let Some(uninstaller) = analysis.uninstaller_path.clone() else {
            return finish_failed_with(
                store,
                task_id,
                bad_input("OFFICIAL 计划缺少 uninstallerPath，请重新预检"),
                emit,
            );
        };
        let planned_save = analysis
            .candidates
            .iter()
            .filter(|candidate| candidate.scope == DeleteScope::Save)
            .count();
        let step_id = next_step_id(&log.steps, "delete-game-uninstall");
        let intent = json!({
            "mode": "OFFICIAL",
            "gameId": game_id,
            "uninstallerPath": analysis.preview.uninstaller_path,
            "installDirectory": analysis.preview.install_directory,
            "programPath": analysis.preview.program_path,
            "deleteDigest": analysis.delete_digest,
            "candidates": analysis.candidates,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_DELETE_UNINSTALL,
            intent,
            emit,
        )?;
        let runner = lock_service(service)?.official_runner.clone();
        // 只调用这一次。失败、启动失败、等待失败都直接失败收尾；不重试、不隐藏窗口。
        let result = runner.run(&uninstaller);
        if result.success() {
            let stored_after = match read_stored_game(service, &game_id) {
                Ok(stored) => stored,
                Err(error) => return finish_failed_with(store, task_id, error, emit),
            };
            let presence = crate::game_delete::program_presence(&stored_after);
            if presence != ProgramPresence::Absent {
                let error = api_error(
                    crate::game_delete::ERR_PROGRAM_REMAINS,
                    if presence == ProgramPresence::Present {
                        "官方卸载器已退出（即使退出码为 0），但游戏程序仍然存在；卡片、登记与本地存档全部保留，请检查卸载器是否真的完成卸载后重新预检"
                    } else {
                        "官方卸载器已退出，但无法确认游戏程序是否已消失；卡片、登记与本地存档全部保留，不会宣称已完全删除"
                    },
                    "CHECK_INSTALLATION",
                );
                let outcome = StepOutcome {
                    failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
                    launch_state: Some(
                        if presence == ProgramPresence::Present {
                            "EXITED_OK_PROGRAM_REMAINS"
                        } else {
                            "EXITED_OK_PROGRAM_STATE_UNKNOWN"
                        }
                        .to_owned(),
                    ),
                    detail: Some(json!({
                        "mode": "OFFICIAL",
                        "cardRemoved": false,
                        "saveFilesDeleted": false,
                        "programExists": presence == ProgramPresence::Present,
                        "programStateUnknown": presence == ProgramPresence::Unknown,
                        "uninstaller": result.detail(),
                        "uninstallerRunCount": 1,
                    })),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
            let outcome = StepOutcome {
                launch_state: Some("EXITED_OK".to_owned()),
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "programExists": false,
                    "uninstaller": result.detail(),
                    "uninstallerRunCount": 1,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, &step_id, outcome, emit)?;
        } else {
            if let Ok(stored_after) = read_stored_game(service, &game_id) {
                if let Some(state) = refresh_save_state_after_delete(
                    &data_dir,
                    &stored_after,
                    &others,
                    planned_save,
                    analysis.install_directory.as_deref(),
                ) {
                    let _ = persist_save_state(service, &game_id, state);
                }
            }
            let (code, next, message) = match result.outcome {
                OfficialOutcome::ExitedNonZero => (
                    crate::game_delete::ERR_UNINSTALLER_FAILED,
                    "CHECK_INSTALLATION",
                    format!(
                        "官方卸载器以非零退出码 {:?} 结束；卡片与登记保留，GameHub 不会自动重新调用卸载器",
                        result.exit_code
                    ),
                ),
                OfficialOutcome::LaunchFailed => (
                    crate::game_delete::ERR_UNINSTALLER_NOT_STARTED,
                    "CHECK_UNINSTALLER",
                    "无法启动官方卸载器；卡片与登记保留，GameHub 不会自动重试".to_owned(),
                ),
                OfficialOutcome::WaitFailed => (
                    crate::game_delete::ERR_UNINSTALLER_UNKNOWN,
                    "CHECK_INSTALLATION",
                    "等待官方卸载器退出失败，卸载结果未知；卡片与登记保留，GameHub 不会自动重调第二次"
                        .to_owned(),
                ),
                OfficialOutcome::ExitedZero => unreachable!("handled as success"),
            };
            let message = match &result.message {
                Some(detail) => format!("{message}（{detail}）"),
                None => message,
            };
            let error = api_error(code, message, next);
            let outcome = StepOutcome {
                failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
                launch_state: Some(
                    match result.outcome {
                        OfficialOutcome::ExitedNonZero => "EXITED_NONZERO",
                        OfficialOutcome::LaunchFailed => "LAUNCH_FAILED",
                        OfficialOutcome::WaitFailed => "WAIT_FAILED",
                        OfficialOutcome::ExitedZero => "EXITED_ZERO",
                    }
                    .to_owned(),
                ),
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "uninstaller": result.detail(),
                    "uninstallerRunCount": 1,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
        }
    }
    let log = store.get_task_log(task_id)?;
    if log
        .steps
        .iter()
        .any(|step| step.kind == KIND_DELETE_FINALIZE && step.status == StepStatus::Completed)
    {
        return finish_succeeded(store, task_id, emit);
    }
    let step_id = next_step_id(&log.steps, "delete-game-finalize");
    begin_step(
        store,
        task_id,
        &step_id,
        KIND_DELETE_FINALIZE,
        json!({ "mode": "OFFICIAL", "gameId": game_id }),
        emit,
    )?;
    close_delete_finalize(
        service,
        store,
        task_id,
        &step_id,
        &game_id,
        DeleteMode::Official,
        emit,
    )
}

/// 收尾步骤（`KIND_DELETE_FINALIZE`）：移除卡片；OFFICIAL 还会先重新核对程序确实消失，
/// 重新扫描并删除登记的本地存档（卸载器可能已经删了一部分），写回如实的 saveState。
/// 本函数可被 `resumeTask` 的 `verify_open_step` 安全重入：卸载器步骤在此之前必须已完成，
/// 因此这里不会再次调用卸载器。
pub(crate) fn close_delete_finalize(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    step_id: &str,
    game_id: &str,
    mode: DeleteMode,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    let stored = match read_stored_game(service, game_id) {
        Ok(stored) => Some(stored),
        Err(error) if error.code == "GAME_NOT_FOUND" => None,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let Some(stored) = stored else {
        let outcome = StepOutcome {
            detail: Some(json!({
                "cardRemoved": true,
                "alreadyRemoved": true,
                "verifiedAfterRestart": true,
            })),
            ..StepOutcome::default()
        };
        complete_step(store, task_id, step_id, outcome, emit)?;
        return finish_succeeded(store, task_id, emit);
    };
    if mode == DeleteMode::Portable {
        // 文件已在上一步全部删除且 saveState 已写回；这里只移除卡片。写盘失败则保持 Intent
        // 并进入 WAITING_USER，resumeTask 只重试移除卡片，不重删任何文件。
        return match lock_service(service).and_then(|mut guard| guard.remove_game_record(game_id)) {
            Ok(()) => {
                let outcome = StepOutcome {
                    detail: Some(json!({ "mode": "PORTABLE", "cardRemoved": true })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, step_id, outcome, emit)?;
                finish_succeeded(store, task_id, emit)
            }
            Err(error) => mark_waiting_user(store, task_id, error, emit),
        };
    }
    let data_dir = match read_data_dir(service) {
        Ok(dir) => dir,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let others = match stored_others(service, game_id) {
        Ok(others) => others,
        Err(error) => return mark_waiting_user(store, task_id, error, emit),
    };
    let process_check =
        lock_service(service).and_then(|mut guard| guard.ensure_action_process_available(game_id));
    if let Err(error) = process_check {
        let outcome = StepOutcome {
            failed_items: vec!["DELETE_GAME_FINALIZE".to_owned()],
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "saveFilesDeleted": false,
                "processStateCheck": error.code,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    let presence = crate::game_delete::program_presence(&stored);
    if presence != ProgramPresence::Absent {
        let error = api_error(
            crate::game_delete::ERR_PROGRAM_REMAINS,
            if presence == ProgramPresence::Present {
                "官方卸载器已退出（即使退出码为 0），但游戏程序仍然存在；卡片、登记与本地存档全部保留，不会宣称已完全删除"
            } else {
                "无法确认游戏程序是否已消失；卡片、登记与本地存档全部保留，不会宣称已完全删除"
            },
            "CHECK_INSTALLATION",
        );
        let outcome = StepOutcome {
            failed_items: vec!["OFFICIAL_UNINSTALLER".to_owned()],
            launch_state: Some(
                if presence == ProgramPresence::Present {
                    "PROGRAM_REMAINS"
                } else {
                    "PROGRAM_STATE_UNKNOWN"
                }
                .to_owned(),
            ),
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "saveFilesDeleted": false,
                "programExists": presence == ProgramPresence::Present,
                "programStateUnknown": presence == ProgramPresence::Unknown,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    let install_dir = log
        .accepted
        .options
        .get("installDirectory")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let fresh = match crate::game_delete::scan_save_candidates(
        &data_dir,
        &stored,
        &others,
        Path::new(&stored.program_path),
        install_dir.as_deref(),
    ) {
        Ok(files) => files,
        Err(error) => {
            let _ = persist_save_state(service, game_id, SaveState::Unknown);
            let outcome = StepOutcome {
                failed_items: vec!["OFFICIAL_SAVE_CLEANUP".to_owned()],
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": false,
                    "saveFilesDeleted": false,
                    "scanError": error.code,
                })),
                ..StepOutcome::default()
            };
            return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
        }
    };
    let prune_roots = crate::game_delete::save_directory_prune_roots(&stored);
    let report = crate::game_delete::delete_candidates(&fresh, &prune_roots);
    if !report.all_removed() {
        if let Some(state) =
            crate::game_delete::save_state_for_remaining_files(&stored, report.remaining_files)
        {
            let _ = persist_save_state(service, game_id, state);
        }
        let error = api_error(
            crate::game_delete::ERR_FILES_INCOMPLETE,
            format!(
                "官方卸载器已退出且游戏程序已消失，但清理登记存档未完全成功：已删除 {} 个文件，仍有 {} 个文件（失败 {} 个）；卡片保留，失败的删除不会自动重试",
                report.deleted_files, report.remaining_files, report.failed.len()
            ),
            "CHECK_PERMISSIONS_THEN_REPLAN",
        );
        let outcome = StepOutcome {
            removed_bytes: report.deleted_bytes,
            failed_items: report
                .failed
                .iter()
                .map(|failure| failure.path.clone())
                .collect(),
            detail: Some(json!({
                "mode": "OFFICIAL",
                "cardRemoved": false,
                "programExists": false,
                "saveFilesDeleted": false,
                "plannedFiles": report.planned_files,
                "plannedBytes": report.planned_bytes,
                "deletedFiles": report.deleted_files,
                "deletedBytes": report.deleted_bytes,
                "remainingFiles": report.remaining_files,
                "remainingBytes": report.remaining_bytes,
                "failedFiles": report.failed,
                "prunedDirs": report.pruned_dirs,
            })),
            ..StepOutcome::default()
        };
        return fail_step_then_finish(store, task_id, step_id, outcome, error, emit);
    }
    if !stored.roots.is_empty() && stored.save_state != SaveState::Missing {
        if let Err(error) = persist_save_state(service, game_id, SaveState::Missing) {
            return mark_waiting_user(store, task_id, state_persist_error(&error), emit);
        }
    }
    match lock_service(service).and_then(|mut guard| guard.remove_game_record(game_id)) {
        Ok(()) => {
            let outcome = StepOutcome {
                removed_bytes: report.deleted_bytes,
                detail: Some(json!({
                    "mode": "OFFICIAL",
                    "cardRemoved": true,
                    "programExists": false,
                    "saveFilesDeleted": report.deleted_files,
                    "deletedBytes": report.deleted_bytes,
                    "remainingFiles": report.remaining_files,
                    "failedFiles": report.failed,
                    "prunedDirs": report.pruned_dirs,
                })),
                ..StepOutcome::default()
            };
            complete_step(store, task_id, step_id, outcome, emit)?;
            finish_succeeded(store, task_id, emit)
        }
        Err(error) => mark_waiting_user(store, task_id, error, emit),
    }
}
