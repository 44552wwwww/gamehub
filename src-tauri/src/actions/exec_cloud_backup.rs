//! CLOUD_BACKUP：冻结打包 -> 流式上传 -> 全新连接完整回读/校验/隔离解包 -> 记录云端快照
//!     不删除本地存档、不把 saveState 写成 OFFLOADED，也没有任何 REMOVE 步骤。
//!
use super::*;

pub(crate) struct CloudBackupPackage {
    pub(crate) manifest: SnapshotManifest,
    pub(crate) manifest_bytes: Vec<u8>,
    pub(crate) manifest_sha256: String,
    pub(crate) archive_path: PathBuf,
    pub(crate) archive_sha256: String,
    pub(crate) archive_size: u64,
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
}

pub(crate) fn cloud_backup_binding_ids(options: &Value) -> Option<(String, String)> {
    let binding_id = options
        .get("bindingId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))?
        .to_owned();
    let snapshot_id = options
        .get("snapshotId")
        .and_then(Value::as_str)
        .filter(|value| is_safe_segment(value))?
        .to_owned();
    Some((binding_id, snapshot_id))
}

pub(crate) fn load_cloud_backup_package(
    data_dir: &Path,
    task_id: &str,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<CloudBackupPackage> {
    let dir = cloud_backup_task_dir(data_dir, task_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本任务的冻结快照清单不可读: {error}"),
            "REPLAN",
        )
    })?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    let archive_path = dir.join(ARCHIVE_FILE_NAME);
    let verified = verify_package(
        &manifest_bytes,
        &archive_path,
        &manifest_sha256,
        &SaveLimits::default(),
    )?;
    if verified.manifest.game_id != game_id || verified.manifest.snapshot_id != snapshot_id {
        return Err(api_error(
            "CLOUD_BACKUP_PACKAGE_MISMATCH",
            "本任务的冻结快照归属与任务计划不一致，拒绝上传或记录",
            "REPLAN",
        ));
    }
    Ok(CloudBackupPackage {
        archive_sha256: verified.archive_sha256,
        archive_size: verified.manifest.archive.size,
        file_count: verified.file_count,
        total_bytes: verified.total_bytes,
        manifest: verified.manifest,
        manifest_bytes,
        manifest_sha256,
        archive_path,
    })
}

pub(crate) fn readback_matches_package(
    verified: &crate::cloud::VerifiedCloudSnapshot,
    package: &CloudBackupPackage,
) -> bool {
    verified.game_id == package.manifest.game_id
        && verified.snapshot_id == package.manifest.snapshot_id
        && verified.manifest_sha256 == package.manifest_sha256
        && verified.archive_sha256 == package.archive_sha256
        && verified.archive_size == package.archive_size
        && verified.file_count == package.file_count
        && verified.total_bytes == package.total_bytes
}

/// 由已完整回读校验的冻结包构造离线索引条目；这些字段与回读实际值逐一相等
/// （`readback_matches_package` 已核对），所以记录后 `cloudState` 变为 `AVAILABLE`。
pub(crate) fn cloud_backup_snapshot_info(
    package: &CloudBackupPackage,
    binding_id: &str,
) -> crate::cloud::CloudSnapshotInfo {
    crate::cloud::CloudSnapshotInfo {
        snapshot_id: package.manifest.snapshot_id.clone(),
        game_id: package.manifest.game_id.clone(),
        game_name: package.manifest.game_name.clone(),
        parent_id: package.manifest.parent_id.clone(),
        created_at: package.manifest.created_at.clone(),
        file_count: package.file_count,
        total_bytes: package.total_bytes,
        archive_size: package.archive_size,
        manifest_sha256: package.manifest_sha256.clone(),
        archive_sha256: package.archive_sha256.clone(),
        binding_id: binding_id.to_owned(),
        source: crate::cloud::CloudSnapshotSource::Cloud,
    }
}

pub(crate) fn cloud_backup_readback_mismatch_error() -> ApiError {
    api_error(
        "CLOUD_READBACK_MISMATCH",
        "云端备份与上传前的副本不一致，本地存档未改动",
        "KEEP_LOCAL",
    )
}

