    use super::*;
    use crate::jobs::CreatePlanInput;
    use crate::models::{LibraryFile, StoredAppearance, StoredGame, SCHEMA_VERSION};
    use tempfile::TempDir;

    #[test]
    fn automatic_backup_only_bypasses_another_games_pending_upload() {
        let mut task = TaskView {
            task_id: "pending".into(),
            game_id: "other".into(),
            request_id: "original".into(),
            binding_id: None,
            snapshot_id: None,
            action: "CLOUD_BACKUP".into(),
            state: TaskState::WaitingUser,
            seq: 1,
            progress: None,
            error: None,
            result: None,
        };
        let automatic = json!({"automatic": true});
        for state in [TaskState::Checking, TaskState::WaitingUser] {
            task.state = state;
            assert!(!blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &automatic
            ));
            assert!(blocks_action(
                &task,
                "other",
                JobAction::CloudBackup,
                &automatic
            ));
            assert!(blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &json!({})
            ));
            assert!(blocks_action(
                &task,
                "game",
                JobAction::DeleteGame,
                &automatic
            ));
        }
        for state in [
            TaskState::Accepted,
            TaskState::Running,
            TaskState::RollingBack,
        ] {
            task.state = state;
            assert!(blocks_action(
                &task,
                "game",
                JobAction::CloudBackup,
                &automatic
            ));
        }
        task.action = "DELETE_GAME".into();
        task.state = TaskState::WaitingUser;
        assert!(blocks_action(
            &task,
            "game",
            JobAction::CloudBackup,
            &automatic
        ));
        task.state = TaskState::Finished;
        assert!(!blocks_action(
            &task,
            "game",
            JobAction::CloudBackup,
            &automatic
        ));
    }

    struct Fixture {
        _tmp: TempDir,
        data_dir: PathBuf,
        saves: PathBuf,
        program: PathBuf,
        game_id: String,
        service: Arc<Mutex<AppService>>,
    }

    fn write_file(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    impl Fixture {
        fn new(save_files: &[(&str, &[u8])]) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            // Windows 的进程临时目录可能是 8.3 短名（C:\Users\RUNNER~1），业务侧会把
            // 路径展开成长名（C:\Users\runneradmin），两种写法指向同一目录却字符串不等。
            // 先把测试根目录展开成长名，跟真实机器上的行为保持一致。
            let root = dunce::canonicalize(tmp.path()).unwrap_or_else(|_| tmp.path().to_path_buf());
            let saves = root.join("Saves");
            fs::create_dir_all(&saves).unwrap();
            for (name, bytes) in save_files {
                write_file(&saves, name, bytes);
            }
            let program = root.join("Game").join("Demo.exe");
            write_file(&root, "Game/Demo.exe", b"MZ-gamehub-actions-test");
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let game_id = "game-test-fixture".to_owned();
            let stamp = "2026-12-25T12:00:00+08:00".to_owned();
            let library = LibraryFile {
                schema_version: SCHEMA_VERSION.to_owned(),
                next_sequence: 2,
                games: vec![StoredGame {
                    game_id: game_id.clone(),
                    revision: 1,
                    name: "夹具游戏".to_owned(),
                    program_path: program.to_string_lossy().into_owned(),
                    roots: vec![SaveRoot {
                        root_id: "root-1".to_owned(),
                        kind: RootKind::Directory,
                        path: saves.to_string_lossy().into_owned(),
                    }],
                    appearance: StoredAppearance::default(),
                    rules_version: 1,
                    save_state: SaveState::Local,
                    created_at: stamp.clone(),
                    updated_at: stamp,
                }],
            };
            crate::persistence::save_library(&data_dir, &library).unwrap();
            let service = Arc::new(Mutex::new(AppService::open_at(data_dir.clone())));
            Fixture {
                _tmp: tmp,
                data_dir,
                saves,
                program,
                game_id,
                service,
            }
        }

        fn reopen(&self) -> Arc<Mutex<AppService>> {
            Arc::new(Mutex::new(AppService::open_at(self.data_dir.clone())))
        }

        fn plan(
            &self,
            action: &str,
            snapshot_id: Option<&str>,
            options: Option<Value>,
        ) -> AppResult<PlanActionView> {
            let mut service = self.service.lock().unwrap();
            service.plan_action(PlanActionInput {
                game_id: self.game_id.clone(),
                action: action.to_owned(),
                binding_id: None,
                snapshot_id: snapshot_id.map(str::to_owned),
                options,
            })
        }

        fn accept(
            &self,
            plan: &PlanActionView,
            request_id: &str,
            confirmations: &[&str],
        ) -> AppResult<AcceptResult> {
            let mut service = self.service.lock().unwrap();
            service.accept_action(StartActionInput {
                plan_id: plan.plan.plan_id.clone(),
                request_id: request_id.to_owned(),
                confirmations: confirmations
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
            })
        }

        fn run_on(
            service: &Arc<Mutex<AppService>>,
            plan: &PlanActionView,
            request_id: &str,
            confirmations: &[&str],
        ) -> TaskView {
            let accepted = {
                let mut guard = service.lock().unwrap();
                guard
                    .accept_action(StartActionInput {
                        plan_id: plan.plan.plan_id.clone(),
                        request_id: request_id.to_owned(),
                        confirmations: confirmations
                            .iter()
                            .map(|value| (*value).to_owned())
                            .collect(),
                    })
                    .expect("accept action")
            };
            let mut events = Vec::new();
            run_action_task(service, &accepted.task.task_id, &mut |event| {
                events.push(event)
            });
            get_task_view(service, &accepted.task.task_id)
        }

        fn run(&self, plan: &PlanActionView, request_id: &str, confirmations: &[&str]) -> TaskView {
            Self::run_on(&self.service, plan, request_id, confirmations)
        }

        fn view(&self, task_id: &str) -> TaskView {
            get_task_view(&self.service, task_id)
        }

        fn tasks(&self) -> Vec<TaskView> {
            let guard = self.service.lock().unwrap();
            guard.job_store().unwrap().list_tasks().unwrap()
        }

        fn log(&self, task_id: &str) -> TaskLogView {
            let guard = self.service.lock().unwrap();
            guard.job_store().unwrap().get_task_log(task_id).unwrap()
        }

        fn backup_now(&self) -> (String, TaskView) {
            let plan = self.plan("BACKUP", None, None).expect("backup plan");
            let snapshot_id = plan
                .plan
                .options
                .get("snapshotId")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let task = self.run(&plan, &format!("req-backup-{}", Uuid::new_v4()), &[]);
            (snapshot_id, task)
        }
    }

    fn get_task_view(service: &Arc<Mutex<AppService>>, task_id: &str) -> TaskView {
        let mut guard = service.lock().unwrap();
        guard
            .get_task(GetTaskInput {
                task_id: task_id.to_owned(),
            })
            .unwrap()
    }

    fn detail(service: &Arc<Mutex<AppService>>, game_id: &str) -> GameDetail {
        let mut guard = service.lock().unwrap();
        guard
            .get_game(GetGameInput {
                game_id: game_id.to_owned(),
            })
            .unwrap()
            .game
    }

    fn list_summary(service: &Arc<Mutex<AppService>>, game_id: &str) -> GameSummary {
        let mut guard = service.lock().unwrap();
        guard
            .list_games()
            .unwrap()
            .games
            .into_iter()
            .find(|game| game.game_id == game_id)
            .unwrap()
    }

    #[test]
    fn plan_sizes_use_readable_binary_units() {
        assert_eq!(display_size(0), "0 B");
        assert_eq!(display_size(1023), "1023 B");
        assert_eq!(display_size(1024), "1.00 KiB");
        assert_eq!(display_size(1536), "1.50 KiB");
        assert_eq!(display_size(300 * 1024 * 1024), "300 MiB");
    }

    #[test]
    fn backup_creates_verified_local_snapshot_and_lists_it() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        assert_eq!(plan.plan.action, JobAction::Backup);
        assert_eq!(plan.message, "将 2 个文件（8 B）备份到本机，不上传网盘。");
        assert!(plan.plan.required_confirmations.is_empty());
        assert!(plan.plan.options.get("localOnly").and_then(Value::as_bool) == Some(true));
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, "req-backup-1", &[]).unwrap();
        assert!(accepted.created);
        assert_eq!(accepted.task.state, TaskState::Accepted);

        let mut events: Vec<TaskChangedEvent> = Vec::new();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        assert!(!events.is_empty());
        let mut last_seq = 0;
        for event in &events {
            assert!(event.seq > last_seq, "taskChanged seq must increase");
            last_seq = event.seq;
            assert_eq!(event.task_id, accepted.task.task_id);
            assert_eq!(event.action, "BACKUP");
        }
        let final_event = events.last().unwrap();
        assert_eq!(final_event.state, TaskState::Finished);
        assert_eq!(final_event.recoverable_error_code, None);

        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none());
        let result = task.result.unwrap();
        assert_eq!(result.completed_steps, vec!["backup-snapshot-1".to_owned()]);
        assert_eq!(result.retained_items, vec![snapshot_id.clone()]);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(result.removed_bytes, 0);

        let snapshot_dir = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id);
        assert!(snapshot_dir.join("save.zip").is_file());
        assert!(snapshot_dir.join("manifest.json").is_file());
        let info = verify_local_snapshot(&fx.data_dir, &fx.game_id, &snapshot_id).unwrap();
        assert_eq!(info.file_count, 2);
        assert_eq!(info.total_bytes, 8);
        assert_eq!(info.source, "LOCAL");

        let listed = fx
            .service
            .lock()
            .unwrap()
            .list_snapshots(ListSnapshotsInput {
                game_id: fx.game_id.clone(),
                binding_id: None,
            })
            .unwrap();
        assert_eq!(listed.snapshots.len(), 1);
        assert_eq!(listed.snapshots[0].snapshot_id, snapshot_id);
        assert_eq!(listed.snapshots[0].source, "LOCAL");

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::Local);
        assert_eq!(summary.cloud_state, CloudState::Disconnected);
        assert!(summary.allowed_actions.contains(&GameAction::Backup));
        assert!(summary.allowed_actions.contains(&GameAction::ClearLocal));
        assert!(summary.allowed_actions.contains(&GameAction::Restore));
        assert!(!summary.allowed_actions.contains(&GameAction::Offload));
        let game_detail = detail(&fx.service, &fx.game_id);
        assert_eq!(game_detail.allowed_actions, summary.allowed_actions);
        assert_eq!(game_detail.save_state, summary.save_state);

        // 原始存档没有被备份动作改动。
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"AAAA");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("slot2.dat")).unwrap(),
            b"BBBB"
        );

        // 同一个 requestId 重放返回原任务，不会创建第二个任务。
        let replay = fx.accept(&plan, "req-backup-1", &[]).unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task.task_id);
        assert_eq!(replay.task.state, TaskState::Finished);
        run_action_task(&fx.service, &task.task_id, &mut |_| {});
        assert_eq!(fx.tasks().len(), 1);
        assert_eq!(fx.tasks()[0].task_id, task.task_id);

        // 不同 requestId 重复提交同一个已受理计划：返回原任务并记录别名。
        let alias = fx.accept(&plan, "req-backup-alias", &[]).unwrap();
        assert!(!alias.created);
        assert_eq!(alias.task.task_id, task.task_id);
        assert_eq!(alias.original_request_id, "req-backup-1");
        let alias_request = fx
            .service
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_request("req-backup-alias")
            .unwrap();
        assert_eq!(alias_request.task_id, task.task_id);
        assert_eq!(alias_request.original_request_id, "req-backup-1");
        assert_eq!(fx.tasks().len(), 1);
    }

    #[test]
    fn backup_rejects_empty_save_without_creating_plan_or_task() {
        let fx = Fixture::new(&[]);
        let error = fx.plan("BACKUP", None, None).unwrap_err();
        assert_eq!(error.code, save_codes::SAVE_EMPTY);
        assert!(fx.tasks().is_empty());
        assert!(!fx.data_dir.join("snapshots").exists());
        let plans_dir = fx.data_dir.join("jobs").join("plans");
        let plan_count = fs::read_dir(&plans_dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        assert_eq!(plan_count, 0, "预检失败不能留下可用的计划");
    }

    #[test]
    fn clear_local_snapshots_recovery_and_undo_restores_local_state() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        assert!(plan.message.contains("在本机保存并校验副本，可撤销"));
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["CLEAR_LOCAL".to_owned()]
        );

        // 确认项不符必须被后端拒绝，而且不能产生任务。
        let wrong = fx.accept(&plan, "req-clear-1", &[]).unwrap_err();
        assert_eq!(wrong.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().is_empty());

        let clear_task = fx.run(&plan, "req-clear-1", &["CLEAR_LOCAL"]);
        assert_eq!(clear_task.state, TaskState::Finished);
        assert!(
            clear_task.error.is_none(),
            "clear should succeed: {:?}",
            clear_task.error
        );
        let result = clear_task.result.clone().unwrap();
        assert_eq!(
            result.completed_steps,
            vec!["clear-local-files-1".to_owned()]
        );
        assert_eq!(result.removed_bytes, 8);
        assert_eq!(result.failed_items, Vec::<String>::new());
        let recovery_id = result.retained_items[0].clone();
        assert!(recovery_id.starts_with("ghrec-"));
        assert!(!fx.saves.join("slot1.dat").exists());
        assert!(!fx.saves.join("nested").join("slot2.dat").exists());

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::NewGame);
        assert_eq!(summary.primary_action, PrimaryAction::StartNew);
        let game_detail = detail(&fx.service, &fx.game_id);
        assert_eq!(game_detail.save_state, SaveState::NewGame);
        assert_eq!(game_detail.primary_action, summary.primary_action);
        assert!(summary.allowed_actions.contains(&GameAction::StartNew));
        assert!(summary.allowed_actions.contains(&GameAction::UndoClear));
        assert!(summary.allowed_actions.contains(&GameAction::Backup));
        assert!(!summary.allowed_actions.contains(&GameAction::Launch));

        // 重启后 NEW_GAME 不会被普通刷新/重开降级成 LOCAL。
        let reopened = fx.reopen();
        let after_reopen = list_summary(&reopened, &fx.game_id);
        assert_eq!(after_reopen.save_state, SaveState::NewGame);
        assert_eq!(after_reopen.primary_action, PrimaryAction::StartNew);
        let reopened_clear = get_task_view(&reopened, &clear_task.task_id);
        assert_eq!(reopened_clear.state, TaskState::Finished);
        assert!(reopened_clear.error.is_none());

        let items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: false,
            })
            .unwrap();
        assert_eq!(items.items.len(), 1);
        assert_eq!(items.items[0].recovery_id, recovery_id);
        assert_eq!(
            items.items[0].task_id.as_deref(),
            Some(clear_task.task_id.as_str())
        );
        assert_eq!(items.items[0].file_count, 2);
        assert_eq!(items.items[0].total_bytes, 8);
        assert_eq!(items.items[0].status, RecoveryStatus::Available);

        // UNDO_CLEAR 必须带 recoveryId。
        let missing_id = fx.plan("UNDO_CLEAR", None, Some(json!({}))).unwrap_err();
        assert_eq!(missing_id.code, "RECOVERY_ID_REQUIRED");
        let undo_plan = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap();
        assert_eq!(
            undo_plan
                .plan
                .options
                .get("recoveryId")
                .and_then(Value::as_str),
            Some(recovery_id.as_str())
        );
        assert!(undo_plan.recovery.is_some());
        let undo_task = fx.run(&undo_plan, "req-undo-1", &[]);
        assert_eq!(undo_task.state, TaskState::Finished);
        assert!(
            undo_task.error.is_none(),
            "undo should succeed: {:?}",
            undo_task.error
        );
        let undo_result = undo_task.result.clone().unwrap();
        assert_eq!(undo_result.restored_files, 2);
        assert_eq!(
            undo_result.completed_steps,
            vec!["undo-clear-restore-1".to_owned()]
        );
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"AAAA");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("slot2.dat")).unwrap(),
            b"BBBB"
        );

        let summary = list_summary(&fx.service, &fx.game_id);
        assert_eq!(summary.save_state, SaveState::Local);
        assert_eq!(summary.primary_action, PrimaryAction::Launch);
        assert!(summary.allowed_actions.contains(&GameAction::Launch));
        assert!(!summary.allowed_actions.contains(&GameAction::UndoClear));
        assert_eq!(
            detail(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );

        let items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: false,
            })
            .unwrap();
        assert!(
            items.items.is_empty(),
            "已撤销的恢复项不能再作为可恢复项列出"
        );
        let all_items = fx
            .service
            .lock()
            .unwrap()
            .list_recovery_items(ListRecoveryItemsInput {
                game_id: fx.game_id.clone(),
                include_undone: true,
            })
            .unwrap();
        assert_eq!(all_items.items.len(), 1);
        assert_eq!(all_items.items[0].status, RecoveryStatus::Undone);

        // 已使用的令牌不能再次生成撤销计划。
        let reused = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap_err();
        assert_eq!(reused.code, ERR_RECOVERY_ALREADY_USED);
    }

    #[test]
    fn restore_previews_then_restores_only_snapshot_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("dir/b.dat", b"two")]);
        let (snapshot_id, _backup_task) = fx.backup_now();

        // 本地出现新进度、额外文件，并缺少一个快照文件。
        write_file(&fx.saves, "a.dat", b"ONE-new");
        write_file(&fx.saves, "extra.dat", b"extra");
        fs::remove_file(fx.saves.join("dir").join("b.dat")).unwrap();

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["REPLACE_LOCAL".to_owned()]
        );
        let preview = plan.restore_preview.clone().expect("preview");
        assert_eq!(preview.create_files, 1);
        assert_eq!(preview.replace_files, 1);
        assert_eq!(preview.delete_files, 0, "MERGE 策略不删除根内其它文件");
        assert_eq!(preview.items.len(), 2);
        assert_eq!(plan.snapshot.as_ref().unwrap().snapshot_id, snapshot_id);
        // 计划阶段不写目标存档。
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"ONE-new");
        assert_eq!(fs::read(fx.saves.join("extra.dat")).unwrap(), b"extra");

        let wrong = fx.accept(&plan, "req-restore-1", &[]).unwrap_err();
        assert_eq!(wrong.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().iter().all(|task| task.action == "BACKUP"));

        let task = fx.run(&plan, "req-restore-1", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "restore should succeed: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.completed_steps, vec!["restore-files-1".to_owned()]);
        assert_eq!(result.restored_files, 2);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("dir").join("b.dat")).unwrap(),
            b"two"
        );
        assert_eq!(fs::read(fx.saves.join("extra.dat")).unwrap(), b"extra");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // staging 与预览文件在任务结束后清理。
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap();
        assert!(!fx.data_dir.join("staging").join(preview_id).exists());

        // 旧进度被保留在回滚副本里（result.retainedItems 记录归档路径）。
        assert_eq!(result.retained_items, vec!["root-1/a.dat".to_owned()]);
    }

    #[test]
    fn restore_with_stale_preview_rejects_without_touching_local_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        // 预览之后用户又玩了一次：目标内容发生变化。
        write_file(&fx.saves, "a.dat", b"after-preview");
        write_file(&fx.saves, "new-local.dat", b"new-local");

        let task = fx.run(&plan, "req-restore-stale", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("stale restore must fail");
        assert_eq!(error.code, save_codes::RESTORE_PLAN_STALE);
        let result = task.result.clone().unwrap();
        // 预览在写入步骤开始前就被发现过期：没有步骤意图、没有写入目标。
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(result.restored_files, 0);
        assert_eq!(result.completed_steps, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"after-preview");
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        assert_eq!(
            fs::read(fx.saves.join("new-local.dat")).unwrap(),
            b"new-local"
        );

        // 过期/stale 之后重新预检可以得到新的计划并成功恢复。
        let fresh = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let task = fx.run(&fresh, "req-restore-fresh", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none(), "{:?}", task.error);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("new-local.dat")).unwrap(),
            b"new-local"
        );
    }

    #[test]
    fn restore_rejects_corrupt_snapshot_or_tampered_staging_before_writing() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        // 1) 篡改 staging：开始执行前再次校验 staging 必须失败且不碰目标。
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let staged_file = fx
            .data_dir
            .join("staging")
            .join(&preview_id)
            .join("root-1")
            .join("a.dat");
        fs::write(&staged_file, b"tampered").unwrap();
        let task = fx.run(&plan, "req-restore-tampered", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("tampered staging must fail");
        assert!(
            matches!(error.code.as_str(), "STAGING_CHANGED" | "STAGING_FAILED"),
            "unexpected code {}",
            error.code
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"local-new");
        assert_eq!(task.result.unwrap().restored_files, 0);

        // 2) 篡改本地快照归档：预检完整校验失败，不生成计划。
        let archive = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id)
            .join("save.zip");
        let mut bytes = fs::read(&archive).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&archive, &bytes).unwrap();
        let error = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap_err();
        assert!(
            error.code.contains("ARCHIVE")
                || error.code.contains("MANIFEST")
                || error.code.contains("SNAPSHOT"),
            "unexpected code {}",
            error.code
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"local-new");
    }

    #[test]
    fn restore_and_launch_launch_failure_reports_restored_not_launched() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");

        let plan = fx
            .plan("RESTORE_AND_LAUNCH", Some(&snapshot_id), None)
            .unwrap();
        assert_eq!(
            plan.plan.required_confirmations,
            vec!["REPLACE_LOCAL".to_owned()]
        );
        let task = fx.run(&plan, "req-ral-1", &["REPLACE_LOCAL"]);
        // 夹具 exe 不是真实可执行程序：恢复必须完成，但启动失败必须如实结束。
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("launch failure must be visible");
        assert_eq!(error.code, ERR_LAUNCH_FAILED);
        assert_eq!(error.next, "RETRY_LAUNCH_ONLY");
        assert!(
            error.message.contains("已恢复") && error.message.contains("未启动"),
            "{}",
            error.message
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.launch_state, "NOT_LAUNCHED");
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.contains(&"LAUNCH".to_owned()));
        assert_eq!(result.completed_steps, vec!["restore-files-1".to_owned()]);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // 已经终态：resumeTask 不会重新恢复或再次启动。
        let resume_error = fx
            .service
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: task.task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(resume_error.code, jobs::ERR_TASK_STATE_CONFLICT);
        assert_eq!(fx.tasks().len(), 2, "backup + restore-and-launch");

        // 仅重试启动：调用 launchGame 不会再次执行恢复（存档内容保持已恢复内容）。
        write_file(&fx.saves, "a.dat", b"already-restored-and-playing");
        let launch_error = fx
            .service
            .lock()
            .unwrap()
            .launch_game(RequestInput {
                game_id: fx.game_id.clone(),
                request_id: "req-launch-retry".to_owned(),
            })
            .unwrap_err();
        assert_eq!(launch_error.code, "LAUNCH_FAILED");
        assert_eq!(
            fs::read(fx.saves.join("a.dat")).unwrap(),
            b"already-restored-and-playing",
            "重试启动不能再次覆盖已恢复/新产生的存档"
        );
    }

    #[test]
    fn offload_is_removed_and_uninstall_is_rejected_with_zero_side_effects() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let before: Vec<(PathBuf, Vec<u8>)> = vec![
            (
                fx.saves.join("a.dat"),
                fs::read(fx.saves.join("a.dat")).unwrap(),
            ),
            (
                fx.saves.join("b.dat"),
                fs::read(fx.saves.join("b.dat")).unwrap(),
            ),
        ];
        let jobs_dir = fx.data_dir.join("jobs");

        let offload = fx.plan("OFFLOAD", None, None).unwrap_err();
        assert_eq!(offload.code, ERR_OFFLOAD_REMOVED);
        assert_eq!(offload.next, "REPLAN");
        // 无绑定/未连接时 CLOUD_BACKUP 必须拒绝，且不留下计划、任务或文件副作用。
        let cloud_backup = fx.plan("CLOUD_BACKUP", None, None).unwrap_err();
        assert_eq!(cloud_backup.code, ERR_CLOUD_NOT_CONNECTED);
        assert_eq!(cloud_backup.next, "CONNECT_STORAGE");
        let uninstall = fx
            .plan("UNINSTALL", None, Some(json!({ "mode": "PORTABLE" })))
            .unwrap_err();
        assert_eq!(uninstall.code, ERR_UNINSTALL_NOT_AUTHORIZED);
        assert!(fx.tasks().is_empty());
        assert!(!fx.data_dir.join("snapshots").exists());
        assert!(!fx.data_dir.join("recovery").exists());
        let plan_count = fs::read_dir(jobs_dir.join("plans"))
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        assert_eq!(plan_count, 0);
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        assert!(fx.program.is_file());

        // 即使有人绕过 planAction 直接往 JobStore 塞入受控计划，accept_action 也拒绝受理。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        for action in [JobAction::Offload, JobAction::Uninstall] {
            let forged = store
                .create_plan(CreatePlanInput::new(&fx.game_id, action), Utc::now())
                .unwrap();
            let error = fx
                .service
                .lock()
                .unwrap()
                .accept_action(StartActionInput {
                    plan_id: forged.plan_id,
                    request_id: format!("req-forged-{}", action.as_str()),
                    confirmations: vec![],
                })
                .unwrap_err();
            let acceptable = match action {
                JobAction::Offload => error.code == ERR_OFFLOAD_REMOVED,
                JobAction::Uninstall => error.code == ERR_UNINSTALL_NOT_AUTHORIZED,
                _ => false,
            };
            assert!(
                acceptable,
                "unexpected code {} for {}",
                error.code,
                action.as_str()
            );
        }
        assert!(fx.tasks().is_empty());
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn legacy_offload_tasks_and_resume_never_delete_local_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("nested/b.dat", b"two")]);
        let before: Vec<(PathBuf, Vec<u8>)> = vec![
            (
                fx.saves.join("a.dat"),
                fs::read(fx.saves.join("a.dat")).unwrap(),
            ),
            (
                fx.saves.join("nested").join("b.dat"),
                fs::read(fx.saves.join("nested").join("b.dat")).unwrap(),
            ),
        ];
        let assert_local_untouched = |fx: &Fixture, before: &[(PathBuf, Vec<u8>)]| {
            for (path, bytes) in before {
                assert_eq!(&fs::read(path).unwrap(), bytes);
            }
            assert_eq!(
                list_summary(&fx.service, &fx.game_id).save_state,
                SaveState::Local
            );
            assert!(fx.program.is_file());
        };

        // 1) 旧版本已受理但尚未执行的 OFFLOAD 任务（绕过新 planAction/acceptAction 直接
        //    构造持久化记录）。直接 run_action_task 也绝不能调用删除。
        let accepted_task = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            let plan = store
                .create_plan(
                    CreatePlanInput::new(&fx.game_id, JobAction::Offload),
                    Utc::now(),
                )
                .unwrap();
            store
                .accept(
                    &plan.plan_id,
                    "req-legacy-accepted",
                    &[] as &[&str],
                    Utc::now(),
                )
                .unwrap()
                .task
                .task_id
        };
        let mut events = Vec::new();
        run_action_task(&fx.service, &accepted_task, &mut |event| events.push(event));
        let task = fx.view(&accepted_task);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().expect("legacy task must fail").code,
            ERR_OFFLOAD_REMOVED
        );
        assert!(task.result.unwrap().completed_steps.is_empty());
        assert_local_untouched(&fx, &before);

        // 2) 旧版本中断在“删除本地”步骤（Intent 已持久化）的 OFFLOAD 任务：模拟重启后
        //    走 resume_action_task，仍然只安全失败，不继续删除。
        let interrupted_task = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            let plan = store
                .create_plan(
                    CreatePlanInput::new(&fx.game_id, JobAction::Offload),
                    Utc::now(),
                )
                .unwrap();
            let task_id = store
                .accept(
                    &plan.plan_id,
                    "req-legacy-interrupted",
                    &[] as &[&str],
                    Utc::now(),
                )
                .unwrap()
                .task
                .task_id;
            store
                .transition_state(&task_id, TaskState::Running, Utc::now())
                .unwrap();
            store
                .begin_step(
                    &task_id,
                    "offload-remove-local-1",
                    "OFFLOAD_REMOVE",
                    Some(json!({ "gameId": fx.game_id, "source": "fresh-readback-evidence" })),
                    Utc::now(),
                )
                .unwrap();
            task_id
        };
        let reopened = fx.reopen();
        let mut events = Vec::new();
        resume_action_task(&reopened, &interrupted_task, &mut |event| {
            events.push(event)
        });
        let task = get_task_view(&reopened, &interrupted_task);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().expect("legacy resume must fail").code,
            ERR_OFFLOAD_REMOVED
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&interrupted_task)
            .unwrap();
        assert!(
            log.steps
                .iter()
                .any(|step| step.kind == "OFFLOAD_REMOVE" && step.status == StepStatus::Failed),
            "旧删除步骤只能被标记为失败，不能完成或重放"
        );
        assert_local_untouched(&fx, &before);
        // 再次 resume 已完成任务不会再执行任何步骤。
        let steps_before = log.steps.len();
        let mut events = Vec::new();
        resume_action_task(&reopened, &interrupted_task, &mut |event| {
            events.push(event)
        });
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&interrupted_task)
            .unwrap();
        assert_eq!(log.steps.len(), steps_before);
        assert_local_untouched(&fx, &before);
    }

    #[test]
    fn cloud_backup_plan_has_no_confirmations_and_failed_upload_keeps_local() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("nested/b.dat", b"two")]);
        // 隔离的可验证绑定记录：只指向回环地址，不读取/接触任何真实 OpenList。
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let binding_id = "binding-cloud-backup-test";
        let stamp = "2026-12-25T12:00:00+08:00";
        let binding = crate::cloud::StorageBindingRecord {
            binding_id: binding_id.to_owned(),
            provider: crate::cloud::BINDING_PROVIDER_ID.to_owned(),
            base_url: format!("http://127.0.0.1:{port}/dav"),
            test_prefix: "runs".to_owned(),
            label: "回环测试绑定".to_owned(),
            username: "gamehub-test".to_owned(),
            credential_file: format!("{binding_id}.dpapi"),
            created_at: stamp.to_owned(),
            verified_at: Some(stamp.to_owned()),
            last_checked_at: Some(stamp.to_owned()),
            last_error: None,
        };
        crate::cloud::save_bindings(
            &fx.data_dir,
            &crate::cloud::StorageBindingsFile {
                schema_version: crate::cloud::BINDINGS_SCHEMA_VERSION.to_owned(),
                active_binding_id: Some(binding_id.to_owned()),
                bindings: vec![binding],
            },
        )
        .unwrap();

        let policy = list_summary(&fx.service, &fx.game_id);
        assert!(policy.allowed_actions.contains(&GameAction::CloudBackup));
        assert!(!policy.allowed_actions.contains(&GameAction::Offload));

        let plan = fx.plan("CLOUD_BACKUP", None, None).unwrap();
        assert_eq!(plan.plan.action, JobAction::CloudBackup);
        assert!(plan
            .message
            .contains("上传至「回环测试绑定」并校验，保留本地存档"));
        assert!(plan.plan.required_confirmations.is_empty());
        assert_eq!(plan.plan.binding_id.as_deref(), Some(binding_id));
        assert_eq!(plan.plan.options["localOnly"], json!(false));
        assert!(plan.plan.options["snapshotId"].as_str().is_some());
        let accepted = fx.accept(&plan, "req-cloud-backup-test", &[]).unwrap();
        assert!(accepted.created);

        // 没有隔离凭据文件时上传必须失败，不能把任务标成成功；本地文件/状态保持不变。
        let mut events = Vec::new();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_some(),
            "未准备隔离凭据的上传不能成功: {:?}",
            task.result
        );
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            fs::read(fx.saves.join("nested").join("b.dat")).unwrap(),
            b"two"
        );
        let log = fx.log(&accepted.task.task_id);
        assert!(
            log.steps.iter().all(|step| !step.kind.contains("REMOVE")),
            "CLOUD_BACKUP 执行链里不应存在任何 REMOVE 步骤"
        );
    }

    #[test]
    fn plan_expiry_confirmation_mismatch_and_request_conflict_are_backend_enforced() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        // 过期计划：直接指向 1 秒前的过期时间；从未被受理过。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        let expired = store
            .create_plan(
                CreatePlanInput {
                    game_id: fx.game_id.clone(),
                    action: JobAction::Backup,
                    binding_id: None,
                    snapshot_id: None,
                    options: json!({ "snapshotId": format!("snap-{}", Uuid::new_v4()), "localOnly": true }),
                    required_confirmations: vec![],
                    allowed_cleanup: vec![],
                    expires_at: Some(Utc::now() - chrono::Duration::seconds(1)),
                    target_fingerprint: None,
                },
                Utc::now(),
            )
            .unwrap();
        drop(store);
        let error = fx
            .service
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: expired.plan_id,
                request_id: "req-expired".to_owned(),
                confirmations: vec![],
            })
            .unwrap_err();
        assert_eq!(error.code, jobs::ERR_PLAN_EXPIRED);
        assert!(fx.tasks().is_empty());

        // 计划有效期之外，确认项 / requestId 冲突都由后端强制。
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let conflict_plan = fx.plan("BACKUP", None, None).unwrap();
        assert!(conflict_plan.plan.plan_id != plan.plan.plan_id);
        let first = fx.run(&plan, "req-idem-1", &[]);
        assert_eq!(first.state, TaskState::Finished);
        assert!(first.error.is_none());

        // 同一个 requestId 换参数（换了计划）必须被拒绝，原任务不受影响。
        let conflict = fx.accept(&conflict_plan, "req-idem-1", &[]).unwrap_err();
        assert_eq!(conflict.code, jobs::ERR_REQUEST_CONFLICT);
        assert_eq!(conflict.task_id.as_deref(), Some(first.task_id.as_str()));
        assert_eq!(fx.tasks().len(), 1);
        assert_eq!(
            fx.view(&first.task_id).result.unwrap().completed_steps,
            first.result.unwrap().completed_steps
        );
    }

    #[test]
    fn failed_backup_is_not_reported_as_success() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        // 预先把输出目录占成非空，模拟快照写出阶段失败。
        let output = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id);
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("junk.txt"), b"occupied").unwrap();

        let task = fx.run(&plan, "req-backup-fail", &[]);
        assert_eq!(task.state, TaskState::Finished);
        let error = task.error.clone().expect("failed backup must carry error");
        assert_eq!(error.code, save_codes::SNAPSHOT_OUTPUT_NOT_EMPTY);
        let result = task.result.clone().unwrap();
        assert!(result.completed_steps.is_empty());
        assert!(result.failed_items.contains(&"CREATE_SNAPSHOT".to_owned()));
        let log = fx.log(&task.task_id);
        assert!(log
            .steps
            .iter()
            .any(|step| step.status == StepStatus::Failed));
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::Local
        );
        // 失败后可以重新预检并成功备份。
        fs::remove_dir_all(&output).unwrap();
        let retry = fx.plan("BACKUP", None, None).unwrap();
        let retry_task = fx.run(&retry, "req-backup-retry", &[]);
        assert_eq!(retry_task.state, TaskState::Finished);
        assert!(retry_task.error.is_none());
    }

    #[test]
    fn cancel_task_refuses_open_intent_and_cancels_only_safe_conservative_tasks() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx.accept(&plan, "req-cancel-1", &["CLEAR_LOCAL"]).unwrap();
        let task_id = accepted.task.task_id.clone();
        // 直接写入步骤意图，模拟进程在步骤开始后崩溃。
        let store = fx.service.lock().unwrap().job_store().unwrap();
        store
            .begin_step(
                &task_id,
                "clear-local-files-1",
                KIND_CLEAR,
                Some(json!({ "gameId": fx.game_id, "recoveryRoot": recovery_dir(&fx.data_dir, &fx.game_id).to_string_lossy() })),
                Utc::now(),
            )
            .unwrap();
        // 运行中的任务不能安全取消。
        let running_cancel = fx
            .service
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(running_cancel.code, ERR_TASK_CANNOT_CANCEL);

        // 重启后：带未确认步骤的任务转 CHECKING，取消必须被拒绝且不能谎报已取消。
        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let open_cancel = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(open_cancel.code, ERR_TASK_CANNOT_CANCEL);
        let still = get_task_view(&reopened, &task_id);
        assert_eq!(still.state, TaskState::Checking);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        // resumeTask 只做核对：没有清空恢复包 → 判定未完成并结束失败，绝不重放删除。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let resumed = get_task_view(&reopened, &task_id);
        assert_eq!(resumed.state, TaskState::Finished);
        let error = resumed
            .error
            .clone()
            .expect("unknown clear outcome must fail");
        assert_eq!(error.code, jobs::RECOVERY_STEP_OUTCOME_UNKNOWN);
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert!(!fx.data_dir.join("recovery").exists());
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // 无步骤、重启后转 CHECKING 的任务：取消是安全的，且不产生任何副作用。
        let plan2 = {
            let mut guard = reopened.lock().unwrap();
            guard
                .plan_action(PlanActionInput {
                    game_id: fx.game_id.clone(),
                    action: "BACKUP".to_owned(),
                    binding_id: None,
                    snapshot_id: None,
                    options: None,
                })
                .unwrap()
        };
        let accepted2 = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: plan2.plan.plan_id.clone(),
                request_id: "req-cancel-safe".to_owned(),
                confirmations: vec![],
            })
            .unwrap();
        let reopened2 = fx.reopen();
        let checking2 = get_task_view(&reopened2, &accepted2.task.task_id);
        assert_eq!(checking2.state, TaskState::Checking);
        let cancelled = reopened2
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: accepted2.task.task_id.clone(),
            })
            .unwrap();
        assert_eq!(cancelled.state, TaskState::Finished);
        assert_eq!(cancelled.error.unwrap().code, "TASK_CANCELLED");
        let snapshot_id = plan2
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap();
        assert!(!fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(snapshot_id)
            .exists());
    }

    #[test]
    fn restart_resume_verifies_committed_restore_and_finishes_without_replaying() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx
            .accept(&plan, "req-restore-resume", &["REPLACE_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();

        // 模拟 worker 已经完成文件恢复并写坏在“步骤结果落盘之前”，随后进程崩溃。
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": fx.data_dir.join("rollback").join(&task_id).to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        execute_restore(&preview, &staged, &rollback_dir).unwrap();
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let mut prepare = reopened.lock().unwrap();
        let prepared = prepare
            .prepare_resume(&TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap();
        assert_eq!(prepared.state, TaskState::Checking);
        drop(prepare);
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "resume after committed restore should succeed: {:?}",
            finished.error
        );
        let result = finished.result.clone().unwrap();
        assert_eq!(result.restored_files, 1);
        assert_eq!(result.failed_items, Vec::<String>::new());
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        // 只有恢复步骤一次，没有生成“重放恢复”的第二个步骤。
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(
            log.steps
                .iter()
                .filter(|step| step.kind == KIND_RESTORE)
                .count(),
            1
        );
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    #[test]
    fn restart_resume_completes_pending_state_persist_only() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx
            .accept(&plan, "req-clear-resume", &["CLEAR_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        // 模拟：清空已经成功、恢复令牌已记录，但在把 saveState 写回 library.json 前崩溃。
        let stored = fx.service.lock().unwrap().stored_game(&fx.game_id).unwrap();
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        let result = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(&task_id, "clear-local-files-1", KIND_CLEAR, Some(json!({ "gameId": fx.game_id, "recoveryRoot": recovery_root.to_string_lossy() })), Utc::now())
                .unwrap();
            let mut probe = ExclusiveOpenProbe;
            clear_local(
                &stored.roots,
                &recovery_root,
                &SaveLimits::default(),
                &mut probe,
            )
            .unwrap()
        };
        write_recovery_sidecar(&result.backup_dir, &task_id, &fx.game_id).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "clear-local-files-1",
                    StepOutcome {
                        retained_items: vec![result.token.as_str().to_owned()],
                        removed_bytes: result.cleared_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
            store
                .mark_waiting_user(
                    &task_id,
                    api_error(ERR_STATE_PERSIST_FAILED, "模拟状态写回失败", "RETRY_TASK"),
                    Utc::now(),
                )
                .unwrap();
        }
        assert!(!fx.saves.join("a.dat").exists());

        let reopened = fx.reopen();
        let waiting = get_task_view(&reopened, &task_id);
        assert_eq!(waiting.state, TaskState::WaitingUser);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "state-only resume must succeed: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(
            log.steps
                .iter()
                .filter(|step| step.kind == KIND_CLEAR)
                .count(),
            1
        );
        assert!(
            !fx.saves.join("a.dat").exists(),
            "resume 不能再次清空或重放文件操作"
        );
        assert!(fx
            .data_dir
            .join("recovery")
            .join(&fx.game_id)
            .join(result.token.as_str())
            .exists());
    }

    #[test]
    fn restart_resume_with_no_steps_runs_remaining_safe_backup_once() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let snapshot_id = plan
            .plan
            .options
            .get("snapshotId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, "req-backup-resume", &[]).unwrap();
        // 没来得及写任何步骤意图就崩溃。
        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &accepted.task.task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let mut events = Vec::new();
        resume_action_task(&reopened, &accepted.task.task_id, &mut |event| {
            events.push(event)
        });
        let finished = get_task_view(&reopened, &accepted.task.task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "resume should complete the not-yet-started backup: {:?}",
            finished.error
        );
        assert!(fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join(&snapshot_id)
            .join("save.zip")
            .is_file());
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&accepted.task.task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
        // 再调用一次 resumeTask：已完成任务被拒绝，不会重复执行。
        let err = reopened
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: accepted.task.task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(err.code, jobs::ERR_TASK_STATE_CONFLICT);
    }

    #[test]
    fn spawned_worker_emits_task_changed_events_until_finished() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let accepted = fx.accept(&plan, "req-spawn-1", &[]).unwrap();
        let events: Arc<Mutex<Vec<TaskChangedEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let handle = spawn_task_worker(
            Arc::clone(&fx.service),
            accepted.task.task_id.clone(),
            move |event| {
                sink.lock().unwrap().push(event);
            },
        )
        .expect("spawn worker");
        handle.join().expect("worker thread joins");
        let events = events.lock().unwrap().clone();
        assert!(
            events.len() >= 2,
            "accept -> running -> finished events expected"
        );
        assert_eq!(events.first().unwrap().state, TaskState::Running);
        assert_eq!(events.last().unwrap().state, TaskState::Finished);
        for pair in events.windows(2) {
            assert!(pair[1].seq > pair[0].seq);
        }
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert!(task.error.is_none());
    }

    #[test]
    fn restore_failure_midway_rolls_back_already_replaced_files() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"A-new");
        write_file(&fx.saves, "b.dat", b"B-new");
        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        // b.dat 只读，让它在 a.dat 已被替换之后失败，触发 saves::restore 的逆序回滚。
        let blocked = fx.saves.join("b.dat");
        let mut permissions = fs::metadata(&blocked).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&blocked, permissions).unwrap();
        let task = fx.run(&plan, "req-restore-rollback", &["REPLACE_LOCAL"]);
        let mut permissions = fs::metadata(&blocked).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&blocked, permissions).unwrap();

        let error = task
            .error
            .clone()
            .expect("mid-restore failure must be visible");
        assert!(
            error.code == save_codes::RESTORE_APPLY_FAILED
                || error.code == save_codes::RESTORE_VERIFY_FAILED
                || error.code == save_codes::RESTORE_ROLLBACK_FAILED,
            "unexpected code {}",
            error.code
        );
        if error.code == save_codes::RESTORE_ROLLBACK_FAILED {
            // 回滚未完成时任务必须停在等待用户，保留步骤意图与回滚日志供 resumeTask 继续。
            assert_eq!(task.state, TaskState::WaitingUser);
            assert!(task.result.is_none());
        } else {
            assert_eq!(task.state, TaskState::Finished);
            let result = task.result.clone().unwrap();
            assert_eq!(result.restored_files, 0, "失败的任务不能统计为已恢复");
            // 回滚完成：两个目标都应回到恢复前的内容。
            assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"A-new");
            assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"B-new");
            assert!(result.failed_items.contains(&"RESTORE_FILES".to_owned()));
        }
        let log = fx.log(&task.task_id);
        assert!(log.steps.iter().any(|step| step.kind == KIND_RESTORE));
    }

    #[cfg(windows)]
    #[test]
    fn restore_and_launch_spawns_registered_program_only_after_restore() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        write_file(&fx.saves, "a.dat", b"local-new");
        // 用一个仓库外的系统小工具当“可执行程序”的临时副本（只放在 tempfile 夹具里，不接触真实游戏）。
        let system_root = std::env::var_os("SystemRoot").map(PathBuf::from);
        let Some(system_root) = system_root else {
            return;
        };
        let source = system_root.join("System32").join("where.exe");
        if !source.is_file() {
            return;
        }
        fs::copy(&source, &fx.program).unwrap();

        let plan = fx
            .plan("RESTORE_AND_LAUNCH", Some(&snapshot_id), None)
            .unwrap();
        let task = fx.run(&plan, "req-ral-ok", &["REPLACE_LOCAL"]);
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "restore-and-launch should succeed: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.launch_state, "LAUNCHED");
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.is_empty());
        assert_eq!(
            result.completed_steps,
            vec!["restore-files-1".to_owned(), "launch-game-1".to_owned()]
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let log = fx.log(&task.task_id);
        assert_eq!(log.steps.len(), 2);
        assert_eq!(log.steps[0].kind, KIND_RESTORE);
        assert_eq!(log.steps[1].kind, KIND_LAUNCH);
        assert!(log
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed));
    }

    #[test]
    fn action_contracts_round_trip_with_camel_case_json() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let value = serde_json::to_value(&plan).unwrap();
        for key in [
            "planId",
            "gameId",
            "action",
            "options",
            "requiredConfirmations",
            "allowedCleanup",
            "createdAt",
            "expiresAt",
            "restorePreview",
            "message",
        ] {
            assert!(
                value.get(key).is_some(),
                "plan view is missing {key}: {value}"
            );
        }
        assert_eq!(value["action"], json!("BACKUP"));
        assert_eq!(value["restorePreview"], json!(null));
        assert_eq!(value["snapshot"], json!(null));
        assert_eq!(value["recovery"], json!(null));
        assert!(value["requiredConfirmations"].is_array());
        assert!(value["allowedCleanup"].is_array());

        // TS 侧传来的 camelCase 输入能按契约反序列化。
        let parsed: PlanActionInput = serde_json::from_value(json!({
            "gameId": "g1",
            "action": "CLEAR_LOCAL",
            "bindingId": null,
            "snapshotId": null,
            "options": {},
        }))
        .unwrap();
        assert_eq!(parsed.game_id, "g1");
        assert_eq!(parsed.action, "CLEAR_LOCAL");
        let start: StartActionInput = serde_json::from_value(json!({
            "requestId": "request-1",
            "planId": "plan-1",
            "confirmations": ["CLEAR_LOCAL"],
        }))
        .unwrap();
        assert_eq!(start.request_id, "request-1");
        assert_eq!(start.confirmations, vec!["CLEAR_LOCAL".to_owned()]);

        // 任务事件依然带齐 taskChanged 所需字段（含 recoverableErrorCode）。
        let accepted = fx.accept(&plan, "req-contract-1", &[]).unwrap();
        let event = TaskChangedEvent::from_task_view(&accepted.task);
        let event_value = serde_json::to_value(&event).unwrap();
        for key in [
            "taskId",
            "gameId",
            "bindingId",
            "snapshotId",
            "seq",
            "recoverableErrorCode",
            "action",
            "state",
        ] {
            assert!(event_value.get(key).is_some(), "taskChanged missing {key}");
        }
        assert_eq!(event_value["action"], json!("BACKUP"));
        assert_eq!(event_value["state"], json!("ACCEPTED"));
    }

    #[test]
    fn a_second_request_is_busy_while_a_task_is_active_and_launch_is_blocked() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan_a = fx.plan("BACKUP", None, None).unwrap();
        let plan_b = fx.plan("BACKUP", None, None).unwrap();
        let first = fx.accept(&plan_a, "req-active-a", &[]).unwrap();
        assert!(first.created);
        assert_eq!(first.task.state, TaskState::Accepted);

        // 新请求（包括另一个游戏的入口）在首版全局互斥下必须得到忙碌，而不是悄悄受理。
        let busy = fx.accept(&plan_b, "req-active-b", &[]).unwrap_err();
        assert_eq!(busy.code, jobs::ERR_TASK_BUSY);
        assert_eq!(busy.task_id.as_deref(), Some(first.task.task_id.as_str()));
        let plan_while_busy = fx.plan("CLEAR_LOCAL", None, None).unwrap_err();
        assert_eq!(plan_while_busy.code, jobs::ERR_TASK_BUSY);
        assert_eq!(fx.tasks().len(), 1);

        // 同一 requestId 的重放仍然返回原任务（不会被忙碌误伤）。
        let replay = fx.accept(&plan_a, "req-active-a", &[]).unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, first.task.task_id);

        // 有未结束任务时不能直接启动游戏。
        let launch_error = fx
            .service
            .lock()
            .unwrap()
            .launch_game(RequestInput {
                game_id: fx.game_id.clone(),
                request_id: "req-launch-busy".to_owned(),
            })
            .unwrap_err();
        assert_eq!(launch_error.code, jobs::ERR_TASK_BUSY);

        // 让第一个任务结束后，先前已预检的第二个计划才能被受理。
        let mut events = Vec::new();
        run_action_task(&fx.service, &first.task.task_id, &mut |event| {
            events.push(event)
        });
        assert_eq!(fx.view(&first.task.task_id).state, TaskState::Finished);
        let second = fx.accept(&plan_b, "req-active-b", &[]).unwrap();
        assert!(second.created);
        assert_ne!(second.task.task_id, first.task.task_id);
    }

    #[test]
    fn plan_for_old_roots_is_rejected_after_registration_changes() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let plan = fx.plan("BACKUP", None, None).unwrap();
        let extra = fx._tmp.path().join("ExtraSaves");
        fs::create_dir_all(&extra).unwrap();
        fs::write(extra.join("x.dat"), b"x").unwrap();
        let mut library = crate::persistence::load_library(&fx.data_dir).unwrap();
        library.games[0].revision += 1;
        library.games[0].roots.push(SaveRoot {
            root_id: "root-2".to_owned(),
            kind: RootKind::Directory,
            path: extra.to_string_lossy().into_owned(),
        });
        crate::persistence::save_library(&fx.data_dir, &library).unwrap();

        let reopened = fx.reopen();
        let error = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: plan.plan.plan_id.clone(),
                request_id: "req-stale-target".to_owned(),
                confirmations: vec![],
            })
            .unwrap_err();
        assert_eq!(error.code, "PLAN_TARGET_CHANGED");
        assert!(!reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .list_tasks()
            .unwrap()
            .iter()
            .any(|task| task.request_id == "req-stale-target"));
        // 新预检按新的登记根集生成计划，可以正常受理。
        let fresh = {
            let mut guard = reopened.lock().unwrap();
            guard
                .plan_action(PlanActionInput {
                    game_id: fx.game_id.clone(),
                    action: "BACKUP".to_owned(),
                    binding_id: None,
                    snapshot_id: None,
                    options: None,
                })
                .unwrap()
        };
        let accepted = reopened
            .lock()
            .unwrap()
            .accept_action(StartActionInput {
                plan_id: fresh.plan.plan_id.clone(),
                request_id: "req-fresh-target".to_owned(),
                confirmations: vec![],
            })
            .unwrap();
        assert!(accepted.created);
    }

    /// 造出“清空后从快照恢复、WAL 已 Committed、步骤仍为 Intent、重启后可用 resumeTask 核对”的现场。
    fn setup_committed_restore_after_clear(
        fx: &Fixture,
        request_id: &str,
    ) -> (String, String, PathBuf) {
        let (snapshot_id, backup_task) = fx.backup_now();
        assert!(backup_task.error.is_none());
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(
            &clear_plan,
            &format!("req-clear-setup-{}", Uuid::new_v4()),
            &["CLEAR_LOCAL"],
        );
        assert!(
            clear_task.error.is_none(),
            "setup clear failed: {:?}",
            clear_task.error
        );
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx.accept(&plan, request_id, &["REPLACE_LOCAL"]).unwrap();
        let task_id = accepted.task.task_id.clone();
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": rollback_dir.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        execute_restore(&preview, &staged, &rollback_dir).unwrap();
        (task_id, snapshot_id, rollback_dir)
    }

    #[test]
    fn cancel_refuses_checking_clear_with_completed_step_and_resume_only_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let accepted = fx
            .accept(&plan, "req-cancel-completed-clear", &["CLEAR_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        // 模拟 worker：清空成功且 complete_step 已落盘，但在写 saveState=NEW_GAME 前进程崩溃。
        let stored = {
            let mut guard = fx.service.lock().unwrap();
            guard.reap_processes();
            guard.stored_game(&fx.game_id).unwrap()
        };
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        let result = {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "clear-local-files-1",
                    KIND_CLEAR,
                    Some(json!({
                        "gameId": fx.game_id,
                        "recoveryRoot": recovery_root.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
            let mut probe = ExclusiveOpenProbe;
            clear_local(
                &stored.roots,
                &recovery_root,
                &SaveLimits::default(),
                &mut probe,
            )
            .unwrap()
        };
        write_recovery_sidecar(&result.backup_dir, &task_id, &fx.game_id).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "clear-local-files-1",
                    StepOutcome {
                        retained_items: vec![result.token.as_str().to_owned()],
                        removed_bytes: result.cleared_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert!(!fx.saves.join("a.dat").exists());

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        let log_before = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log_before.steps.len(), 1);
        assert_eq!(log_before.steps[0].status, StepStatus::Completed);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // 已有 Completed 副作用步骤：取消必须被拒，任务保持 CHECKING，状态不被误写。
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );

        // resume 只把 saveState 写回 NEW_GAME 并结束，不再次清空/生成第二份恢复包。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "state-only resume must succeed: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(!fx.saves.join("a.dat").exists());
        assert!(!fx.saves.join("b.dat").exists());
        let bundles = scan_recovery_bundles(&recovery_root);
        assert_eq!(bundles.len(), 1, "resume 不能再次清空生成第二份恢复包");
        let log_after = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log_after.steps.len(), 1);
        assert_eq!(log_after.steps[0].status, StepStatus::Completed);
        let result = finished.result.clone().unwrap();
        assert_eq!(
            result.completed_steps,
            vec!["clear-local-files-1".to_owned()]
        );
        assert_eq!(result.removed_bytes, 6);
    }

    #[test]
    fn cancel_refuses_checking_restore_with_completed_step_and_resume_verifies_then_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (snapshot_id, _) = fx.backup_now();
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(
            &clear_plan,
            &format!("req-clear-{}", Uuid::new_v4()),
            &["CLEAR_LOCAL"],
        );
        assert!(clear_task.error.is_none());
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let plan = fx.plan("RESTORE", Some(&snapshot_id), None).unwrap();
        let preview_id = plan
            .plan
            .options
            .get("previewId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let digest = plan
            .plan
            .options
            .get("previewDigest")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let accepted = fx
            .accept(&plan, "req-completed-restore", &["REPLACE_LOCAL"])
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        let preview = load_restore_preview(&fx.data_dir, &preview_id, &digest).unwrap();
        let staged =
            ensure_staged_snapshot(&fx.data_dir, &fx.game_id, &preview_id, &preview).unwrap();
        let rollback_dir = fx.data_dir.join("rollback").join(&task_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "restore-files-1",
                    KIND_RESTORE,
                    Some(json!({
                        "previewId": preview_id,
                        "snapshotId": snapshot_id,
                        "rollbackDir": rollback_dir.to_string_lossy(),
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let outcome = execute_restore(&preview, &staged, &rollback_dir).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "restore-files-1",
                    StepOutcome {
                        restored_files: outcome.restored_files,
                        removed_bytes: outcome.removed_bytes,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");

        let reopened = fx.reopen();
        let checking = get_task_view(&reopened, &task_id);
        assert_eq!(checking.state, TaskState::Checking);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );

        // resume 先只读核对最终文件事实，再写 LOCAL 并成功；不重放恢复。
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "completed restore resume must succeed after verification: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let journal = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "不能出现第二次恢复的 WAL"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    #[test]
    fn cancel_refuses_checking_undo_with_completed_step_and_resume_only_writes_state() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let clear_plan = fx.plan("CLEAR_LOCAL", None, None).unwrap();
        let clear_task = fx.run(&clear_plan, "req-clear-undo", &["CLEAR_LOCAL"]);
        assert!(clear_task.error.is_none());
        let recovery_id = clear_task.result.clone().unwrap().retained_items[0].clone();
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let undo_plan = fx
            .plan(
                "UNDO_CLEAR",
                None,
                Some(json!({ "recoveryId": recovery_id })),
            )
            .unwrap();
        let accepted = fx.accept(&undo_plan, "req-undo-completed", &[]).unwrap();
        let task_id = accepted.task.task_id.clone();
        let recovery_root = recovery_dir(&fx.data_dir, &fx.game_id);
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .begin_step(
                    &task_id,
                    "undo-clear-restore-1",
                    KIND_UNDO,
                    Some(json!({
                        "recoveryId": recovery_id,
                        "recoveryRoot": recovery_root.to_string_lossy(),
                        "gameId": fx.game_id,
                    })),
                    Utc::now(),
                )
                .unwrap();
        }
        let token = RecoveryToken::parse(&recovery_id).unwrap();
        let undo_result = undo_clear(&recovery_root, &token).unwrap();
        {
            let store = fx.service.lock().unwrap().job_store().unwrap();
            store
                .complete_step(
                    &task_id,
                    "undo-clear-restore-1",
                    StepOutcome {
                        restored_files: undo_result.restored_files,
                        ..StepOutcome::default()
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        let refused = reopened
            .lock()
            .unwrap()
            .cancel_task(TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_CANNOT_CANCEL);
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "undo resume must succeed after verification: {:?}",
            finished.error
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
        assert!(recovery_root.join(&recovery_id).exists());
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_was_deleted_after_commit() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-deleted");
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        assert_eq!(
            list_summary(&fx.service, &fx.game_id).save_state,
            SaveState::NewGame
        );

        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        let journal_before = read_restore_journal(&rollback_dir).unwrap();
        assert!(journal_before
            .iter()
            .any(|record| matches!(record, JournalRecord::Committed { .. })));
        // WAL 已提交之后，目标文件被删除（普通文件变化，不需要伪造快照）。
        fs::remove_file(fx.saves.join("a.dat")).unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("deleted restored file must fail final verification");
        assert_eq!(error.code, save_codes::RESTORE_VERIFY_FAILED);
        assert_eq!(error.next, "REPLAN");
        let result = finished.result.clone().unwrap();
        assert!(result
            .failed_items
            .contains(&"RESTORE_VERIFY_FINAL".to_owned()));
        assert_eq!(result.completed_steps, Vec::<String>::new());
        assert_eq!(result.restored_files, 0);

        // 不得写 LOCAL、不得重写用户文件、不得重放恢复。
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(
            detail(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(!fx.saves.join("a.dat").exists());
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        let journal_after = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal_after
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "失败核对后不能再次执行恢复"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Failed);
        assert_eq!(
            log.steps[0].outcome.as_ref().unwrap().failed_items,
            vec!["RESTORE_VERIFY_FINAL".to_owned()]
        );
        // 终态之后 resumeTask 不能再重跑。
        let again = reopened
            .lock()
            .unwrap()
            .prepare_resume(&TaskIdInput {
                task_id: task_id.clone(),
            })
            .unwrap_err();
        assert_eq!(again.code, jobs::ERR_TASK_STATE_CONFLICT);
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_was_modified_after_commit() {
        let fx = Fixture::new(&[("a.dat", b"one"), ("b.dat", b"two")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-modified");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        // WAL 已提交之后，用户/游戏写入了另一版内容（长度与摘要都不同）。
        write_file(&fx.saves, "a.dat", b"user-new-progress");
        let expected_bytes = fs::read(fx.saves.join("a.dat")).unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("modified restored file must fail final verification");
        assert_eq!(error.code, save_codes::RESTORE_VERIFY_FAILED);
        assert!(error.message.contains("指纹不匹配"), "{}", error.message);
        let result = finished.result.clone().unwrap();
        assert!(result
            .failed_items
            .contains(&"RESTORE_VERIFY_FINAL".to_owned()));
        assert_eq!(result.completed_steps, Vec::<String>::new());
        // 不覆盖用户新内容、不写 LOCAL、不重放恢复。
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), expected_bytes);
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert_eq!(fs::read(fx.saves.join("b.dat")).unwrap(), b"two");
        let journal_after = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal_after
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn resume_rejects_committed_restore_when_restored_file_became_a_directory() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (task_id, _snapshot_id, _rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-type-change");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        // 类型变化：已恢复文件的位置被替换成同名目录。
        fs::remove_file(fx.saves.join("a.dat")).unwrap();
        fs::create_dir(fx.saves.join("a.dat")).unwrap();
        fs::write(fx.saves.join("a.dat").join("junk.txt"), b"junk").unwrap();

        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished
            .error
            .clone()
            .expect("type change must fail final verification");
        assert!(
            error.code == save_codes::RESTORE_TARGET_KIND_MISMATCH
                || error.code == save_codes::RESTORE_TARGET_CONFLICT
                || error.code == save_codes::RESTORE_VERIFY_FAILED,
            "unexpected code {}",
            error.code
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        assert!(fx.saves.join("a.dat").is_dir());
        assert_eq!(
            fs::read(fx.saves.join("a.dat").join("junk.txt")).unwrap(),
            b"junk"
        );
    }

    #[test]
    fn resume_accepts_committed_restore_when_targets_still_match_after_clear() {
        let fx = Fixture::new(&[("a.dat", b"one")]);
        let (task_id, _snapshot_id, rollback_dir) =
            setup_committed_restore_after_clear(&fx, "req-committed-ok");
        let reopened = fx.reopen();
        assert_eq!(
            get_task_view(&reopened, &task_id).state,
            TaskState::Checking
        );
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::NewGame
        );
        let mut events = Vec::new();
        resume_action_task(&reopened, &task_id, &mut |event| events.push(event));
        let finished = get_task_view(&reopened, &task_id);
        assert_eq!(finished.state, TaskState::Finished);
        assert!(
            finished.error.is_none(),
            "unchanged committed restore must still succeed: {:?}",
            finished.error
        );
        let result = finished.result.clone().unwrap();
        assert_eq!(result.restored_files, 1);
        assert!(result.failed_items.is_empty());
        assert_eq!(
            list_summary(&reopened, &fx.game_id).save_state,
            SaveState::Local
        );
        assert_eq!(fs::read(fx.saves.join("a.dat")).unwrap(), b"one");
        let journal = read_restore_journal(&rollback_dir).unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|record| matches!(record, JournalRecord::Begin { .. }))
                .count(),
            1,
            "正例也只能执行一次恢复"
        );
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    // -----------------------------------------------------------------------------------
    // DELETE_GAME（全部只在 tempfile 夹具目录内操作；不启动真实卸载器/真实游戏）
    // -----------------------------------------------------------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeOfficialRunner {
        calls: Arc<AtomicUsize>,
        behavior:
            Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync + 'static>,
    }

    impl crate::game_delete::OfficialUninstaller for FakeOfficialRunner {
        fn run(&self, uninstaller: &Path) -> crate::game_delete::OfficialRunResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.behavior)(uninstaller)
        }
    }

    fn official_fixture() -> (Fixture, PathBuf) {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        let uninstaller = fx.program.parent().unwrap().join("unins000.exe");
        fs::write(&uninstaller, b"MZ-fake-official-uninstaller").unwrap();
        (fx, uninstaller)
    }

    fn seed_cloud_backup(data_dir: &Path, game_id: &str) {
        use crate::cloud::{
            record_cloud_snapshots, save_bindings, CloudSnapshotInfo, CloudSnapshotSource,
            StorageBindingRecord, StorageBindingsFile, BINDINGS_SCHEMA_VERSION,
        };
        let binding_id = "binding-delete-test";
        let stamp = "2026-12-25T20:00:00+08:00".to_owned();
        let record = StorageBindingRecord {
            binding_id: binding_id.to_owned(),
            provider: "webdav-loopback".to_owned(),
            base_url: "http://127.0.0.1:5244/dav".to_owned(),
            test_prefix: "runs".to_owned(),
            label: "删除测试绑定".to_owned(),
            username: "gamehub-t01".to_owned(),
            credential_file: format!("{binding_id}.dpapi"),
            created_at: stamp.clone(),
            verified_at: Some(stamp.clone()),
            last_checked_at: Some(stamp),
            last_error: None,
        };
        save_bindings(
            data_dir,
            &StorageBindingsFile {
                schema_version: BINDINGS_SCHEMA_VERSION.to_owned(),
                active_binding_id: Some(binding_id.to_owned()),
                bindings: vec![record],
            },
        )
        .unwrap();
        let snapshot = CloudSnapshotInfo {
            snapshot_id: "snap-cloud-1".to_owned(),
            game_id: game_id.to_owned(),
            game_name: "夹具游戏".to_owned(),
            parent_id: None,
            created_at: "2026-12-25T12:00:00Z".to_owned(),
            file_count: 1,
            total_bytes: 4,
            archive_size: 64,
            manifest_sha256: "a".repeat(64),
            archive_sha256: "b".repeat(64),
            binding_id: binding_id.to_owned(),
            source: CloudSnapshotSource::Cloud,
        };
        record_cloud_snapshots(data_dir, binding_id, game_id, None, vec![snapshot]).unwrap();
    }

    fn portable_delete_options(fx: &Fixture) -> Value {
        json!({
            "mode": "PORTABLE",
            "installDirectory": fx.program.parent().unwrap().to_string_lossy(),
        })
    }

    fn official_delete_options(uninstaller: &Path) -> Value {
        json!({
            "mode": "OFFICIAL",
            "uninstallerPath": uninstaller.to_string_lossy(),
        })
    }

    #[test]
    fn delete_game_portable_removes_install_and_saves_but_keeps_backups_and_replays() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("nested/slot2.dat", b"BBBB")]);
        let game_dir = fx.program.parent().unwrap().to_path_buf();
        let program_len = fs::metadata(&fx.program).unwrap().len();
        write_file(&game_dir, "data.bin", b"asset");
        write_file(&game_dir, "nested/config.ini", b"setting");
        let snapshot_marker = fx
            .data_dir
            .join("snapshots")
            .join(&fx.game_id)
            .join("snap-keep")
            .join("save.zip");
        fs::create_dir_all(snapshot_marker.parent().unwrap()).unwrap();
        fs::write(&snapshot_marker, b"LOCAL-SNAPSHOT").unwrap();
        let recovery_marker = fx
            .data_dir
            .join("recovery")
            .join(&fx.game_id)
            .join("ghrec-keep")
            .join("recovery.json");
        fs::create_dir_all(recovery_marker.parent().unwrap()).unwrap();
        fs::write(&recovery_marker, b"LOCAL-RECOVERY").unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let preview = plan
            .delete_preview
            .clone()
            .expect("deletePreview must be present");
        assert_eq!(preview.mode, DeleteMode::Portable);
        assert_eq!(preview.install_handled_by, "GAMEHUB");
        assert_eq!(
            preview.required_confirmations,
            vec![
                "DELETE_GAME".to_owned(),
                "DELETE_WITHOUT_CLOUD_BACKUP".to_owned()
            ]
        );
        assert!(!preview.has_cloud_backup);
        assert_eq!(preview.install_candidates.len(), 3);
        assert_eq!(preview.save_candidates.len(), 2);
        assert_eq!(preview.total_files, 5);
        assert_eq!(
            preview.total_bytes,
            program_len + 5 + 7 + 4 + 4,
            "program + data.bin + config.ini + two save files"
        );
        assert!(preview.blockers.is_empty());
        assert!(preview
            .warnings
            .iter()
            .any(|warning| warning.code == crate::game_delete::WARN_NO_CLOUD_BACKUP));
        assert!(preview
            .install_candidates
            .iter()
            .all(
                |candidate| candidate.scope == DeleteScope::Install && candidate.root_id.is_none()
            ));
        assert!(preview
            .save_candidates
            .iter()
            .all(|candidate| candidate.scope == DeleteScope::Save && candidate.root_id.is_some()));

        // 计划阶段无任何副作用。
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        assert!(fx.tasks().is_empty());
        assert_eq!(fs::read(&snapshot_marker).unwrap(), b"LOCAL-SNAPSHOT");
        assert_eq!(
            fx.service.lock().unwrap().list_games().unwrap().games.len(),
            1
        );

        let missing = fx
            .accept(&plan, "req-delete-missing-confirm", &["DELETE_GAME"])
            .unwrap_err();
        assert_eq!(missing.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        assert!(fx.tasks().is_empty());

        let task = fx.run(
            &plan,
            "req-delete-portable",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        let result = task.result.clone().unwrap();
        assert_eq!(result.removed_bytes, preview.total_bytes);
        assert!(result.failed_items.is_empty());
        assert!(!fx.program.exists());
        assert!(!game_dir.exists());
        assert!(!fx.saves.exists());
        assert_eq!(fs::read(&snapshot_marker).unwrap(), b"LOCAL-SNAPSHOT");
        assert_eq!(fs::read(&recovery_marker).unwrap(), b"LOCAL-RECOVERY");
        assert!(fx.data_dir.join("library.json").is_file());
        let listed = fx.service.lock().unwrap().list_games().unwrap();
        assert!(listed.games.is_empty());
        let gone = fx
            .service
            .lock()
            .unwrap()
            .get_game(GetGameInput {
                game_id: fx.game_id.clone(),
            })
            .unwrap_err();
        assert_eq!(gone.code, "GAME_NOT_FOUND");

        // 原 requestId 重放：同一个已完成任务，不产生第二个任务或副作用。
        let replay = fx
            .accept(
                &plan,
                "req-delete-portable",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task.task_id);
        assert_eq!(replay.task.state, TaskState::Finished);
        run_action_task(&fx.service, &task.task_id, &mut |_| {});
        assert_eq!(fx.tasks().len(), 1);
        // 卡片已移除后，同一个计划换新的 requestId 不能再次删除。
        let again = fx
            .accept(
                &plan,
                "req-delete-portable-new",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(again.code, "GAME_NOT_FOUND");
    }

    #[test]
    fn delete_game_with_confirmed_cloud_backup_only_requires_delete_game() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        seed_cloud_backup(&fx.data_dir, &fx.game_id);
        let cloud_index = fx.data_dir.join("storage").join("cloud_index.json");
        let cloud_before = fs::read(&cloud_index).unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let preview = plan.delete_preview.clone().unwrap();
        assert!(preview.has_cloud_backup);
        assert_eq!(preview.cloud_backup_snapshot_count, 1);
        assert_eq!(
            preview.required_confirmations,
            vec!["DELETE_GAME".to_owned()]
        );
        assert!(preview
            .warnings
            .iter()
            .all(|warning| warning.code != crate::game_delete::WARN_NO_CLOUD_BACKUP));

        let extra = fx
            .accept(
                &plan,
                "req-delete-extra-confirm",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(extra.code, jobs::ERR_CONFIRMATIONS_MISMATCH);
        let task = fx.run(&plan, "req-delete-with-cloud", &["DELETE_GAME"]);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        assert_eq!(fs::read(&cloud_index).unwrap(), cloud_before);
        assert!(fx
            .service
            .lock()
            .unwrap()
            .list_games()
            .unwrap()
            .games
            .is_empty());
    }

    #[test]
    fn delete_game_portable_plan_is_stale_after_any_candidate_change() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA")]);
        let game_dir = fx.program.parent().unwrap().to_path_buf();
        let options = portable_delete_options(&fx);
        let plan = fx.plan("DELETE_GAME", None, Some(options.clone())).unwrap();
        write_file(&game_dir, "added.bin", b"NEW");
        let error = fx
            .accept(
                &plan,
                "req-delete-stale-plan",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap_err();
        assert_eq!(error.code, crate::game_delete::ERR_PLAN_STALE);
        assert!(fx.tasks().is_empty());
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());

        let fresh = fx.plan("DELETE_GAME", None, Some(options)).unwrap();
        let accepted = fx
            .accept(
                &fresh,
                "req-delete-stale-run",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        fs::write(fx.saves.join("slot1.dat"), b"CHANGED").unwrap();
        run_action_task(&fx.service, &accepted.task.task_id, &mut |_| {});
        let task = fx.view(&accepted.task.task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_PLAN_STALE)
        );
        assert!(fx.program.is_file());
        assert_eq!(fs::read(fx.saves.join("slot1.dat")).unwrap(), b"CHANGED");
        assert_eq!(
            fx.service.lock().unwrap().list_games().unwrap().games.len(),
            1
        );
    }

    #[test]
    fn delete_game_portable_partial_failure_keeps_card_and_reports_truth() {
        let fx = Fixture::new(&[("slot1.dat", b"AAAA"), ("slot2.dat", b"BBBB")]);
        let program_len = fs::metadata(&fx.program).unwrap().len();
        let locked = fx.saves.join("slot2.dat");
        // Keep an exclusive (no sharing) handle open so Windows refuses to delete this file
        // with a sharing violation while the rest of the candidates can be deleted.
        use std::os::windows::fs::OpenOptionsExt;
        let lock_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();

        let plan = fx
            .plan("DELETE_GAME", None, Some(portable_delete_options(&fx)))
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-partial",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_FILES_INCOMPLETE)
        );
        assert!(!fx.program.exists(), "deletable program file was removed");
        assert!(!fx.saves.join("slot1.dat").exists());
        assert!(locked.is_file(), "read-only save file must remain");
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Missing);
        assert_eq!(
            game.save_state,
            SaveState::Unknown,
            "partially deleted saves must not still claim LOCAL"
        );
        let result = task.result.clone().unwrap();
        assert!(result
            .failed_items
            .iter()
            .any(|item| item.ends_with("slot2.dat")));
        assert_eq!(result.removed_bytes, program_len + 4);

        drop(lock_handle);
    }

    #[test]
    fn delete_game_official_success_runs_once_then_clears_saves_and_card() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|exe: &Path| {
                let dir = exe.parent().unwrap().to_path_buf();
                fs::remove_file(dir.join("Demo.exe")).unwrap();
                crate::game_delete::OfficialRunResult {
                    outcome: OfficialOutcome::ExitedZero,
                    exit_code: Some(0),
                    message: None,
                    duration_ms: 1,
                }
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });

        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let preview = plan.delete_preview.clone().unwrap();
        assert_eq!(preview.mode, DeleteMode::Official);
        assert_eq!(preview.install_handled_by, "OFFICIAL_UNINSTALLER");
        assert_eq!(
            preview.uninstaller_path.as_deref(),
            Some(uninstaller.to_string_lossy().as_ref())
        );
        assert_eq!(preview.install_candidates.len(), 2);
        assert_eq!(preview.save_candidates.len(), 1);
        assert!(preview.blockers.is_empty());

        let task = fx.run(
            &plan,
            "req-delete-official-ok",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert!(
            task.error.is_none(),
            "unexpected delete error: {:?}",
            task.error
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "official runner called exactly once"
        );
        assert!(!fx.program.exists());
        assert!(!fx.saves.exists());
        assert!(
            uninstaller.is_file(),
            "GameHub must not delete the uninstaller itself"
        );
        assert!(fx
            .service
            .lock()
            .unwrap()
            .list_games()
            .unwrap()
            .games
            .is_empty());
        let log = fx.log(&task.task_id);
        assert!(log
            .steps
            .iter()
            .any(|step| step.kind == KIND_DELETE_UNINSTALL));
        assert!(log
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed));
    }

    #[test]
    fn delete_game_official_failure_keeps_card_and_never_retries() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| crate::game_delete::OfficialRunResult {
                outcome: OfficialOutcome::ExitedNonZero,
                exit_code: Some(5),
                message: None,
                duration_ms: 1,
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-official-fail",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_UNINSTALLER_FAILED)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(fx.program.is_file());
        assert!(uninstaller.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        // 重放原 request 不重调卸载器。
        let replay = fx
            .accept(
                &plan,
                "req-delete-official-fail",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        assert!(!replay.created);
        run_action_task(&fx.service, &replay.task.task_id, &mut |_| {});
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(fx.tasks().len(), 1);
    }

    #[test]
    fn delete_game_official_exit_zero_but_program_remains_keeps_card_and_saves() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| crate::game_delete::OfficialRunResult {
                outcome: OfficialOutcome::ExitedZero,
                exit_code: Some(0),
                message: None,
                duration_ms: 1,
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let task = fx.run(
            &plan,
            "req-delete-official-remains",
            &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
        );
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(crate::game_delete::ERR_PROGRAM_REMAINS)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&fx.service, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        assert_eq!(
            task.result.unwrap().launch_state,
            "EXITED_OK_PROGRAM_REMAINS"
        );
    }

    #[test]
    fn delete_game_official_interrupted_intent_never_reinvokes_uninstaller() {
        let (fx, uninstaller) = official_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let behavior_calls = calls.clone();
        let behavior: Box<dyn Fn(&Path) -> crate::game_delete::OfficialRunResult + Send + Sync> =
            Box::new(|_exe: &Path| {
                panic!("fake official runner must not be invoked after an interrupted intent")
            });
        fx.service.lock().unwrap().official_runner = Arc::new(FakeOfficialRunner {
            calls: behavior_calls,
            behavior,
        });
        let plan = fx
            .plan(
                "DELETE_GAME",
                None,
                Some(official_delete_options(&uninstaller)),
            )
            .unwrap();
        let accepted = fx
            .accept(
                &plan,
                "req-delete-official-interrupted",
                &["DELETE_GAME", "DELETE_WITHOUT_CLOUD_BACKUP"],
            )
            .unwrap();
        let task_id = accepted.task.task_id.clone();
        let options = plan.plan.options.clone();
        {
            let guard = fx.service.lock().unwrap();
            let store = guard.job_store().unwrap();
            let intent = json!({
                "mode": "OFFICIAL",
                "gameId": fx.game_id,
                "uninstallerPath": options["uninstallerPath"],
                "installDirectory": options["installDirectory"],
                "programPath": options["programPath"],
                "deleteDigest": options["deleteDigest"],
                "candidates": options["deleteCandidates"],
            });
            store
                .begin_step(
                    &task_id,
                    "delete-game-uninstall-1",
                    KIND_DELETE_UNINSTALL,
                    Some(intent),
                    Utc::now(),
                )
                .unwrap();
            store
                .mark_waiting_user(
                    &task_id,
                    api_error("SIMULATED_CRASH", "模拟卸载器调用中断", "RETRY_TASK"),
                    Utc::now(),
                )
                .unwrap();
        }
        let reopened = fx.reopen();
        resume_action_task(&reopened, &task_id, &mut |_| {});
        let task = get_task_view(&reopened, &task_id);
        assert_eq!(task.state, TaskState::Finished);
        assert_eq!(
            task.error.as_ref().map(|error| error.code.as_str()),
            Some(jobs::RECOVERY_STEP_OUTCOME_UNKNOWN)
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "an unrecorded official uninstaller outcome must never be retried automatically"
        );
        assert!(fx.program.is_file());
        assert!(fx.saves.join("slot1.dat").is_file());
        let game = detail(&reopened, &fx.game_id);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.save_state, SaveState::Local);
        let log = reopened
            .lock()
            .unwrap()
            .job_store()
            .unwrap()
            .get_task_log(&task_id)
            .unwrap();
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Failed);
    }
