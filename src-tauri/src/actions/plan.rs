//! 计划预检：AppService::plan_action / acceptAction / resume / cancel
//!
use super::*;

impl AppService {
    pub fn plan_action(&mut self, input: PlanActionInput) -> AppResult<PlanActionView> {
        self.prepare_plan(input)?.run()
    }

    pub(crate) fn prepare_plan(&mut self, input: PlanActionInput) -> AppResult<ActionPreflight> {
        let action = JobAction::parse(&input.action)?;
        // OFFLOAD 已下线：无论是否有网盘连接、本地状态如何，都直接给出业务错误。
        // 这里早于任何读取/写入/占用检查，保证不创建计划、不改动任务或文件。
        if action == JobAction::Offload {
            return Err(offload_removed_error());
        }
        self.reap_processes();
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        if game_id.is_empty() {
            return Err(bad_input("gameId 不能为空"));
        }
        let stored = self.stored_game(&game_id)?;
        let options = input.options.clone().unwrap_or_else(|| json!({}));
        if !options.is_object() {
            return Err(bad_input("options 必须是 JSON 对象"));
        }

        // UNINSTALL 仍需单独授权；CLOUD_BACKUP 在下面只有真实绑定通过只读探针后才可规划。
        if action == JobAction::Uninstall {
            return Err(disabled_action_error(action));
        }
        if action == JobAction::DeleteGame && stored.save_state == SaveState::Unknown {
            return Err(api_error(
                "SAVE_STATE_UNKNOWN",
                "本地进度状态为 UNKNOWN，无法确认删除范围；请先检查存档位置，再重新预检删除游戏",
                "CHECK_PATH",
            ));
        }
        self.ensure_action_process_available(&game_id)?;
        let store = self.job_store()?;
        if let Some(active) = store
            .list_tasks()?
            .into_iter()
            .find(|task| blocks_action(task, &game_id, action, &options))
        {
            return Err(task_busy_error(&active.task_id));
        }
        let others = if action == JobAction::DeleteGame {
            self.all_stored_games()
                .into_iter()
                .filter(|game| game.game_id != game_id)
                .collect()
        } else {
            Vec::new()
        };
        Ok(ActionPreflight {
            data_dir: self.data_dir.clone(),
            store,
            stored,
            others,
            input,
            options,
            action,
        })
    }
}

