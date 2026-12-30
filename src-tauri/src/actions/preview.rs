//! 差异预览与 staging（RESTORE / RESTORE_AND_LAUNCH）
//!
use super::*;

pub(crate) fn preview_error(message: impl Into<String>) -> ApiError {
    api_error(ERR_RESTORE_PREVIEW_MISSING, message, "REPLAN")
}

/// 生成 staging 解包和差异预览。只读目标存档，只写应用数据目录里的 staging/preview。
pub(crate) fn prepare_restore(
    data_dir: &Path,
    stored: &StoredGame,
    snapshot_id: &str,
) -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
    let info = verify_local_snapshot(data_dir, &stored.game_id, snapshot_id)?;
    let dir = snapshot_dir(data_dir, &stored.game_id, snapshot_id);
    let limits = SaveLimits::default();
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照清单: {error}"),
            "REPLAN",
        )
    })?;
    let preview_id = Uuid::new_v4().to_string();
    let staging = staging_dir(data_dir, &preview_id);
    let result = (|| -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
        let staged = stage_package(
            &manifest_bytes,
            &dir.join(ARCHIVE_FILE_NAME),
            &info.manifest_sha256,
            &staging,
            &limits,
        )?;
        let targets: Vec<RestoreTarget> = stored
            .roots
            .iter()
            .map(|root| {
                RestoreTarget::new(&root.root_id, PathBuf::from(&root.path))
                    .with_directory_strategy(DirectoryStrategy::Merge)
            })
            .collect();
        // 目录根统一用 MERGE：只替换快照中登记的文件，不删除根内其它文件（更保守）。
        let preview = preview_restore(&staged, &targets, DirectoryStrategy::Merge)?;
        let previews = previews_dir(data_dir);
        fs::create_dir_all(&previews).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        let bytes = serde_json::to_vec(&preview).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法序列化恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        fs::write(previews.join(format!("{preview_id}.json")), &bytes).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        Ok((preview_id.clone(), sha256_bytes(&bytes), preview, info))
    })();
    if result.is_err() {
        cleanup_preview(data_dir, &preview_id);
    }
    result
}

pub(crate) fn cleanup_preview(data_dir: &Path, preview_id: &str) {
    if !is_safe_segment(preview_id) {
        return;
    }
    let _ = fs::remove_dir_all(staging_dir(data_dir, preview_id));
    let _ = fs::remove_file(previews_dir(data_dir).join(format!("{preview_id}.json")));
    let _ = fs::remove_file(previews_dir(data_dir).join(format!("{preview_id}.manifest.json")));
}

pub(crate) fn load_restore_preview(
    data_dir: &Path,
    preview_id: &str,
    expected_digest: &str,
) -> AppResult<RestorePlan> {
    if !is_safe_segment(preview_id) {
        return Err(preview_error("恢复预览标识无效，请重新预检"));
    }
    let bytes = fs::read(previews_dir(data_dir).join(format!("{preview_id}.json")))
        .map_err(|_| preview_error("恢复差异预览已不存在（可能已过期或被清理），请重新预检"))?;
    if sha256_bytes(&bytes) != expected_digest {
        return Err(api_error(
            ERR_RESTORE_PREVIEW_CHANGED,
            "恢复差异预览与计划登记的摘要不一致，请重新预检",
            "REPLAN",
        ));
    }
    let preview: RestorePlan = serde_json::from_slice(&bytes)
        .map_err(|_| preview_error("恢复差异预览内容已损坏，请重新预检"))?;
    Ok(preview)
}

/// 用原始本地快照重新建立 staging，并确认在同一个计划/预览下目标未变化。
/// 正常路径下 staging 是 planAction 生成并持续存在的；只有 staging 被清理时才会重新解包。
pub(crate) fn ensure_staged_snapshot(
    data_dir: &Path,
    game_id: &str,
    preview_id: &str,
    preview: &RestorePlan,
) -> AppResult<StagedSnapshot> {
    let limits = SaveLimits::default();
    let snapshot_dir = snapshot_dir(data_dir, game_id, &preview.snapshot_id);
    let manifest_path = snapshot_dir.join(MANIFEST_FILE_NAME);
    let manifest_bytes = fs::read(&manifest_path).map_err(|_| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本地快照 {} 的清单已不存在，无法恢复", preview.snapshot_id),
            "REPLAN",
        )
    })?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    if manifest_sha256 != preview.manifest_sha256 {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "本地快照在预检后发生变化（清单摘要不同），请重新预检",
            "REPLAN",
        ));
    }
    let staging = staging_dir(data_dir, preview_id);
    if !staging.exists() {
        let archive = snapshot_dir.join(ARCHIVE_FILE_NAME);
        verify_package(&manifest_bytes, &archive, &manifest_sha256, &limits)?;
        stage_package(
            &manifest_bytes,
            &archive,
            &manifest_sha256,
            &staging,
            &limits,
        )?;
    }
    let manifest = parse_manifest(&manifest_bytes, &limits)?;
    let staged = StagedSnapshot {
        manifest_json: manifest_bytes,
        manifest_sha256,
        archive_sha256: manifest.archive.sha256.clone(),
        manifest,
        staging_dir: staging,
        limits,
    };
    verify_staged(&staged)?;
    let fresh = preview_restore(&staged, &preview.targets, preview.default_strategy)?;
    if fresh != *preview {
        return Err(api_error(
            save_codes::RESTORE_PLAN_STALE,
            "预览后本地存档发生了变化，请重新生成差异预览后再恢复",
            "REPLAN",
        ));
    }
    Ok(staged)
}