/// 旧 `OFFLOAD` 任务（已受理、被中断或等待恢复）的唯一处理：安全失败。
/// 不调用删除/上传/云端写操作，不改 `saveState`，不删除冻结包或任何云端对象；
/// 只把仍未确认的 Intent 步骤关闭为失败并把任务标成 `FAILED`，避免卡在可重试状态。
pub(crate) fn retire_legacy_offload_task(
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let log = store.get_task_log(task_id)?;
    if log.task.state == TaskState::Finished {
        return Ok(());
    }
    let error = offload_removed_error().with_task_id(Some(task_id.to_owned()));
    let outcome = StepOutcome {
        failed_items: vec![ERR_OFFLOAD_REMOVED.to_owned()],
        detail: Some(json!({
            "legacyOffload": true,
            "localFilesDeleted": 0,
            "cloudObjectsDeleted": 0,
            "uploadResent": false,
        })),
        ..StepOutcome::default()
    };
    let open_steps: Vec<String> = log
        .steps
        .iter()
        .filter(|step| step.status == StepStatus::Intent)
        .map(|step| step.step_id.clone())
        .collect();
    for step_id in open_steps {
        let event = store.fail_step_with(
            task_id,
            &step_id,
            outcome.clone(),
            error.clone(),
            Utc::now(),
        )?;
        emit(event);
    }
    let event = store.mark_waiting_user(task_id, error, Utc::now())?;
    emit(event);
    finish_failed(store, task_id, emit)
}

pub(crate) fn stage_local_snapshot_package(
    data_dir: &Path,
    task_id: &str,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<CloudBackupPackage> {
    verify_local_snapshot(data_dir, game_id, snapshot_id)?;
    let source = snapshot_dir(data_dir, game_id, snapshot_id);
    let target = cloud_backup_task_dir(data_dir, task_id);
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).map_err(|error| {
        api_error(
            "CLOUD_BACKUP_LOCAL_SNAPSHOT",
            &format!("无法准备本地快照上传副本：{error}"),
            "RETRY",
        )
    })?;
    for file in [MANIFEST_FILE_NAME, ARCHIVE_FILE_NAME] {
        fs::copy(source.join(file), target.join(file)).map_err(|error| {
            api_error(
                "CLOUD_BACKUP_LOCAL_SNAPSHOT",
                &format!("无法复制已校验的本地快照：{error}"),
                "RETRY",
            )
        })?;
    }
    load_cloud_backup_package(data_dir, task_id, game_id, snapshot_id)
}