// Snapshotted under the service lock. Slow hashing/downloads do not block process
// heartbeats. accept_action rechecks the process, job exclusivity and target freshness.
pub(crate) struct ActionPreflight {
    pub(crate) data_dir: PathBuf,
    pub(crate) store: Arc<JobStore>,
    pub(crate) stored: StoredGame,
    pub(crate) others: Vec<StoredGame>,
    pub(crate) input: PlanActionInput,
    pub(crate) options: Value,
    pub(crate) action: JobAction,
}
impl ActionPreflight {
    pub(crate) fn run(self) -> AppResult<PlanActionView> {
        let Self {
            store,
            stored,
            others,
            input,
            options,
            action,
            ..
        } = self;
        let game_id = stored.game_id.clone();
        let now = Utc::now();

        match action {
            JobAction::Backup => {
                ensure_only_options(&options, &[])?;
                ensure_local_progress_state(stored.save_state, "备份本地存档")?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                let snapshot_id = format!("snap-{}", Uuid::new_v4());
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({
                    "snapshotId": snapshot_id,
                    "localOnly": true,
                    "rootsDigest": roots_digest(&stored.roots),
                });
                plan_input.target_fingerprint = Some(scan_fingerprint(&scanned));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将 {} 个文件（{}）备份到本机，不上传网盘。",
                        scanned.files.len(),
                        display_size(scanned.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }
            JobAction::Restore | JobAction::RestoreAndLaunch => {
                ensure_only_options(&options, &[])?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let binding_id = input
                    .binding_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                if let Some(binding_id) = binding_id {
                    return plan_cloud_restore_action(
                        &self.data_dir,
                        &store,
                        &stored,
                        action,
                        &binding_id,
                        input.snapshot_id.as_deref(),
                        now,
                    );
                }
                let snapshot_id = input
                    .snapshot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        api_error(
                            ERR_SNAPSHOT_REQUIRED,
                            "从本地快照恢复需要先选择一个 snapshotId",
                            "CHOOSE_SNAPSHOT",
                        )
                    })?
                    .to_owned();
                if action == JobAction::RestoreAndLaunch
                    && crate::path_policy::canonical_program(Path::new(&stored.program_path))
                        .is_err()
                {
                    return Err(api_error(
                        "GAME_MISSING",
                        "找不到游戏程序，请重新关联或选择仅恢复存档",
                        "RELINK_PROGRAM",
                    ));
                }
                let (preview_id, digest, preview, info) =
                    prepare_restore(&self.data_dir, &stored, &snapshot_id)?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.snapshot_id = Some(snapshot_id);
                plan_input.options = json!({ "previewId": preview_id, "previewDigest": digest });
                plan_input.required_confirmations = vec!["REPLACE_LOCAL".to_owned()];
                plan_input.target_fingerprint = Some(digest);
                match store.create_plan(plan_input, now) {
                    Ok(plan) => Ok(PlanActionView {
                        plan,
                        message: "请核对本地文件变化。".to_owned(),
                        restore_preview: Some(preview),
                        snapshot: Some(info),
                        recovery: None,
                        delete_preview: None,
                    }),
                    Err(error) => {
                        cleanup_preview(&self.data_dir, &preview_id);
                        Err(error)
                    }
                }
            }
            JobAction::ClearLocal => {
                ensure_only_options(&options, &[])?;
                ensure_local_progress_state(stored.save_state, "清空本地存档")?;
                if stored.roots.is_empty() {
                    return Err(not_configured_error());
                }
                let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({ "rootsDigest": roots_digest(&stored.roots) });
                plan_input.required_confirmations = vec!["CLEAR_LOCAL".to_owned()];
                plan_input.target_fingerprint = Some(scan_fingerprint(&scanned));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将清空 {} 个文件（{}）。清空前会在本机保存并校验副本，可撤销。",
                        scanned.files.len(),
                        display_size(scanned.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }
            JobAction::UndoClear => {
                ensure_only_options(&options, &["recoveryId"])?;
                let recovery_id = options
                    .get("recoveryId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        api_error(
                            "RECOVERY_ID_REQUIRED",
                            "撤销清空需要提供 options.recoveryId（来自 listRecoveryItems）",
                            "LIST_RECOVERY",
                        )
                    })?
                    .to_owned();
                ensure_local_progress_state(stored.save_state, "撤销清空")?;
                let token = RecoveryToken::parse(&recovery_id)?;
                let bundle = find_recovery_bundle(&self.data_dir, &game_id, token.as_str())?;
                if bundle.record.undone_at.is_some() {
                    return Err(recovery_already_used());
                }
                if !recovery_roots_match(&bundle.record, &stored.roots) {
                    return Err(recovery_target_changed());
                }
                verify_recovery_bundle_files(&bundle)?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = json!({ "recoveryId": token.as_str() });
                plan_input.target_fingerprint = Some(sha256_bytes(token.as_str().as_bytes()));
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: "将本地存档还原到清空前的状态。".to_owned(),
                    restore_preview: None,
                    snapshot: None,
                    recovery: Some(recovery_item(&game_id, &bundle)),
                    delete_preview: None,
                })
            }
            JobAction::CloudBackup => {
                ensure_only_options(&options, &["automatic", "localSnapshotId"])?;
                let automatic = match options.get("automatic") {
                    Some(Value::Bool(value)) => *value,
                    None => false,
                    _ => return Err(bad_input("automatic 必须是布尔值")),
                };
                let local_snapshot_id = match options.get("localSnapshotId") {
                    Some(Value::String(value)) if !value.trim().is_empty() => {
                        Some(value.trim().to_owned())
                    }
                    Some(Value::String(_)) => return Err(bad_input("localSnapshotId 不能为空")),
                    Some(Value::Null) | None => None,
                    Some(_) => return Err(bad_input("localSnapshotId 必须是字符串")),
                };
                if automatic && !crate::auto_backup::get_setting(&self.data_dir, &game_id)?.enabled
                {
                    return Err(bad_input("已关闭退出自动云备份"));
                }
                if input
                    .snapshot_id
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                {
                    return Err(bad_input(
                        "CLOUD_BACKUP 的 snapshotId 由后端生成，不能在预检时指定已有快照",
                    ));
                }
                ensure_local_progress_state(stored.save_state, "上传云备份")?;
                let binding = crate::cloud::require_operational_binding(
                    &self.data_dir,
                    input.binding_id.as_deref(),
                )?;
                let local_snapshot = local_snapshot_id
                    .as_deref()
                    .map(|id| verify_local_snapshot(&self.data_dir, &game_id, id))
                    .transpose()?;
                let scanned = if local_snapshot.is_none() {
                    if stored.roots.is_empty() {
                        return Err(not_configured_error());
                    }
                    let scanned = scan_roots(&stored.roots, &SaveLimits::default())?;
                    if scanned.files.is_empty() {
                        return Err(api_error(
                            save_codes::SAVE_EMPTY,
                            "当前登记存档没有文件，无法上传云备份",
                            "CHECK_PATH",
                        ));
                    }
                    Some(scanned)
                } else {
                    None
                };
                let source = if automatic { "auto" } else { "manual" };
                let snapshot_id = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.snapshot_id.clone())
                    .unwrap_or_else(|| format!("snap-{source}-{}", Uuid::new_v4()));
                let file_count = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.file_count)
                    .or_else(|| scanned.as_ref().map(|scanned| scanned.files.len()))
                    .unwrap_or(0);
                let total_bytes = local_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.total_bytes)
                    .or_else(|| scanned.as_ref().map(|scanned| scanned.total_bytes))
                    .unwrap_or(0);
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.binding_id = Some(binding.binding_id.clone());
                plan_input.snapshot_id = Some(snapshot_id.clone());
                let mut plan_options = json!({
                    "snapshotId": snapshot_id,
                    "bindingId": binding.binding_id,
                    "localOnly": false,
                    "automatic": automatic,
                });
                if let Some(local_snapshot) = &local_snapshot {
                    plan_options["localSnapshotId"] = json!(local_snapshot.snapshot_id);
                } else {
                    plan_options["rootsDigest"] = json!(roots_digest(&stored.roots));
                }
                plan_input.options = plan_options;
                // 上传云备份保留本地，不属于危险操作，无需额外确认项。
                plan_input.required_confirmations = Vec::new();
                plan_input.target_fingerprint =
                    Some(if let Some(local_snapshot) = &local_snapshot {
                        local_snapshot.manifest_sha256.clone()
                    } else {
                        scan_fingerprint(scanned.as_ref().expect("root scan exists"))
                    });
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "将 {} 个文件（{}）上传至「{}」并校验，保留本地存档。",
                        file_count,
                        display_size(total_bytes),
                        binding.label
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: None,
                })
            }

            JobAction::DeleteGame => {
                let cloud_count =
                    crate::game_delete::cached_cloud_backup_count(&self.data_dir, &game_id);
                let material = crate::game_delete::build_delete_plan(
                    &self.data_dir,
                    &stored,
                    &others,
                    &options,
                    cloud_count,
                )?;
                let mut plan_input = CreatePlanInput::new(&game_id, action);
                plan_input.options = material.plan_options;
                plan_input.required_confirmations = material.required_confirmations.clone();
                plan_input.target_fingerprint = Some(material.target_fingerprint.clone());
                let preview = material.preview.clone();
                let plan = store.create_plan(plan_input, now)?;
                Ok(PlanActionView {
                    plan,
                    message: format!(
                        "涉及 {} 个文件（{}），保留云端备份、本地快照和清空前副本。",
                        preview.total_files,
                        display_size(preview.total_bytes)
                    ),
                    restore_preview: None,
                    snapshot: None,
                    recovery: None,
                    delete_preview: Some(preview),
                })
            }
            JobAction::Offload => Err(offload_removed_error()),
            JobAction::Uninstall => Err(disabled_action_error(action)),
        }
    }
}