pub(crate) fn preview_manifest_path(data_dir: &Path, preview_id: &str) -> PathBuf {
    previews_dir(data_dir).join(format!("{preview_id}.manifest.json"))
}

pub(crate) fn verified_cloud_to_info(verified: &crate::cloud::VerifiedCloudSnapshot) -> SnapshotInfo {
    SnapshotInfo {
        snapshot_id: verified.snapshot_id.clone(),
        game_id: verified.game_id.clone(),
        game_name: verified.manifest.game_name.clone(),
        created_at: verified.manifest.created_at.clone(),
        parent_id: verified.manifest.parent_id.clone(),
        file_count: verified.file_count,
        total_bytes: verified.total_bytes,
        manifest_sha256: verified.manifest_sha256.clone(),
        archive_sha256: verified.archive_sha256.clone(),
        source: "CLOUD".to_owned(),
    }
}

/// Download, independently verify and stage a cloud snapshot entirely inside app data, then
/// compute a read-only diff against locally registered roots. Never writes game files.
pub(crate) fn prepare_cloud_restore(
    data_dir: &Path,
    stored: &StoredGame,
    binding_id: &str,
    snapshot_id: &str,
) -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
    let verified = crate::cloud::download_cloud_snapshot_to_cache(
        data_dir,
        Some(binding_id),
        &stored.game_id,
        snapshot_id,
    )?;
    let info = verified_cloud_to_info(&verified);
    let limits = SaveLimits::default();
    let preview_id = Uuid::new_v4().to_string();
    let staging = staging_dir(data_dir, &preview_id);
    let result = (|| -> AppResult<(String, String, RestorePlan, SnapshotInfo)> {
        let staged = stage_package(
            &verified.manifest_bytes,
            &verified.archive_path,
            &verified.manifest_sha256,
            &staging,
            &limits,
        )?;
        if staged.manifest.game_id != stored.game_id {
            return Err(api_error(
                "CLOUD_SNAPSHOT_GAME_MISMATCH",
                "云端快照归属的游戏与本机登记不一致，拒绝恢复",
                "REPLAN",
            ));
        }
        let targets: Vec<RestoreTarget> = stored
            .roots
            .iter()
            .map(|root| {
                RestoreTarget::new(&root.root_id, PathBuf::from(&root.path))
                    .with_directory_strategy(DirectoryStrategy::Merge)
            })
            .collect();
        let preview = preview_restore(&staged, &targets, DirectoryStrategy::Merge)?;
        let previews = previews_dir(data_dir);
        fs::create_dir_all(&previews).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        let bytes = serde_json::to_vec(&preview).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法序列化恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        fs::write(previews.join(format!("{preview_id}.json")), &bytes).map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法写入恢复差异预览: {error}"),
                "CHECK_DISK",
            )
        })?;
        // The exact verified manifest is kept beside the preview so crash-recovery final
        // fact verification does not trust a mutable cloud cache or a local snapshot.
        fs::write(
            preview_manifest_path(data_dir, &preview_id),
            &verified.manifest_bytes,
        )
        .map_err(|error| {
            api_error(
                "RESTORE_PREVIEW_IO",
                format!("无法保存恢复校验用清单: {error}"),
                "CHECK_DISK",
            )
        })?;
        Ok((preview_id.clone(), sha256_bytes(&bytes), preview, info))
    })();
    if result.is_err() {
        cleanup_preview(data_dir, &preview_id);
    }
    result
}