pub(crate) fn execute_cloud_backup(
    service: &Arc<Mutex<AppService>>,
    store: &JobStore,
    task_id: &str,
    emit: &mut dyn FnMut(TaskChangedEvent),
) -> AppResult<()> {
    let initial_log = store.get_task_log(task_id)?;
    if initial_log.task.state == TaskState::Finished {
        return Ok(());
    }
    // 通用 resume 核对若仍留下 Intent（例如只读回读暂时不可达），这里不得绕过它
    // 另开步骤或重发上传；等用户下一次显式 resumeTask。
    if initial_log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Intent)
    {
        return Ok(());
    }
    let game_id = initial_log.accepted.game_id.clone();
    if initial_log
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Failed)
    {
        return finish_failed(store, task_id, emit);
    }
    let data_dir = read_data_dir(service)?;
    let (binding_id, snapshot_id) = match cloud_backup_binding_ids(&initial_log.accepted.options) {
        Some(ids) => ids,
        None => {
            return finish_failed_with(
                store,
                task_id,
                bad_input("CLOUD_BACKUP 计划缺少有效的 bindingId 或 snapshotId，请重新预检"),
                emit,
            )
        }
    };
    if let Err(error) = crate::cloud::require_operational_binding(&data_dir, Some(&binding_id)) {
        return finish_failed_with(store, task_id, error, emit);
    }
    let stored = match read_stored_game(service, &game_id) {
        Ok(stored) => stored,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let has_completed = |log: &TaskLogView, kind: &str| {
        log.steps
            .iter()
            .any(|step| step.kind == kind && step.status == StepStatus::Completed)
    };

    if !has_completed(&initial_log, KIND_CLOUD_BACKUP_PACKAGE) {
        if has_completed(&initial_log, KIND_CLOUD_BACKUP_UPLOAD)
            || has_completed(&initial_log, KIND_CLOUD_BACKUP_VERIFY)
        {
            return finish_failed_with(
                store,
                task_id,
                api_error(
                    "CLOUD_BACKUP_PACKAGE_MISSING",
                    "找不到上传前的副本，无法核对。未重复上传，本地存档未改动。",
                    "REPLAN",
                ),
                emit,
            );
        }
        let source_local_snapshot = initial_log
            .accepted
            .options
            .get("localSnapshotId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if source_local_snapshot.is_none() && stored.roots.is_empty() {
            return finish_failed_with(store, task_id, not_configured_error(), emit);
        }
        let step_id = next_step_id(&initial_log.steps, "cloud-backup-package");
        let task_dir = cloud_backup_task_dir(&data_dir, task_id);
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "rootIds": stored.roots.iter().map(|root| root.root_id.clone()).collect::<Vec<_>>(),
            "keepsLocalFiles": true,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_PACKAGE,
            intent,
            emit,
        )?;
        emit(store.update_progress(task_id, "PACKING", 0, 0, Utc::now())?);
        let meta = SnapshotMeta {
            game_id: game_id.clone(),
            game_name: stored.name.clone(),
            snapshot_id: snapshot_id.clone(),
            parent_id: None,
            created_at: Some(now_local_rfc3339()),
        };
        let package_result = if let Some(local_snapshot_id) = source_local_snapshot.as_deref() {
            stage_local_snapshot_package(&data_dir, task_id, &game_id, local_snapshot_id)
        } else {
            create_snapshot(&stored.roots, &meta, &task_dir, &SaveLimits::default()).map(
                |package| CloudBackupPackage {
                    manifest: package.manifest,
                    manifest_bytes: package.manifest_bytes,
                    manifest_sha256: package.manifest_sha256,
                    archive_path: package.archive_path,
                    archive_sha256: package.archive_sha256,
                    archive_size: package.archive_size,
                    file_count: package.file_count,
                    total_bytes: package.total_bytes,
                },
            )
        };
        match package_result {
            Ok(package) => {
                let outcome = StepOutcome {
                    detail: Some(json!({
                        "snapshotId": snapshot_id,
                        "bindingId": binding_id,
                        "fileCount": package.file_count,
                        "totalBytes": package.total_bytes,
                        "archiveSize": package.archive_size,
                        "archiveSha256": package.archive_sha256,
                        "manifestSha256": package.manifest_sha256,
                        "localStagingOnly": true,
                        "keepsLocalFiles": true,
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Err(error) => {
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_PACKAGE".to_owned()],
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        }
    }

    let package = match load_cloud_backup_package(&data_dir, task_id, &game_id, &snapshot_id) {
        Ok(package) => package,
        Err(error) => return finish_failed_with(store, task_id, error, emit),
    };
    let after_package = store.get_task_log(task_id)?;
    if !has_completed(&after_package, KIND_CLOUD_BACKUP_UPLOAD) {
        // 只要存在上传步骤记录（无论状态），就不能再次发送 PUT：结果可能未知，
        // 只能由 resume 的只读回读核对。Intent/Failed 已在上方处理，这里防御异常日志。
        if after_package
            .steps
            .iter()
            .any(|step| step.kind == KIND_CLOUD_BACKUP_UPLOAD)
        {
            return finish_failed_with(
                store,
                task_id,
                api_error(
                    "CLOUD_BACKUP_STATE_CONFLICT",
                    "上传结果未知，请核对云端备份。未重复上传，本地存档未改动。",
                    "REPLAN",
                ),
                emit,
            );
        }
        let step_id = next_step_id(&after_package.steps, "cloud-backup-upload");
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "archiveSha256": package.archive_sha256,
            "manifestSha256": package.manifest_sha256,
            "archiveSize": package.archive_size,
            "keepsLocalFiles": true,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_UPLOAD,
            intent,
            emit,
        )?;
        // Approximate upload progress is time-estimated in TaskStrip from the known
        // archive size; completed_bytes stays 0 because OpenList/WebDAV exposes no
        // real Quark upload byte counter.
        emit(store.update_progress(task_id, "UPLOADING", 0, package.archive_size, Utc::now())?);
        match crate::cloud::upload_snapshot_package(
            &data_dir,
            Some(&binding_id),
            &package.archive_path,
            &package.manifest_bytes,
        ) {
            Ok(published) => {
                let outcome = StepOutcome {
                    retained_items: vec![snapshot_id.clone()],
                    detail: Some(json!({
                        "snapshotId": snapshot_id,
                        "bindingId": binding_id,
                        "gameId": game_id,
                        "archiveSize": published.snapshot.archive_size,
                        "archiveSha256": published.snapshot.archive_sha256,
                        "manifestSha256": published.snapshot.manifest_sha256,
                        "uploadSubmitted": true,
                        "independentReadback": "PENDING_CLOUD_BACKUP_VERIFY",
                        "keepsLocalFiles": true,
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Err(error) => {
                // upload_snapshot_package handles lost PUT responses internally with
                // read-only reconciliation and never sends a second PUT. Any error here is
                // final for this attempt; local files are untouched.
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_UPLOAD".to_owned()],
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
        }
    }

    let after_upload = store.get_task_log(task_id)?;
    if !has_completed(&after_upload, KIND_CLOUD_BACKUP_VERIFY) {
        let step_id = next_step_id(&after_upload.steps, "cloud-backup-readback");
        let intent = json!({
            "gameId": game_id,
            "snapshotId": snapshot_id,
            "bindingId": binding_id,
            "expectedArchiveSha256": package.archive_sha256,
        });
        begin_step(
            store,
            task_id,
            &step_id,
            KIND_CLOUD_BACKUP_VERIFY,
            intent,
            emit,
        )?;
        emit(store.update_progress(task_id, "VERIFYING", 0, 0, Utc::now())?);
        match crate::cloud::verify_newly_uploaded_cloud_snapshot(
            &data_dir,
            Some(&binding_id),
            &package.manifest_bytes,
        ) {
            Ok(verified) if readback_matches_package(&verified, &package) => {
                let outcome = StepOutcome {
                    retained_items: vec![snapshot_id.clone(), binding_id.clone()],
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
                    })),
                    ..StepOutcome::default()
                };
                complete_step(store, task_id, &step_id, outcome, emit)?;
            }
            Ok(_) => {
                let error = cloud_backup_readback_mismatch_error();
                let outcome = StepOutcome {
                    failed_items: vec!["CLOUD_BACKUP_READBACK".to_owned()],
                    detail: Some(json!({ "localFilesDeleted": 0, "keepsLocalFiles": true })),
                    ..StepOutcome::default()
                };
                return fail_step_then_finish(store, task_id, &step_id, outcome, error, emit);
            }
            Err(error) => {
                // Read-only verification failure: keep the Intent open and local files intact.
                // A later explicit resumeTask retries only this read-only verification.
                let waiting = api_error(
                    &error.code,
                    format!(
                        "云备份校验未完成：{}。本地存档未改动，继续核对不会重复上传。",
                        error.message
                    ),
                    "RETRY_TASK",
                )
                .with_task_id(Some(task_id.to_owned()));
                return mark_waiting_user(store, task_id, waiting, emit);
            }
        }
    }

    // Verify step is Completed: either in this run or by a prior resume's read-only
    // verification. Record the verified snapshot in the offline cloud index so a restart
    // shows cloudState=AVAILABLE and the snapshot is restorable. No local save state or
    // local file is touched.
    let snapshot_info = cloud_backup_snapshot_info(&package, &binding_id);
    if let Err(error) = crate::cloud::record_verified_cloud_snapshot(&data_dir, &snapshot_info) {
        let waiting = api_error(
            &error.code,
            format!(
                "云备份已校验，本机记录保存失败：{}。继续核对只会补写记录。",
                error.message
            ),
            "RETRY_TASK",
        )
        .with_task_id(Some(task_id.to_owned()));
        return mark_waiting_user(store, task_id, waiting, emit);
    }
    let automatic = initial_log
        .accepted
        .options
        .get("automatic")
        .and_then(Value::as_bool)
        == Some(true);
    // Serialize the small settings write with the user's toggle. No network I/O
    // under the service mutex. A failed receipt must never trigger retention.
    let recorded = {
        let _guard = lock_service(service)?;
        crate::auto_backup::record_upload(&data_dir, &package.manifest, &snapshot_info, automatic)
    };
    if let Err(error) = recorded {
        return mark_waiting_user(
            store,
            task_id,
            error.with_task_id(Some(task_id.to_owned())),
            emit,
        );
    }
    // Retention is a separate best-effort step. Its failure must not replay the upload.
    let cleanup_failed = automatic
        && crate::auto_backup::prune_verified_automatic(&data_dir, &snapshot_info).is_err();
    emit(store.update_progress(
        task_id,
        if cleanup_failed {
            "RETENTION_DEFERRED"
        } else {
            "VERIFYING"
        },
        package.archive_size,
        package.archive_size,
        Utc::now(),
    )?);
    finish_succeeded(store, task_id, emit)
}