impl AppService {
    /// 受理 startAction：先做受控动作与互斥检查，再由 `JobStore::accept` 原子地校验
    /// 计划有效期、确认项、幂等键并持久化任务目录 + 索引。这里不做任何文件副作用。
    pub fn accept_action(&mut self, input: StartActionInput) -> AppResult<AcceptResult> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let plan = store.get_plan(&input.plan_id)?;
        // 旧 OFFLOAD 计划（包括已持久化在 jobs/plans 里的）永远不能再被受理。
        if plan.action == JobAction::Offload {
            return Err(offload_removed_error());
        }
        if plan.action == JobAction::Uninstall {
            return Err(disabled_action_error(plan.action));
        }
        let request_exists = store.get_request(&input.request_id).is_ok();
        if !request_exists {
            if let Some(active) = store
                .list_tasks()?
                .into_iter()
                .find(|task| blocks_action(task, &plan.game_id, plan.action, &plan.options))
            {
                return Err(task_busy_error(&active.task_id));
            }
            let _stored = self.stored_game(&plan.game_id)?;
            self.ensure_action_process_available(&plan.game_id)?;
            self.validate_plan_freshness(&plan)?;
        }
        store.accept(
            &input.plan_id,
            &input.request_id,
            &input.confirmations,
            Utc::now(),
        )
    }

    /// 受理前的目标新鲜度检查：预检后若登记或目标已变化，计划必须重新生成，不能被消费。
    /// 已过期的计划留给 `JobStore::accept` 返回权威的 `PLAN_EXPIRED`。
    fn validate_plan_freshness(&self, plan: &JobPlan) -> AppResult<()> {
        if Utc::now() >= plan.expires_at {
            return Ok(());
        }
        let stored = self.stored_game(&plan.game_id)?;
        let changed = || {
            api_error(
                "PLAN_TARGET_CHANGED",
                "预检之后游戏登记或目标发生了变化，请重新预检并确认",
                "REPLAN",
            )
        };
        match plan.action {
            JobAction::CloudBackup
                if plan
                    .options
                    .get("localSnapshotId")
                    .and_then(Value::as_str)
                    .is_some() =>
            {
                let local_snapshot_id = plan
                    .options
                    .get("localSnapshotId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                verify_local_snapshot(&self.data_dir, &plan.game_id, local_snapshot_id)
                    .map_err(|_| changed())?;
                let binding_id = plan
                    .binding_id
                    .as_deref()
                    .or_else(|| plan.options.get("bindingId").and_then(Value::as_str))
                    .ok_or_else(changed)?;
                let binding =
                    crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                        .map_err(|_| changed())?;
                if plan.options.get("automatic").and_then(Value::as_bool) == Some(true)
                    && (!crate::auto_backup::get_setting(&self.data_dir, &plan.game_id)?.enabled
                        || crate::cloud::require_operational_binding(&self.data_dir, None)?
                            .binding_id
                            != binding_id)
                {
                    return Err(changed());
                }
                if binding.binding_id != binding_id {
                    return Err(changed());
                }
            }
            JobAction::Backup | JobAction::ClearLocal | JobAction::CloudBackup => {
                let expected = plan
                    .options
                    .get("rootsDigest")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                if expected != roots_digest(&stored.roots) {
                    return Err(changed());
                }
                if plan.action == JobAction::CloudBackup {
                    let binding_id = plan
                        .binding_id
                        .as_deref()
                        .or_else(|| plan.options.get("bindingId").and_then(Value::as_str))
                        .ok_or_else(changed)?;
                    let binding =
                        crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                            .map_err(|_| changed())?;
                    if plan.options.get("automatic").and_then(Value::as_bool) == Some(true)
                        && (!crate::auto_backup::get_setting(&self.data_dir, &plan.game_id)?
                            .enabled
                            || crate::cloud::require_operational_binding(&self.data_dir, None)?
                                .binding_id
                                != binding_id)
                    {
                        return Err(changed());
                    }
                    if binding.binding_id != binding_id {
                        return Err(changed());
                    }
                }
            }
            JobAction::Offload => return Err(offload_removed_error()),
            JobAction::Restore | JobAction::RestoreAndLaunch => {
                let preview_id = plan
                    .options
                    .get("previewId")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                let digest = plan
                    .options
                    .get("previewDigest")
                    .and_then(Value::as_str)
                    .ok_or_else(changed)?;
                let preview = load_restore_preview(&self.data_dir, preview_id, digest)?;
                let preview_targets: BTreeSet<(String, String)> = preview
                    .targets
                    .iter()
                    .map(|target| {
                        (
                            target.root_id.to_lowercase(),
                            normalize_path_key(&target.path.to_string_lossy()),
                        )
                    })
                    .collect();
                let current: BTreeSet<(String, String)> = stored
                    .roots
                    .iter()
                    .map(|root| (root.root_id.to_lowercase(), normalize_path_key(&root.path)))
                    .collect();
                if preview_targets != current {
                    return Err(changed());
                }
                if let Some(binding_id) = plan.options.get("cloudBindingId").and_then(Value::as_str)
                {
                    crate::cloud::require_operational_binding(&self.data_dir, Some(binding_id))
                        .map_err(|_| changed())?;
                }
                if plan.action == JobAction::RestoreAndLaunch
                    && crate::path_policy::canonical_program(Path::new(&stored.program_path))
                        .is_err()
                {
                    return Err(api_error(
                        "GAME_MISSING",
                        "游戏程序已不可用，请重新关联或选择仅恢复存档",
                        "RELINK_PROGRAM",
                    ));
                }
            }
            JobAction::UndoClear => {
                let recovery_id = plan
                    .options
                    .get("recoveryId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let bundle = find_recovery_bundle(&self.data_dir, &plan.game_id, recovery_id)
                    .map_err(|_| changed())?;
                if bundle.record.undone_at.is_some()
                    || !recovery_roots_match(&bundle.record, &stored.roots)
                {
                    return Err(changed());
                }
            }
            JobAction::DeleteGame => {
                let others: Vec<StoredGame> = self
                    .all_stored_games()
                    .into_iter()
                    .filter(|game| game.game_id != plan.game_id)
                    .collect();
                crate::game_delete::verify_delete_plan(
                    &self.data_dir,
                    &stored,
                    &others,
                    &plan.options,
                )?;
            }
            JobAction::Uninstall => {}
        }
        Ok(())
    }

    /// `resumeTask` 的前置检查：只有保守状态（重启后的 CHECKING / WAITING_USER）可恢复核对。
    pub fn prepare_resume(&mut self, input: &TaskIdInput) -> AppResult<TaskView> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let log = store.get_task_log(&input.task_id)?;
        match log.task.state {
            TaskState::Checking | TaskState::WaitingUser => {
                ensure_worker_idle(&store)?;
                Ok(log.task)
            }
            TaskState::Finished => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务已经结束，无需恢复核对",
                "REFRESH",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::Accepted | TaskState::Running => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务仍在执行中，无需恢复核对；请等待任务事件",
                "WAIT_OR_VIEW_TASK",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::RollingBack => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务正在回滚，请等待回滚结果，不要同时执行恢复核对",
                "WAIT_OR_VIEW_TASK",
            )
            .with_task_id(Some(input.task_id.clone()))),
        }
    }

    /// 安全取消：只允许没有任何步骤记录的 CHECKING 任务（重启后还没开始任何步骤）。
    /// `begin_step` 先于任何文件/进程副作用落盘，所以 `steps.is_empty()` 才能证明没有已发生
    /// 的副作用、也没有待写回的业务状态。已有 Completed/Failed 步骤（例如 CLEAR 已清文件但
    /// 还没写 `saveState=NEW_GAME`、RESTORE/UNDO 已应用）必须交给 resumeTask 收尾，不能取消。
    pub fn cancel_task(&mut self, input: TaskIdInput) -> AppResult<TaskView> {
        self.reap_processes();
        self.check_ready()?;
        let store = self.job_store()?;
        let log = store.get_task_log(&input.task_id)?;
        let has_open_step = log
            .steps
            .iter()
            .any(|step| step.status == StepStatus::Intent);
        let cannot_cancel = |message: &str| {
            api_error(ERR_TASK_CANNOT_CANCEL, message, "WAIT_OR_VIEW_TASK")
                .with_task_id(Some(input.task_id.clone()))
        };
        match log.task.state {
            TaskState::Finished => Err(api_error(
                jobs::ERR_TASK_STATE_CONFLICT,
                "任务已经完成，不能再取消",
                "REFRESH",
            )
            .with_task_id(Some(input.task_id.clone()))),
            TaskState::Accepted | TaskState::Running | TaskState::RollingBack => {
                Err(cannot_cancel("任务正在执行，请等待结果"))
            }
            TaskState::WaitingUser => Err(cannot_cancel("本地状态尚未更新完成，请继续核对")),
            TaskState::Checking => {
                if has_open_step {
                    return Err(cannot_cancel("上次操作结果未知，请继续核对"));
                }
                if !log.steps.is_empty() {
                    return Err(cannot_cancel("任务已执行部分步骤，请继续核对"));
                }
                let event =
                    store.finish_task(&input.task_id, TaskOutcome::Cancelled, Utc::now())?;
                Ok(event.task_view())
            }
        }
    }

    /// 列出某游戏的本地受管快照（按创建时间倒序）。只列本机快照，不冒充云端版本。
    pub fn list_snapshots(&mut self, input: ListSnapshotsInput) -> AppResult<ListSnapshotsResult> {
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        self.stored_game(&game_id)?;
        Ok(ListSnapshotsResult {
            snapshots: list_snapshots_for(&self.data_dir, &game_id),
        })
    }

    pub fn list_recovery_items(
        &mut self,
        input: ListRecoveryItemsInput,
    ) -> AppResult<ListRecoveryItemsResult> {
        self.check_ready()?;
        let game_id = input.game_id.trim().to_owned();
        if !is_safe_segment(&game_id) {
            return Err(bad_input("gameId 不合法"));
        }
        self.stored_game(&game_id)?;
        let items: Vec<RecoveryItem> =
            scan_recovery_bundles(&recovery_dir(&self.data_dir, &game_id))
                .iter()
                .filter(|bundle| input.include_undone || bundle.record.undone_at.is_none())
                .map(|bundle| recovery_item(&game_id, bundle))
                .collect();
        Ok(ListRecoveryItemsResult { items })
    }
}