pub(crate) fn plan_cloud_restore_action(
    data_dir: &Path,
    store: &JobStore,
    stored: &StoredGame,
    action: JobAction,
    binding_id: &str,
    snapshot_id: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<PlanActionView> {
    if !matches!(action, JobAction::Restore | JobAction::RestoreAndLaunch) {
        return Err(bad_input("云端恢复只支持 RESTORE 或 RESTORE_AND_LAUNCH"));
    }
    let snapshot_id = snapshot_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            api_error(
                ERR_SNAPSHOT_REQUIRED,
                "从云端快照恢复需要先选择一个 snapshotId",
                "CHOOSE_SNAPSHOT",
            )
        })?
        .to_owned();
    if action == JobAction::RestoreAndLaunch
        && crate::path_policy::canonical_program(Path::new(&stored.program_path)).is_err()
    {
        return Err(api_error(
            "GAME_MISSING",
            "找不到游戏程序，请重新关联或选择仅恢复存档",
            "RELINK_PROGRAM",
        ));
    }
    let (preview_id, digest, preview, info) =
        prepare_cloud_restore(data_dir, stored, binding_id, &snapshot_id)?;
    let mut plan_input = CreatePlanInput::new(&stored.game_id, action);
    plan_input.binding_id = Some(binding_id.to_owned());
    plan_input.snapshot_id = Some(snapshot_id.clone());
    plan_input.options = json!({
        "previewId": preview_id,
        "previewDigest": digest,
        "cloudBindingId": binding_id,
        "cloudSnapshotId": snapshot_id,
        "cloudManifestSha256": info.manifest_sha256,
        "cloudArchiveSha256": info.archive_sha256,
    });
    plan_input.required_confirmations = vec!["REPLACE_LOCAL".to_owned()];
    plan_input.target_fingerprint = Some(digest);
    match store.create_plan(plan_input, now) {
        Ok(plan) => Ok(PlanActionView {
            plan,
            message: "云端备份已通过校验。".to_owned(),
            restore_preview: Some(preview),
            snapshot: Some(info),
            recovery: None,
            delete_preview: None,
        }),
        Err(error) => {
            cleanup_preview(data_dir, &preview_id);
            Err(error)
        }
    }
}

/// 执行和恢复任务只使用预检绑定的归档，重新校验清单、归档和目标差异。
pub(crate) fn ensure_staged_cloud_snapshot(
    data_dir: &Path,
    game_id: &str,
    preview_id: &str,
    preview: &RestorePlan,
    binding_id: &str,
    snapshot_id: &str,
) -> AppResult<StagedSnapshot> {
    let binding = crate::cloud::require_operational_binding(data_dir, None)?;
    if binding.binding_id != binding_id
        || !is_safe_segment(game_id)
        || !is_safe_segment(snapshot_id)
    {
        return Err(preview_error("网盘绑定或快照标识已变化，请重新预检"));
    }
    let manifest_bytes = fs::read(preview_manifest_path(data_dir, preview_id))
        .map_err(|_| preview_error("云端恢复清单不可用，请重新预检"))?;
    let limits = SaveLimits::default();
    let manifest = parse_manifest(&manifest_bytes, &limits)?;
    if sha256_bytes(&manifest_bytes) != preview.manifest_sha256
        || manifest.game_id != game_id
        || manifest.snapshot_id != snapshot_id
        || manifest.snapshot_id != preview.snapshot_id
    {
        return Err(api_error(
            save_codes::RESTORE_PLAN_MISMATCH,
            "云端快照在预检后发生变化（清单摘要或归属不同），请重新预检",
            "REPLAN",
        ));
    }
    let archive = crate::cloud::cloud_cache_root(data_dir)
        .join(&binding.binding_id)
        .join(game_id)
        .join(snapshot_id)
        .join(ARCHIVE_FILE_NAME);
    let staging = staging_dir(data_dir, preview_id);
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|error| {
            api_error(
                "RESTORE_STAGING_IO",
                format!("无法重建恢复 staging 目录: {error}"),
                "CHECK_DISK",
            )
        })?;
    }
    let staged = stage_package(
        &manifest_bytes,
        &archive,
        &preview.manifest_sha256,
        &staging,
        &limits,
    )
    .map_err(|_| preview_error("云端缓存不可用或校验失败，请重新预检"))?;
    let fresh = preview_restore(&staged, &preview.targets, preview.default_strategy)?;
    if fresh != *preview {
        return Err(api_error(
            save_codes::RESTORE_PLAN_STALE,
            "预览后本地存档发生了变化，请重新生成差异预览后再恢复",
            "REPLAN",
        ));
    }
    Ok(staged)
}
