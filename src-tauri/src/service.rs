use crate::artwork::{self, PreparedArtwork};
use crate::error::{ApiError, AppResult};
use crate::jobs::JobStore;
use crate::models::*;
use crate::path_policy::{
    canonical_program, canonical_save_root, is_mixed_install_directory, is_same_or_descendant,
    paths_overlap,
};
use crate::persistence;
use crate::process::{
    self, ManagedChild, ProcessObservation, ProcessRecord, ProcessService, ProcessTermination,
    SystemProcessService,
};
use chrono::{Local, SecondsFormat};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

#[derive(Debug, Clone)]
struct Selection {
    path: PathBuf,
    file_name: String,
    purpose: PickPurpose,
}

#[derive(Debug, Clone)]
struct DraftPreview {
    slot: ArtworkSlot,
    prepared: PreparedArtwork,
    _file_name: String,
}

#[derive(Debug, Clone)]
struct EditSession {
    /// 新建草稿为 None；编辑已有游戏时绑定原 gameId，避免跨草稿错用选择凭据。
    game_id: Option<String>,
    selections: HashMap<String, Selection>,
    previews: HashMap<String, DraftPreview>,
}

struct TrackedProcess {
    record: ProcessRecord,
    child: Option<Box<dyn ManagedChild>>,
    uncertain: bool,
}

enum AssetPlan {
    Existing(Option<String>),
    Replace(DraftPreview),
}

pub struct AppService {
    pub(crate) data_dir: PathBuf,
    pub(crate) library: Option<LibraryFile>,
    startup_error: Option<ApiError>,
    sessions: HashMap<String, EditSession>,
    pub(crate) jobs: Option<Arc<JobStore>>,
    processes: Box<dyn ProcessService>,
    tracked: HashMap<String, TrackedProcess>,
    process_store_error: Option<ApiError>,
    tracking_dirty: bool,
    playtime: crate::playtime::PlaytimeStore,
    /// DELETE_GAME 的官方卸载器执行器；生产是真实 Command，测试可替换为 fake。
    pub(crate) official_runner: Arc<dyn crate::game_delete::OfficialUninstaller>,
}

fn now_rfc3339() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Millis, false)
}

fn error(code: &str, message: &str, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

fn same_path(left: &Path, right: &Path) -> bool {
    is_same_or_descendant(left, right) && is_same_or_descendant(right, left)
}

fn canonical_or_stored(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn root_signature(roots: &[SaveRoot]) -> Vec<(String, u8, String)> {
    let mut signature: Vec<(String, u8, String)> = roots
        .iter()
        .map(|root| {
            let kind = match root.kind {
                RootKind::Directory => 0,
                RootKind::File => 1,
            };
            let key = root
                .path
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase();
            (root.root_id.clone(), kind, key)
        })
        .collect();
    signature.sort();
    signature
}

fn primary_as_action(primary: PrimaryAction) -> GameAction {
    match primary {
        PrimaryAction::Launch => GameAction::Launch,
        PrimaryAction::LaunchOnly => GameAction::LaunchOnly,
        PrimaryAction::StartNew => GameAction::StartNew,
        PrimaryAction::RestoreAndLaunch => GameAction::RestoreAndLaunch,
        PrimaryAction::Relink => GameAction::Relink,
        PrimaryAction::Running => GameAction::Running,
        PrimaryAction::ChooseProgress => GameAction::ChooseProgress,
        PrimaryAction::CheckPath => GameAction::CheckPath,
        PrimaryAction::ConnectStorage => GameAction::ConnectStorage,
    }
}

/// 优先遵守进程与未完成文件状态，其次判断程序/云端/本地进度。
fn compute_policy(
    install_state: InstallState,
    process_state: ProcessState,
    save_state: SaveState,
    cloud_state: CloudState,
    storage_connected: bool,
    has_local_snapshot: bool,
    has_recovery: bool,
) -> (PrimaryAction, Vec<GameAction>) {
    if matches!(process_state, ProcessState::Running | ProcessState::Unknown) {
        return (PrimaryAction::Running, vec![GameAction::Running]);
    }

    let mut extras = vec![
        GameAction::Edit,
        GameAction::Unlink,
        GameAction::ChangePoster,
        GameAction::ChangeIcon,
        GameAction::OpenLocation,
    ];

    if install_state == InstallState::Missing {
        extras.insert(0, GameAction::Relink);
        return (PrimaryAction::Relink, extras);
    }

    let primary = match save_state {
        SaveState::Offloaded | SaveState::Missing => {
            if !storage_connected {
                PrimaryAction::ConnectStorage
            } else if cloud_state == CloudState::Available {
                PrimaryAction::RestoreAndLaunch
            } else {
                PrimaryAction::ConnectStorage
            }
        }
        SaveState::NewGame => PrimaryAction::StartNew,
        SaveState::Unknown => PrimaryAction::CheckPath,
        SaveState::NotConfigured => PrimaryAction::LaunchOnly,
        SaveState::Local => PrimaryAction::Launch,
    };

    let mut allowed = vec![primary_as_action(primary)];
    allowed.append(&mut extras);
    // 本地备份、清空与恢复只依赖本机事实，不等待网盘连接。是否真的可执行仍由
    // planAction 的预检（扫描非空、快照可用、恢复项仍有效）再次校验。
    if matches!(save_state, SaveState::Local | SaveState::NewGame) {
        allowed.push(GameAction::Backup);
        allowed.push(GameAction::ClearLocal);
    }
    if has_local_snapshot {
        allowed.push(GameAction::Restore);
    }
    if has_recovery && matches!(save_state, SaveState::Local | SaveState::NewGame) {
        allowed.push(GameAction::UndoClear);
    }
    // 已连接网盘且本地有可打包存档时，提供“上传云备份（保留本地）”。
    // OFFLOAD（上传后删除本地）已下线，不再出现在任何策略里。
    if storage_connected && save_state == SaveState::Local {
        allowed.push(GameAction::CloudBackup);
    }
    if primary == PrimaryAction::RestoreAndLaunch {
        allowed.push(GameAction::Restore);
    }
    if primary == PrimaryAction::ConnectStorage {
        allowed.push(GameAction::FindBackup);
    }
    // 删除游戏（含清理安装文件/登记存档）只在程序存在且进程已确认停止时提供入口。
    if install_state == InstallState::Installed && save_state != SaveState::Unknown {
        allowed.push(GameAction::DeleteGame);
    }
    let mut deduped = Vec::with_capacity(allowed.len());
    for action in allowed {
        if !deduped.contains(&action) {
            deduped.push(action);
        }
    }
    (primary, deduped)
}

fn pick_dialog(purpose: PickPurpose) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new();
    match purpose {
        PickPurpose::Program => dialog
            .set_title("选择可在 Windows 独立运行的游戏程序")
            .add_filter("Windows 程序", &["exe"])
            .pick_file(),
        PickPurpose::SaveDirectory => dialog.set_title("选择这个游戏专用的存档目录").pick_folder(),
        PickPurpose::SaveFile => dialog.set_title("选择单个存档文件").pick_file(),
        PickPurpose::Logo => dialog
            .set_title("选择透明游戏标题")
            .add_filter("透明 PNG", &["png"])
            .pick_file(),
        PickPurpose::Poster | PickPurpose::Backdrop | PickPurpose::Cover => dialog
            .set_title("选择游戏图片（PNG / JPEG / 静态 WebP）")
            .add_filter("海报图片", &["png", "jpg", "jpeg", "webp"])
            .pick_file(),
        PickPurpose::Icon => dialog
            .set_title("选择列表图标（PNG / JPEG / 静态 WebP / ICO）")
            .add_filter("列表图标", &["png", "jpg", "jpeg", "webp", "ico"])
            .pick_file(),
    }
}

impl AppService {
    pub fn open_default() -> Result<Self, String> {
        let data_dir = if let Some(override_dir) = env::var_os("GAMEHUB_DATA_DIR") {
            let path = PathBuf::from(override_dir);
            if !path.is_absolute() {
                return Err("GAMEHUB_DATA_DIR 必须是绝对路径".to_owned());
            }
            path
        } else if let Some(local) = env::var_os("LOCALAPPDATA") {
            PathBuf::from(local).join("GameHub")
        } else if let Some(profile) = env::var_os("USERPROFILE") {
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("GameHub")
        } else {
            return Err("无法确定当前 Windows 用户的本地应用数据目录".to_owned());
        };
        Ok(Self::open_at(data_dir))
    }

    /// 打开指定数据目录。读取失败保存在 startup_error 中，仍允许窗口启动并显示只读错误。
    pub fn open_at(data_dir: PathBuf) -> Self {
        Self::open_at_with_process_service(data_dir, Box::new(SystemProcessService))
    }

    fn open_at_with_process_service(
        mut data_dir: PathBuf,
        processes: Box<dyn ProcessService>,
    ) -> Self {
        let mut library = None;
        let mut startup_error = None;
        let mut process_store_error = None;
        let mut tracked = HashMap::new();
        let directory_ready = match fs::create_dir_all(&data_dir) {
            Err(_) => {
                startup_error = Some(error(
                    "LIBRARY_IO",
                    "无法创建 GameHub 本地数据目录，请检查磁盘写权限",
                    "RETRY_OR_CHECK_DISK",
                ));
                false
            }
            Ok(()) => true,
        };
        if directory_ready {
            data_dir = match dunce::canonicalize(&data_dir) {
                Ok(canonical) => canonical,
                Err(_) => data_dir,
            };
            match persistence::load_library(&data_dir) {
                Ok(loaded) => library = Some(loaded),
                Err(failure) => startup_error = Some(failure),
            }
        }
        if startup_error.is_none() {
            match process::load_records(&data_dir) {
                Ok(records) => {
                    for record in records {
                        tracked.insert(
                            record.game_id.clone(),
                            TrackedProcess {
                                record,
                                child: None,
                                uncertain: true,
                            },
                        );
                    }
                }
                Err(failure) => process_store_error = Some(failure),
            }
        }
        let jobs = if startup_error.is_none() {
            match JobStore::open(&data_dir) {
                Ok(store) => Some(Arc::new(store)),
                Err(failure) => {
                    startup_error = Some(failure);
                    None
                }
            }
        } else {
            None
        };
        let playtime = crate::playtime::PlaytimeStore::open(&data_dir);
        let mut service = Self {
            data_dir,
            library,
            startup_error,
            sessions: HashMap::new(),
            jobs,
            processes,
            tracked,
            process_store_error,
            tracking_dirty: false,
            playtime,
            official_runner: Arc::new(crate::game_delete::SystemOfficialUninstaller),
        };
        service.reap_processes();
        service
    }

    pub(crate) fn check_ready(&self) -> AppResult<()> {
        if let Some(failure) = &self.startup_error {
            return Err(failure.clone());
        }
        if self.library.is_none() {
            return Err(error(
                "LIBRARY_UNAVAILABLE",
                "本地游戏库当前不可用",
                "RETRY_OR_RESTORE",
            ));
        }
        Ok(())
    }

    pub(crate) fn jobs(&self) -> AppResult<&Arc<JobStore>> {
        self.jobs.as_ref().ok_or_else(|| {
            self.startup_error.clone().unwrap_or_else(|| {
                error("JOBS_UNAVAILABLE", "任务日志当前不可用", "RETRY_OR_RESTORE")
            })
        })
    }

    /// 供后台动作线程持有的任务日志句柄（内部有独立互斥锁）。
    pub(crate) fn job_store(&self) -> AppResult<Arc<JobStore>> {
        Ok(Arc::clone(self.jobs()?))
    }

    /// 读取登记的只读副本；动作线程在释放服务锁后使用它做文件操作。
    pub(crate) fn stored_game(&self, game_id: &str) -> AppResult<StoredGame> {
        self.library
            .as_ref()
            .and_then(|library| {
                library
                    .games
                    .iter()
                    .find(|game| game.game_id == game_id)
                    .cloned()
            })
            .ok_or_else(|| {
                error(
                    "GAME_NOT_FOUND",
                    "这款游戏已不在本机登记中",
                    "REFRESH_LIBRARY",
                )
            })
    }

    /// 全部已登记游戏的只读副本（DELETE_GAME 计划/执行时核对共享目录与其他游戏用）。
    pub(crate) fn all_stored_games(&self) -> Vec<StoredGame> {
        self.library
            .as_ref()
            .map(|library| library.games.clone())
            .unwrap_or_default()
    }

    /// 删除成功后移除本机卡片/登记并原子落盘。记录已不存在时幂等返回 Ok。
    pub(crate) fn remove_game_record(&mut self, game_id: &str) -> AppResult<()> {
        self.reap_processes();
        self.check_ready()?;
        self.ensure_process_available(game_id)?;
        let library_before = self.library.as_ref().expect("checked ready").clone();
        let Some(index) = Self::find_game_index(&library_before, game_id) else {
            return Ok(());
        };
        let mut next_library = library_before;
        next_library.games.remove(index);
        persistence::save_library(&self.data_dir, &next_library)?;
        self.library = Some(next_library);
        self.sessions
            .retain(|_, session| session.game_id.as_deref() != Some(game_id));
        Ok(())
    }

    /// 动作预检用：除“确认已停止”以外的所有进程状态都拒绝开始存档动作。
    /// 沿用 QA 加固后的保守语义，运行中/无法核对/追踪文件损坏分别返回明确错误码，
    /// 不把 UNKNOWN 当作已退出，也不把动作前的旧错误吞掉。
    pub(crate) fn ensure_action_process_available(&mut self, game_id: &str) -> AppResult<()> {
        self.reap_processes();
        if let Some(failure) = &self.process_store_error {
            return Err(failure.clone());
        }
        match self.process_state_for(game_id) {
            ProcessState::Stopped => Ok(()),
            ProcessState::Running => Err(error(
                "GAME_RUNNING",
                "游戏正在运行，退出游戏后才能开始存档动作",
                "WAIT_OR_EXIT",
            )),
            ProcessState::Unknown => Err(error(
                "PROCESS_STATE_UNKNOWN",
                "无法确认游戏是否已退出；请先核对运行状态，GameHub 不会自动结束进程",
                "CHECK_RUNNING_STATE",
            )),
        }
    }

    /// 该游戏当前是否有未结束任务（用于阻止编辑登记/启动与动作互相踩踏）。
    pub(crate) fn active_task_id(&self, game_id: &str) -> AppResult<Option<String>> {
        let Some(store) = &self.jobs else {
            return Ok(None);
        };
        Ok(store
            .list_tasks()?
            .into_iter()
            .find(|task| task.game_id == game_id && task.state != TaskState::Finished)
            .map(|task| task.task_id))
    }

    /// 动作线程把业务结果写回 `library.json`；落盘失败时不改内存库并返回错误，
    /// 调用方必须据此进入等待用户状态，不能把任务标成成功。
    pub(crate) fn update_save_state(
        &mut self,
        game_id: &str,
        save_state: SaveState,
    ) -> AppResult<GameDetail> {
        self.reap_processes();
        self.check_ready()?;
        self.stored_game(game_id)?;
        let mut library = self.library.as_ref().expect("checked ready").clone();
        let index = Self::find_game_index(&library, game_id).expect("stored_game checked");
        if library.games[index].save_state == save_state {
            return Ok(self.detail_from_stored(&library.games[index]));
        }
        library.games[index].save_state = save_state;
        library.games[index].revision = library.games[index].revision.saturating_add(1);
        library.games[index].updated_at = now_rfc3339();
        persistence::save_library(&self.data_dir, &library)?;
        self.library = Some(library);
        let updated = self.library.as_ref().expect("library saved");
        Ok(self.detail_from_stored(&updated.games[index]))
    }

    /// 启动时由外壳消费一次：只返回保守恢复产生的事件，不会重新执行任何副作用。
    pub fn recover_task_events(&self) -> Vec<TaskChangedEvent> {
        self.jobs
            .as_ref()
            .and_then(|store| store.recover_after_restart().ok())
            .unwrap_or_default()
    }

    pub(crate) fn reap_processes(&mut self) {
        if self.process_store_error.is_some() {
            return;
        }
        let mut exited = Vec::new();
        let mut still_running = Vec::new();
        for (game_id, tracked) in self.tracked.iter_mut() {
            if let Some(child) = tracked.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(())) => exited.push(game_id.clone()),
                    Ok(None) => {
                        tracked.uncertain = false;
                        still_running.push(game_id.clone());
                    }
                    Err(_) => {
                        // A failed identity check must stay conservative, not become “stopped”.
                        tracked.uncertain = true;
                    }
                }
            } else if let (Some(pid), Some(created_at)) =
                (tracked.record.pid, tracked.record.created_at)
            {
                match self.processes.observe(pid, created_at) {
                    ProcessObservation::Running => {
                        tracked.uncertain = false;
                        still_running.push(game_id.clone());
                    }
                    ProcessObservation::Exited => exited.push(game_id.clone()),
                    ProcessObservation::Uncertain => tracked.uncertain = true,
                }
            } else {
                // An intent record without a complete process identity cannot be proven dead.
                tracked.uncertain = true;
            }
        }
        if !still_running.is_empty() {
            let now = Local::now();
            for game_id in still_running {
                self.playtime.touch(&game_id, now);
            }
        }
        if !exited.is_empty() {
            for game_id in exited {
                self.playtime.finish(&game_id, Local::now());
                self.tracked.remove(&game_id);
            }
            self.tracking_dirty = true;
        }
        if self.tracking_dirty {
            let _ = self.persist_tracking();
        }
    }

    fn persist_tracking(&mut self) -> AppResult<()> {
        if let Some(failure) = &self.process_store_error {
            return Err(failure.clone());
        }
        let mut records: Vec<ProcessRecord> = self
            .tracked
            .values()
            .map(|tracked| tracked.record.clone())
            .collect();
        records.sort_by(|left, right| left.game_id.cmp(&right.game_id));
        match process::save_records(&self.data_dir, &records) {
            Ok(()) => {
                self.tracking_dirty = false;
                Ok(())
            }
            Err(failure) => {
                self.tracking_dirty = true;
                Err(failure)
            }
        }
    }

    fn process_state_for(&self, game_id: &str) -> ProcessState {
        if self.process_store_error.is_some() {
            return ProcessState::Unknown;
        }
        match self.tracked.get(game_id) {
            None => ProcessState::Stopped,
            Some(tracked) if tracked.uncertain => ProcessState::Unknown,
            Some(_) => ProcessState::Running,
        }
    }

    fn ensure_process_available(&self, game_id: &str) -> AppResult<()> {
        if let Some(failure) = &self.process_store_error {
            return Err(failure.clone());
        }
        match self.process_state_for(game_id) {
            ProcessState::Stopped => Ok(()),
            ProcessState::Running => Err(error(
                "GAME_RUNNING",
                "游戏已经在运行中，退出后才能继续",
                "WAIT_OR_EXIT",
            )),
            ProcessState::Unknown => Err(error(
                "PROCESS_STATE_UNKNOWN",
                "无法确认游戏是否已退出；请先核对运行状态，GameHub 不会自动结束进程",
                "CHECK_RUNNING_STATE",
            )),
        }
    }

    fn find_game_index(library: &LibraryFile, game_id: &str) -> Option<usize> {
        library
            .games
            .iter()
            .position(|game| game.game_id == game_id)
    }

    fn summary_from_stored(&self, stored: &StoredGame) -> GameSummary {
        let install_state = if canonical_program(Path::new(&stored.program_path)).is_ok() {
            InstallState::Installed
        } else {
            InstallState::Missing
        };
        let process_state = self.process_state_for(&stored.game_id);
        // 启动/摘要只读本地持久化的“上次验证/最近索引”，不联网、不虚报实时连接。
        let storage_connected = crate::cloud::active_binding_is_verified(&self.data_dir);
        let cloud_state = crate::cloud::cached_cloud_state(&self.data_dir, &stored.game_id);
        let (playtime_seconds, last_played_at) = self.playtime.summary(&stored.game_id);
        let cloud_latest_backup_at =
            crate::cloud::cached_cloud_snapshots(&self.data_dir, &stored.game_id, None)
                .into_iter()
                .filter_map(|snapshot| {
                    chrono::DateTime::parse_from_rfc3339(&snapshot.created_at)
                        .ok()
                        .map(|at| (at, snapshot.created_at))
                })
                .max_by_key(|(at, _)| *at)
                .map(|(_, created_at)| created_at);
        let has_local_snapshot =
            crate::actions::has_local_snapshots(&self.data_dir, &stored.game_id);
        let has_recovery = crate::actions::has_available_recovery(&self.data_dir, &stored.game_id);
        let (primary_action, allowed_actions) = compute_policy(
            install_state,
            process_state,
            stored.save_state,
            cloud_state,
            storage_connected,
            has_local_snapshot,
            has_recovery,
        );
        GameSummary {
            game_id: stored.game_id.clone(),
            revision: stored.revision,
            name: stored.name.clone(),
            icon_id: stored.appearance.icon_id.clone(),
            icon_url: stored.appearance.icon_id.as_deref().and_then(|asset| {
                artwork::read_asset_data_url(&self.data_dir, &stored.game_id, asset)
            }),
            install_state,
            process_state,
            save_state: stored.save_state,
            cloud_state,
            cloud_latest_backup_at,
            playtime_seconds,
            last_played_at,
            allowed_actions,
            primary_action,
            rules_version: stored.rules_version,
        }
    }

    fn detail_from_stored(&self, stored: &StoredGame) -> GameDetail {
        let summary = self.summary_from_stored(stored);
        GameDetail {
            game_id: summary.game_id,
            revision: summary.revision,
            name: summary.name,
            icon_id: summary.icon_id,
            icon_url: summary.icon_url,
            install_state: summary.install_state,
            process_state: summary.process_state,
            save_state: summary.save_state,
            cloud_state: summary.cloud_state,
            cloud_latest_backup_at: summary.cloud_latest_backup_at,
            playtime_seconds: summary.playtime_seconds,
            last_played_at: summary.last_played_at,
            allowed_actions: summary.allowed_actions,
            primary_action: summary.primary_action,
            rules_version: summary.rules_version,
            program_path: stored.program_path.clone(),
            roots: stored.roots.clone(),
            poster_id: stored.appearance.poster_id.clone(),
            poster_url: stored.appearance.poster_id.as_deref().and_then(|asset| {
                artwork::read_asset_data_url(&self.data_dir, &stored.game_id, asset)
            }),
            poster_focus: stored.appearance.poster_focus,
            created_at: stored.created_at.clone(),
            updated_at: stored.updated_at.clone(),
        }
    }

    pub fn get_bootstrap(&mut self) -> AppResult<Bootstrap> {
        self.reap_processes();
        self.check_ready()?;
        let tasks = self.jobs()?.list_tasks()?;
        let library = self.library.as_ref().expect("checked above");
        let games = library
            .games
            .iter()
            .map(|game| self.summary_from_stored(game))
            .collect();
        Ok(Bootstrap {
            schema_version: SCHEMA_VERSION.to_owned(),
            games,
            storage: crate::cloud::storage_status_from_disk(&self.data_dir),
            tasks,
        })
    }

    /// 连接网盘（校验输入 → DPAPI 保存 → 只读 PROPFIND 探针）。只有探针成功才设为
    /// active/connected；失败返回业务错误且不留下未验证绑定。
    pub fn connect_storage(
        &mut self,
        input: crate::cloud::ConnectStorageInput,
    ) -> AppResult<crate::cloud::StorageBindingView> {
        self.check_ready()?;
        crate::cloud::connect_storage(&self.data_dir, input)
    }

    /// 实时只读检查（不写远端）。只有本次检查成功才返回 connected=true。
    pub fn check_storage(
        &mut self,
        input: crate::cloud::CheckStorageInput,
    ) -> AppResult<crate::cloud::StorageBindingView> {
        self.check_ready()?;
        crate::cloud::check_storage(&self.data_dir, input)
    }

    /// 移除 active 绑定与密文；不删除云端快照或本地存档。
    pub fn disconnect_storage(
        &mut self,
        input: crate::cloud::DisconnectStorageInput,
    ) -> AppResult<crate::cloud::DisconnectStorageResult> {
        self.check_ready()?;
        crate::cloud::disconnect_storage(&self.data_dir, input)
    }

    pub fn list_cloud_snapshots(
        &mut self,
        input: crate::cloud::ListCloudSnapshotsInput,
    ) -> AppResult<crate::cloud::ListCloudSnapshotsResult> {
        self.check_ready()?;
        crate::cloud::list_cloud_snapshots(&self.data_dir, input)
    }

    pub fn list_cloud_games(
        &mut self,
        input: crate::cloud::ListCloudGamesInput,
    ) -> AppResult<crate::cloud::ListCloudGamesResult> {
        self.check_ready()?;
        crate::cloud::list_cloud_games(&self.data_dir, input)
    }

    pub fn list_cloud_game_candidates(
        &mut self,
        input: crate::cloud::ListCloudGamesInput,
    ) -> AppResult<crate::cloud::ListCloudGameCandidatesResult> {
        self.check_ready()?;
        crate::cloud::list_cloud_game_candidates(&self.data_dir, input)
    }

    pub fn inspect_cloud_game(
        &mut self,
        input: crate::cloud::ListCloudSnapshotsInput,
    ) -> AppResult<crate::cloud::CloudGameInfo> {
        self.check_ready()?;
        crate::cloud::inspect_cloud_game(&self.data_dir, input)
    }

    pub fn get_play_history(&mut self) -> AppResult<crate::playtime::PlayHistory> {
        self.check_ready()?;
        let library = self.library.as_ref().expect("checked ready");
        let ids: Vec<_> = library
            .games
            .iter()
            .map(|game| game.game_id.clone())
            .collect();
        self.playtime.history(&ids)
    }

    /// Lightweight status poll: no images, paths, poster/icon base64 or detail cloning.
    pub fn get_process_statuses(&mut self) -> AppResult<ProcessStatusResult> {
        self.check_ready()?;
        self.reap_processes();
        let library = self.library.as_ref().expect("checked ready");
        let mut games = Vec::with_capacity(library.games.len());
        for stored in &library.games {
            let (playtime_seconds, last_played_at) = self.playtime.summary(&stored.game_id);
            games.push(GameProcessStatus {
                game_id: stored.game_id.clone(),
                process_state: self.process_state_for(&stored.game_id),
                playtime_seconds,
                last_played_at,
            });
        }
        Ok(ProcessStatusResult { games })
    }

    pub fn get_auto_backup(
        &mut self,
        game_id: &str,
    ) -> AppResult<crate::auto_backup::AutoBackupSettingView> {
        self.check_ready()?;
        self.stored_game(game_id)?;
        crate::auto_backup::get_setting(&self.data_dir, game_id)
    }

    pub fn set_auto_backup(
        &mut self,
        game_id: &str,
        enabled: bool,
    ) -> AppResult<crate::auto_backup::AutoBackupSettingView> {
        self.check_ready()?;
        self.stored_game(game_id)?;
        crate::auto_backup::set_enabled(&self.data_dir, game_id, enabled)
    }

    pub fn list_snapshot_marks(
        &mut self,
        game_id: &str,
    ) -> AppResult<Vec<crate::snapshot_marks::SnapshotMark>> {
        self.check_ready()?;
        self.stored_game(game_id)?;
        crate::snapshot_marks::list(&self.data_dir, game_id)
    }

    pub fn set_snapshot_mark(
        &mut self,
        input: crate::snapshot_marks::SetSnapshotMarkInput,
    ) -> AppResult<crate::snapshot_marks::SnapshotMark> {
        self.check_ready()?;
        self.stored_game(&input.game_id)?;
        crate::snapshot_marks::set(&self.data_dir, input)
    }

    pub fn create_exit_auto_snapshot(
        &mut self,
        game_id: &str,
    ) -> AppResult<crate::auto_backup::AutoBackupExitResult> {
        self.check_ready()?;
        let stored = self.stored_game(game_id)?.clone();
        // Queueing is an offline-safe bookkeeping decision: an active saved binding
        // already proves which account owns the pending upload, even if a network
        // probe currently fails. The upload itself still requires a verified binding.
        let bindings = crate::cloud::load_bindings(&self.data_dir).ok();
        crate::auto_backup::create_exit_snapshot(&self.data_dir, &stored, bindings.as_ref())
    }

    pub fn list_auto_backup_queue(&mut self) -> AppResult<crate::auto_backup::AutoBackupQueueView> {
        self.check_ready()?;
        let bindings = crate::cloud::load_bindings(&self.data_dir)?;
        let current_binding_id = bindings
            .active()
            .filter(|record| record.is_verified())
            .map(|record| record.binding_id.clone());
        let games = &self.library.as_ref().expect("checked above").games;
        let pending = crate::auto_backup::list_pending_uploads(
            &self.data_dir,
            current_binding_id.as_deref(),
            games,
        )?;
        Ok(crate::auto_backup::AutoBackupQueueView {
            current_binding_id,
            pending,
        })
    }

    pub fn attach_auto_backup_task(
        &mut self,
        game_id: &str,
        snapshot_id: &str,
        request_id: &str,
        task_id: &str,
    ) -> AppResult<()> {
        self.check_ready()?;
        crate::auto_backup::attach_pending_task(
            &self.data_dir,
            game_id,
            snapshot_id,
            request_id,
            task_id,
        )
    }

    pub fn list_games(&mut self) -> AppResult<ListGamesResult> {
        let bootstrap = self.get_bootstrap()?;
        Ok(ListGamesResult {
            games: bootstrap.games,
        })
    }

    pub fn get_game(&mut self, input: GetGameInput) -> AppResult<GetGameResult> {
        self.reap_processes();
        self.check_ready()?;
        let library = self.library.as_ref().expect("checked above");
        let stored = library
            .games
            .iter()
            .find(|game| game.game_id == input.game_id)
            .ok_or_else(|| {
                error(
                    "GAME_NOT_FOUND",
                    "这款游戏已不在本机登记中",
                    "REFRESH_LIBRARY",
                )
            })?;
        Ok(GetGameResult {
            game: self.detail_from_stored(stored),
        })
    }

    pub fn begin_edit(&mut self, input: BeginEditInput) -> AppResult<BeginEditResult> {
        self.check_ready()?;
        self.reap_processes();
        if let Some(game_id) = &input.game_id {
            let exists = self
                .library
                .as_ref()
                .is_some_and(|library| Self::find_game_index(library, game_id).is_some());
            if !exists {
                return Err(error(
                    "GAME_NOT_FOUND",
                    "要编辑的游戏已不在本机登记中",
                    "REFRESH_LIBRARY",
                ));
            }
            self.ensure_process_available(game_id)?;
        }
        if self.sessions.len() >= 32 {
            return Err(error(
                "TOO_MANY_DRAFTS",
                "同时打开的编辑草稿过多，请先关闭已经打开的编辑窗口",
                "CLOSE_EDITOR",
            ));
        }
        let edit_id = format!("draft-{}", uuid::Uuid::new_v4());
        self.sessions.insert(
            edit_id.clone(),
            EditSession {
                game_id: input.game_id,
                selections: HashMap::new(),
                previews: HashMap::new(),
            },
        );
        Ok(BeginEditResult { edit_id })
    }

    pub fn cancel_edit(&mut self, input: CancelEditInput) -> AppResult<CancelEditResult> {
        Ok(CancelEditResult {
            cancelled: self.sessions.remove(&input.edit_id).is_some(),
        })
    }

    fn draft_expired() -> ApiError {
        error(
            "DRAFT_EXPIRED",
            "这次编辑草稿已经失效，请重新打开编辑窗口后再试",
            "REOPEN_EDITOR",
        )
    }

    fn record_selection(
        &mut self,
        edit_id: &str,
        purpose: PickPurpose,
        path: PathBuf,
    ) -> AppResult<LocalSelection> {
        let session = self
            .sessions
            .get_mut(edit_id)
            .ok_or_else(Self::draft_expired)?;
        if session.selections.len() >= 64 {
            return Err(error(
                "TOO_MANY_SELECTIONS",
                "本次编辑选择的文件过多，请关闭后重新打开编辑窗口",
                "REOPEN_EDITOR",
            ));
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let selection_id = format!("selection-{}", uuid::Uuid::new_v4());
        session.selections.insert(
            selection_id.clone(),
            Selection {
                path: path.clone(),
                file_name: file_name.clone(),
                purpose,
            },
        );
        Ok(LocalSelection {
            selection_id,
            path: path.to_string_lossy().into_owned(),
            file_name,
            purpose,
        })
    }

    pub fn pick_local(&mut self, input: PickLocalInput) -> AppResult<PickLocalResult> {
        self.check_ready()?;
        if !self.sessions.contains_key(&input.edit_id) {
            return Err(Self::draft_expired());
        }
        let Some(path) = pick_dialog(input.purpose) else {
            return Ok(PickLocalResult { selection: None });
        };
        let selection = self.record_selection(&input.edit_id, input.purpose, path)?;
        Ok(PickLocalResult {
            selection: Some(selection),
        })
    }

    /// Register a rule-resolved save path into the current editor draft without opening
    /// a picker. The path is checked to exist and then goes through the same selection
    /// mechanism as a manually picked path.
    pub fn register_suggested_root(
        &mut self,
        input: crate::commands::RegisterSuggestedRootInput,
    ) -> AppResult<LocalSelection> {
        self.check_ready()?;
        let path = PathBuf::from(&input.path);
        let purpose = match input.kind {
            RootKind::Directory if path.is_dir() => PickPurpose::SaveDirectory,
            RootKind::File if path.is_file() => PickPurpose::SaveFile,
            _ => {
                return Err(error(
                    "SUGGESTED_ROOT_MISSING",
                    "自动识别到的存档位置不存在或类型不匹配，请重新选择",
                    "REPICK",
                ))
            }
        };
        self.record_selection(&input.edit_id, purpose, path)
    }

    pub fn register_program_path(
        &mut self,
        edit_id: &str,
        dropped_path: &str,
    ) -> AppResult<LocalSelection> {
        self.check_ready()?;
        if !self.sessions.contains_key(edit_id) {
            return Err(Self::draft_expired());
        }
        let resolved = crate::drop_intake::resolve_dropped_program(dropped_path)?;
        self.record_selection(
            edit_id,
            PickPurpose::Program,
            PathBuf::from(&resolved.program_path),
        )
    }

    pub fn discover_save_candidates(
        &self,
        program_path: &str,
        game_name: &str,
    ) -> Vec<crate::game_rules::SuggestedRoot> {
        crate::drop_intake::discover_save_candidates(program_path, game_name)
    }

    pub fn preview_artwork(&mut self, input: PreviewArtworkInput) -> AppResult<ArtworkPreview> {
        self.check_ready()?;
        let session = self
            .sessions
            .get(&input.edit_id)
            .cloned()
            .ok_or_else(Self::draft_expired)?;
        let selection = session.selections.get(&input.selection_id).ok_or_else(|| {
            error(
                "SELECTION_INVALID",
                "这张配图的选择凭据无效或已经失效，请重新选择",
                "REPICK",
            )
        })?;
        let slot = selection.purpose.artwork_slot().ok_or_else(|| {
            error(
                "ARTWORK_SELECTION_INVALID",
                "当前选中的文件不是配图用途，请重新选择图片",
                "REPICK",
            )
        })?;
        let prepared = artwork::prepare_artwork(&selection.path, slot)?;
        let preview_id = format!("preview-{}", uuid::Uuid::new_v4());
        let data_url = artwork::data_url(&prepared);
        let preview = ArtworkPreview {
            preview_id: preview_id.clone(),
            slot,
            data_url,
            width: prepared.width,
            height: prepared.height,
            file_name: selection.file_name.clone(),
            byte_length: prepared.bytes.len() as u64,
        };
        let session = self
            .sessions
            .get_mut(&input.edit_id)
            .ok_or_else(Self::draft_expired)?;
        // 只有完整解码成功才替换草稿预览；失败时旧预览保持不动。
        session.previews.retain(|_, existing| existing.slot != slot);
        session.previews.insert(
            preview_id,
            DraftPreview {
                slot,
                prepared,
                _file_name: selection.file_name.clone(),
            },
        );
        Ok(preview)
    }

    fn plan_artwork(
        choice: &ArtworkChoice,
        slot: ArtworkSlot,
        old_asset: Option<String>,
        session: &EditSession,
    ) -> AppResult<AssetPlan> {
        match choice.mode {
            ArtworkMode::Keep => Ok(AssetPlan::Existing(old_asset)),
            ArtworkMode::Reset => Ok(AssetPlan::Existing(None)),
            ArtworkMode::Replace => {
                let preview_id = choice.preview_id.as_ref().ok_or_else(|| {
                    error(
                        "ARTWORK_PREVIEW_REQUIRED",
                        "保存替换配图前需要先成功预览",
                        "REPICK",
                    )
                })?;
                let preview = session.previews.get(preview_id).ok_or_else(|| {
                    error(
                        "ARTWORK_PREVIEW_INVALID",
                        "配图预览已失效，请重新选择图片；原配图没有被改动",
                        "REPICK",
                    )
                })?;
                if preview.slot != slot {
                    return Err(error(
                        "ARTWORK_SLOT_MISMATCH",
                        "海报和图标不能混用同一个预览凭据",
                        "REPICK",
                    ));
                }
                Ok(AssetPlan::Replace(preview.clone()))
            }
        }
    }

    fn resolve_new_roots(
        &self,
        input: &SaveGameInput,
        session: &EditSession,
        existing: Option<&StoredGame>,
        program: &Path,
    ) -> AppResult<Vec<SaveRoot>> {
        let mut roots = Vec::new();
        let mut seen_ids = HashSet::new();
        for root_input in &input.roots {
            if let Some(root_id) = &root_input.root_id {
                if root_input.selection_id.is_some() {
                    return Err(error(
                        "ROOT_INPUT_INVALID",
                        "保留已登记位置时不能再附带新的文件选择凭据",
                        "REOPEN_EDITOR",
                    ));
                }
                if !seen_ids.insert(root_id.clone()) {
                    return Err(error(
                        "ROOT_DUPLICATE",
                        "同一个存档位置被重复提交",
                        "ADJUST_ROOTS",
                    ));
                }
                let old = existing
                    .and_then(|game| game.roots.iter().find(|root| root.root_id == *root_id))
                    .ok_or_else(|| {
                        error(
                            "ROOT_UNKNOWN",
                            "提交了不属于这款游戏的存档位置标识",
                            "REOPEN_EDITOR",
                        )
                    })?;
                if old.kind != root_input.kind {
                    return Err(error(
                        "ROOT_INPUT_INVALID",
                        "保留的存档位置类型不能变化，请移除后重新选择",
                        "REOPEN_EDITOR",
                    ));
                }
                roots.push(old.clone());
            } else {
                let selection_id = root_input.selection_id.as_ref().ok_or_else(|| {
                    error(
                        "ROOT_SELECTION_REQUIRED",
                        "新增存档位置需要先通过本机文件选择器选定",
                        "REPICK",
                    )
                })?;
                let selection = session.selections.get(selection_id).ok_or_else(|| {
                    error(
                        "SELECTION_INVALID",
                        "存档位置的选择凭据无效或已经失效，请重新选择",
                        "REPICK",
                    )
                })?;
                let expected_purpose = match root_input.kind {
                    RootKind::Directory => PickPurpose::SaveDirectory,
                    RootKind::File => PickPurpose::SaveFile,
                };
                if selection.purpose != expected_purpose {
                    return Err(error(
                        "ROOT_SELECTION_INVALID",
                        "选择的文件类型与登记方式不一致，请重新选择目录或文件",
                        "REPICK",
                    ));
                }
                let canonical = canonical_save_root(&selection.path, root_input.kind)?;
                if paths_overlap(&canonical, &self.data_dir) {
                    return Err(error(
                        "ROOT_APP_DATA",
                        "不能把 GameHub 自己的数据目录或它的上级目录登记成游戏存档位置",
                        "CHOOSE_ANOTHER",
                    ));
                }
                if root_input.kind == RootKind::Directory
                    && is_mixed_install_directory(&canonical, program)
                {
                    return Err(error(
                        "ROOT_MIXED_DIRECTORY",
                        "这个目录包含游戏程序，属于安装或混合目录；请选择该游戏专用的存档子目录",
                        "CHOOSE_SAVE_SUBDIR",
                    ));
                }
                if root_input.kind == RootKind::File && same_path(&canonical, program) {
                    return Err(error(
                        "ROOT_INVALID",
                        "不能把游戏程序本身登记成存档文件",
                        "CHOOSE_ANOTHER",
                    ));
                }
                roots.push(SaveRoot {
                    root_id: format!("root-{}", uuid::Uuid::new_v4()),
                    kind: root_input.kind,
                    path: canonical.to_string_lossy().into_owned(),
                });
            }
        }
        Ok(roots)
    }

    fn validate_root_set(
        &self,
        roots: &[SaveRoot],
        program: &Path,
        existing_index: Option<usize>,
    ) -> AppResult<()> {
        let mut canonical_roots = Vec::with_capacity(roots.len());
        for root in roots {
            // 新根和保留根走同一个入口：存在、每级无重解析点、类型、只读与禁止目录。
            let candidate = canonical_save_root(Path::new(&root.path), root.kind)?;
            if paths_overlap(&candidate, &self.data_dir) {
                return Err(error(
                    "ROOT_APP_DATA",
                    "存档位置与 GameHub 自己的数据目录重叠",
                    "CHOOSE_ANOTHER",
                ));
            }
            if root.kind == RootKind::Directory && is_mixed_install_directory(&candidate, program) {
                return Err(error(
                    "ROOT_MIXED_DIRECTORY",
                    "存档目录包含游戏程序，属于安装或混合目录；请改选专用存档子目录",
                    "CHOOSE_SAVE_SUBDIR",
                ));
            }
            if root.kind == RootKind::File && same_path(&candidate, program) {
                return Err(error(
                    "ROOT_INVALID",
                    "不能把游戏程序本身登记成存档文件",
                    "CHOOSE_ANOTHER",
                ));
            }
            canonical_roots.push(candidate);
        }
        for left in 0..roots.len() {
            for right in (left + 1)..roots.len() {
                if paths_overlap(&canonical_roots[left], &canonical_roots[right]) {
                    return Err(error(
                        "ROOT_OVERLAP",
                        "本次提交的存档位置之间存在相同或包含关系，不能重叠登记",
                        "ADJUST_ROOTS",
                    ));
                }
            }
        }

        let library = self.library.as_ref().expect("checked before validation");
        for (game_index, other) in library.games.iter().enumerate() {
            if Some(game_index) == existing_index {
                continue;
            }
            for candidate in &canonical_roots {
                for other_root in &other.roots {
                    let protected = canonical_or_stored(Path::new(&other_root.path));
                    if paths_overlap(candidate, &protected) {
                        return Err(error(
                            "ROOT_SHARED_WITH_GAME",
                            &format!(
                                "这个位置与已登记游戏“{}”的存档位置相同或互相包含，可能写入其他游戏的进度",
                                other.name
                            ),
                            "CHOOSE_ANOTHER",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn save_game(&mut self, input: SaveGameInput) -> AppResult<SaveGameResult> {
        self.save_game_inner(input, None)
    }

    fn save_game_inner(
        &mut self,
        input: SaveGameInput,
        adopted_game_id: Option<&str>,
    ) -> AppResult<SaveGameResult> {
        self.reap_processes();
        self.check_ready()?;
        if let Some(failure) = &self.process_store_error {
            return Err(failure.clone());
        }
        let session = self
            .sessions
            .get(&input.edit_id)
            .cloned()
            .ok_or_else(Self::draft_expired)?;
        if session.game_id != input.game_id {
            return Err(Self::draft_expired());
        }

        let trimmed_name = input.name.trim();
        let name_length = trimmed_name.chars().count();
        if !(1..=80).contains(&name_length) {
            return Err(error(
                "INVALID_NAME",
                "游戏名称去掉首尾空白后需要 1～80 个字符",
                "EDIT_NAME",
            ));
        }

        let library_before = self.library.as_ref().expect("checked ready").clone();
        let existing_index = match &input.game_id {
            Some(game_id) => Some(Self::find_game_index(&library_before, game_id).ok_or_else(
                || {
                    error(
                        "GAME_NOT_FOUND",
                        "要保存的游戏已不在本机登记中",
                        "REFRESH_LIBRARY",
                    )
                },
            )?),
            None => None,
        };
        let existing = existing_index.map(|index| &library_before.games[index]);
        if let Some(previous) = existing {
            self.ensure_process_available(&previous.game_id)?;
            if let Some(task_id) = self.active_task_id(&previous.game_id)? {
                return Err(crate::actions::task_busy_error(&task_id));
            }
            if previous.revision != input.expected_revision
                || input.appearance.expected_revision != input.expected_revision
            {
                return Err(error(
                    "REVISION_CONFLICT",
                    "这款游戏的登记已被更新；请重新打开编辑窗口，当前修改尚未保存",
                    "RELOAD_GAME",
                ));
            }
        } else if input.expected_revision != 0 || input.appearance.expected_revision != 0 {
            return Err(error(
                "REVISION_CONFLICT",
                "新游戏的初始修订号必须为 0；请重新打开编辑窗口",
                "REOPEN_EDITOR",
            ));
        }

        // 程序路径：新游戏或更换程序必须引用本次草稿的本机选择；否则保留已登记路径。
        let program_path = if let Some(selection_id) = &input.program_selection_id {
            let selection = session.selections.get(selection_id).ok_or_else(|| {
                error(
                    "SELECTION_INVALID",
                    "游戏程序的选择凭据无效或已经失效，请重新选择",
                    "REPICK",
                )
            })?;
            if selection.purpose != PickPurpose::Program {
                return Err(error(
                    "PROGRAM_SELECTION_INVALID",
                    "所选文件不是通过“选择程序”选定的",
                    "REPICK",
                ));
            }
            canonical_program(&selection.path)?
        } else if let Some(previous) = existing {
            let stored_path = Path::new(&previous.program_path);
            match fs::symlink_metadata(stored_path) {
                Ok(_) => {
                    let validated = canonical_program(stored_path)?;
                    if !same_path(&validated, stored_path) {
                        return Err(error(
                            "PROGRAM_PATH_CHANGED",
                            "已登记程序的真实位置发生变化，请重新选择本机程序",
                            "RELINK_PROGRAM",
                        ));
                    }
                    validated
                }
                Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
                    // 程序缺失是可见状态；保留缺失路径以便后续重新关联，不能借此解析链接。
                    stored_path.to_path_buf()
                }
                Err(_) => {
                    return Err(error(
                        "INVALID_PROGRAM",
                        "无法读取已登记的游戏程序，请重新选择本机程序",
                        "CHOOSE_PROGRAM",
                    ))
                }
            }
        } else {
            return Err(error(
                "INVALID_PROGRAM",
                "首次添加游戏必须选择本机普通 .exe 程序",
                "CHOOSE_PROGRAM",
            ));
        };

        for (index, other) in library_before.games.iter().enumerate() {
            if Some(index) == existing_index {
                continue;
            }
            let other_program = canonical_or_stored(Path::new(&other.program_path));
            if same_path(&program_path, &other_program) {
                return Err(error(
                    "PROGRAM_ALREADY_REGISTERED",
                    &format!(
                        "这个程序已登记为“{}”。无需重复添加，可以直接编辑原记录",
                        other.name
                    ),
                    "OPEN_EXISTING_GAME",
                ));
            }
        }

        let roots = self.resolve_new_roots(&input, &session, existing, &program_path)?;
        self.validate_root_set(&roots, &program_path, existing_index)?;

        let rules_changed = match existing {
            Some(previous) => root_signature(&previous.roots) != root_signature(&roots),
            None => false,
        };
        let rules_version = match existing {
            Some(previous) if !rules_changed => previous.rules_version,
            Some(previous) => previous.rules_version.saturating_add(1),
            None if roots.is_empty() => 0,
            None => 1,
        };
        let save_state = match existing.map(|game| game.save_state) {
            Some(
                previous @ (SaveState::Offloaded
                | SaveState::NewGame
                | SaveState::Missing
                | SaveState::Unknown),
            ) => previous,
            _ if roots.is_empty() => SaveState::NotConfigured,
            None => SaveState::Local,
            Some(SaveState::NotConfigured) => SaveState::Local,
            Some(SaveState::Local) => SaveState::Local,
        };

        let old_appearance = existing
            .map(|game| game.appearance.clone())
            .unwrap_or_default();
        let poster_plan = Self::plan_artwork(
            &input.appearance.poster,
            ArtworkSlot::Poster,
            old_appearance.poster_id.clone(),
            &session,
        )?;
        let icon_plan = Self::plan_artwork(
            &input.appearance.icon,
            ArtworkSlot::Icon,
            old_appearance.icon_id.clone(),
            &session,
        )?;

        let game_id = existing
            .map(|game| game.game_id.clone())
            .unwrap_or_else(|| {
                adopted_game_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("game-{}", uuid::Uuid::new_v4()))
            });
        let timestamp = now_rfc3339();
        let mut new_asset_ids: Vec<String> = Vec::new();
        let rollback_new_assets = |data_dir: &Path, game_id: &str, ids: &[String]| {
            for asset in ids {
                artwork::remove_asset(data_dir, game_id, asset);
            }
        };

        let mut persist = |slot, plan: AssetPlan| -> AppResult<Option<String>> {
            match plan {
                AssetPlan::Existing(id) => Ok(id),
                AssetPlan::Replace(preview) => {
                    let id =
                        artwork::persist_asset(&self.data_dir, &game_id, slot, &preview.prepared)?;
                    new_asset_ids.push(id.clone());
                    Ok(Some(id))
                }
            }
        };
        let extra = |choice: &Option<ArtworkChoice>, slot, old: &Option<String>| match choice {
            Some(choice) => Self::plan_artwork(choice, slot, old.clone(), &session),
            None => Ok(AssetPlan::Existing(old.clone())),
        };
        let mut appearance = (|| -> AppResult<StoredAppearance> {
            Ok(StoredAppearance {
                poster_id: persist(ArtworkSlot::Poster, poster_plan)?,
                icon_id: persist(ArtworkSlot::Icon, icon_plan)?,
                backdrop_id: persist(
                    ArtworkSlot::Backdrop,
                    extra(
                        &input.appearance.backdrop,
                        ArtworkSlot::Backdrop,
                        &old_appearance.backdrop_id,
                    )?,
                )?,
                cover_id: persist(
                    ArtworkSlot::Cover,
                    extra(
                        &input.appearance.cover,
                        ArtworkSlot::Cover,
                        &old_appearance.cover_id,
                    )?,
                )?,
                logo_id: persist(
                    ArtworkSlot::Logo,
                    extra(
                        &input.appearance.logo,
                        ArtworkSlot::Logo,
                        &old_appearance.logo_id,
                    )?,
                )?,
                poster_focus: PosterFocus::default(),
            })
        })()
        .map_err(|failure| {
            rollback_new_assets(&self.data_dir, &game_id, &new_asset_ids);
            failure
        })?;

        let clamp_focus = |value: f64| -> f64 {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        appearance.poster_focus = PosterFocus {
            x: clamp_focus(input.appearance.poster_focus.x),
            y: clamp_focus(input.appearance.poster_focus.y),
        };
        let stored_game = StoredGame {
            game_id: game_id.clone(),
            revision: existing
                .map(|game| game.revision.saturating_add(1))
                .unwrap_or(1),
            name: trimmed_name.to_owned(),
            program_path: program_path.to_string_lossy().into_owned(),
            roots,
            appearance,
            rules_version,
            save_state,
            created_at: existing
                .map(|game| game.created_at.clone())
                .unwrap_or_else(|| timestamp.clone()),
            updated_at: timestamp,
        };

        let mut next_library = library_before.clone();
        if let Some(index) = existing_index {
            next_library.games[index] = stored_game.clone();
        } else {
            next_library.games.push(stored_game.clone());
            next_library.next_sequence = next_library.next_sequence.saturating_add(1);
        }
        if let Err(failure) = persistence::save_library(&self.data_dir, &next_library) {
            rollback_new_assets(&self.data_dir, &game_id, &new_asset_ids);
            return Err(failure);
        }

        // 库文件已经成功落盘后才清理旧配图；清理失败只留下孤立文件，不影响新库。
        self.library = Some(next_library);
        self.sessions.remove(&input.edit_id);
        let next = &stored_game.appearance;
        for (old, new) in [
            (old_appearance.poster_id, &next.poster_id),
            (old_appearance.icon_id, &next.icon_id),
            (old_appearance.backdrop_id, &next.backdrop_id),
            (old_appearance.cover_id, &next.cover_id),
            (old_appearance.logo_id, &next.logo_id),
        ] {
            if &old != new {
                if let Some(id) = old {
                    artwork::remove_asset(&self.data_dir, &game_id, &id);
                }
            }
        }

        Ok(SaveGameResult {
            game: self.detail_from_stored(&stored_game),
        })
    }

    pub(crate) fn validate_cloud_adoption(
        &mut self,
        input: &crate::cloud::AdoptCloudGameInput,
    ) -> AppResult<String> {
        self.reap_processes();
        self.check_ready()?;
        if let Some(failure) = &self.process_store_error {
            return Err(failure.clone());
        }
        let session = self
            .sessions
            .get(&input.edit_id)
            .cloned()
            .ok_or_else(Self::draft_expired)?;
        if session.game_id.is_some() {
            return Err(error(
                "ADOPT_REQUIRES_NEW_DRAFT",
                "从网盘找回新设备游戏需要新建草稿，不能复用编辑已有游戏的草稿",
                "REOPEN_EDITOR",
            ));
        }
        let game_id = input.game_id.trim().to_owned();
        if crate::storage::SafeSegment::parse(&game_id).is_err() {
            return Err(error(
                "INVALID_CLOUD_GAME_ID",
                "云端 gameId 不是合法标识，拒绝登记",
                "REFRESH",
            ));
        }
        if self
            .library
            .as_ref()
            .is_some_and(|library| library.games.iter().any(|game| game.game_id == game_id))
        {
            return Err(error(
                "CLOUD_GAME_ALREADY_LOCAL",
                "这款云端游戏已在本机库中登记；请直接打开它的本地存档并从云端恢复，不能重复登记",
                "OPEN_LOCAL_SAVES",
            ));
        }
        let binding = crate::cloud::require_operational_binding(&self.data_dir, None)?;
        if input
            .binding_id
            .as_ref()
            .is_some_and(|id| id != &binding.binding_id)
        {
            return Err(error(
                "CLOUD_BINDING_CHANGED",
                "网盘绑定已变更，请重新选择游戏",
                "REFRESH",
            ));
        }
        Ok(binding.binding_id)
    }

    pub(crate) fn finish_cloud_adoption(
        &mut self,
        input: crate::cloud::AdoptCloudGameInput,
        binding_id: &str,
        manifest: crate::saves::manifest::SnapshotManifest,
    ) -> AppResult<GameDetail> {
        let game_id = input.game_id.trim().to_owned();
        if self.validate_cloud_adoption(&input)? != binding_id
            || manifest.game_id != game_id
            || manifest.snapshot_id != input.snapshot_id
        {
            return Err(error(
                "CLOUD_SNAPSHOT_GAME_MISMATCH",
                "所选云端快照归属与待找回游戏不一致，未登记任何内容",
                "REPLAN",
            ));
        }
        let session = self
            .sessions
            .get(&input.edit_id)
            .ok_or_else(Self::draft_expired)?;
        let program_selection = session
            .selections
            .get(&input.program_selection_id)
            .filter(|selection| selection.purpose == PickPurpose::Program)
            .ok_or_else(|| {
                error(
                    "PROGRAM_SELECTION_INVALID",
                    "请通过“选择程序”为找回的游戏选择本机程序",
                    "REPICK",
                )
            })?;
        if !program_selection.path.is_file() {
            return Err(error(
                "PROGRAM_SELECTION_INVALID",
                "选择的游戏程序已不存在，请重新选择",
                "REPICK",
            ));
        }
        if input.root_selections.len() != manifest.roots.len() {
            return Err(error(
                "ROOT_MAPPING_INCOMPLETE",
                "需要为云端快照的每个登记根各选择一个本机目标目录或文件，不能遗漏或重复",
                "REMAP_ROOTS",
            ));
        }
        let mut seen = HashSet::new();
        let mut roots = Vec::with_capacity(manifest.roots.len());
        for remote_root in &manifest.roots {
            if !seen.insert(remote_root.root_id.clone()) {
                return Err(error(
                    "ROOT_MAPPING_INCOMPLETE",
                    "同一個云端 rootId 只能映射一次",
                    "REMAP_ROOTS",
                ));
            }
            let mapping = input
                .root_selections
                .iter()
                .find(|mapping| mapping.root_id == remote_root.root_id)
                .ok_or_else(|| {
                    error(
                        "ROOT_MAPPING_INCOMPLETE",
                        "缺少云端快照某个 rootId 的本机目标映射，未登记任何内容",
                        "REMAP_ROOTS",
                    )
                })?;
            let selection = session
                .selections
                .get(&mapping.selection_id)
                .ok_or_else(|| {
                    error(
                        "ROOT_MAPPING_SELECTION_INVALID",
                        "本机目标目录或文件的选择凭据已失效，请重新选择",
                        "REMAP_ROOTS",
                    )
                })?;
            let (kind, expected_purpose) = match remote_root.kind {
                crate::saves::manifest::ManifestRootKind::Directory => {
                    (RootKind::Directory, PickPurpose::SaveDirectory)
                }
                crate::saves::manifest::ManifestRootKind::File => {
                    (RootKind::File, PickPurpose::SaveFile)
                }
            };
            if selection.purpose != expected_purpose {
                return Err(error(
                    "ROOT_MAPPING_SELECTION_INVALID",
                    "为本机目标选择的文件或目录类型与云端登记根不一致，请重新选择",
                    "REMAP_ROOTS",
                ));
            }
            roots.push(RootInput {
                root_id: Some(remote_root.root_id.clone()),
                kind,
                selection_id: Some(mapping.selection_id.clone()),
            });
        }
        let name: String = manifest
            .game_name
            .trim()
            .chars()
            .take(80)
            .collect::<String>();
        let name = if name.is_empty() {
            "从网盘找回的游戏".to_owned()
        } else {
            name
        };
        let saved = self.save_game_inner(
            SaveGameInput {
                edit_id: input.edit_id,
                game_id: None,
                expected_revision: 0,
                name,
                program_selection_id: Some(input.program_selection_id),
                roots,
                appearance: AppearanceInput {
                    backdrop: None,
                    cover: None,
                    logo: None,
                    expected_revision: 0,
                    poster: ArtworkChoice {
                        mode: ArtworkMode::Keep,
                        preview_id: None,
                    },
                    icon: ArtworkChoice {
                        mode: ArtworkMode::Keep,
                        preview_id: None,
                    },
                    poster_focus: PosterFocus::default(),
                },
            },
            Some(&game_id),
        )?;
        // The local record exists only so the normal cloud RESTORE plan can map into its
        // roots. Until that restore succeeds it must not be advertised as local progress.
        self.update_save_state(&saved.game.game_id, SaveState::Offloaded)
    }

    pub fn unlink_game(&mut self, input: RequestInput) -> AppResult<UnlinkGameResult> {
        self.reap_processes();
        self.check_ready()?;
        let library_before = self.library.as_ref().expect("checked ready").clone();
        let index = Self::find_game_index(&library_before, &input.game_id).ok_or_else(|| {
            error(
                "GAME_NOT_FOUND",
                "这款游戏已不在本机登记中",
                "REFRESH_LIBRARY",
            )
        })?;
        self.ensure_process_available(&input.game_id)?;
        if let Some(task_id) = self.active_task_id(&input.game_id)? {
            return Err(crate::actions::task_busy_error(&task_id));
        }
        let mut next_library = library_before;
        next_library.games.remove(index);
        persistence::save_library(&self.data_dir, &next_library)?;
        self.library = Some(next_library);
        self.sessions
            .retain(|_, session| session.game_id.as_deref() != Some(input.game_id.as_str()));
        // 配图和游戏文件均保留；这里只解除本机登记。
        let _request_id = input.request_id;
        Ok(UnlinkGameResult {
            game_id: input.game_id,
            unlinked: true,
        })
    }

    pub fn launch_game(&mut self, input: RequestInput) -> AppResult<LaunchGameResult> {
        self.reap_processes();
        self.check_ready()?;
        let stored = self.stored_game(&input.game_id)?;
        if let Some(task_id) = self.active_task_id(&stored.game_id)? {
            return Err(crate::actions::task_busy_error(&task_id));
        }
        let _request_id = input.request_id;
        self.launch_registered(&stored)
    }

    /// End only a process this service started and still tracks, re-checking the
    /// full (pid, creation time) identity before terminating it.
    pub fn terminate_game(&mut self, input: RequestInput) -> AppResult<TerminateGameResult> {
        self.reap_processes();
        self.check_ready()?;
        let _ = self.stored_game(&input.game_id)?;
        let Some(tracked) = self.tracked.get(&input.game_id) else {
            return Err(error("GAME_NOT_RUNNING", "游戏当前没有运行", "REFRESH"));
        };
        let (Some(pid), Some(created_at)) = (tracked.record.pid, tracked.record.created_at) else {
            return Err(error(
                "PROCESS_STATE_UNKNOWN",
                "无法确认游戏进程身份，未结束任何进程；请先检查运行状态",
                "CHECK_RUNNING_STATE",
            ));
        };
        match self.processes.terminate(pid, created_at) {
            ProcessTermination::Terminated
            | ProcessTermination::AlreadyExited
            | ProcessTermination::IdentityMismatch => {}
            ProcessTermination::Denied => {
                return Err(error(
                    "GAME_TERMINATE_FAILED",
                    "Windows 拒绝结束这个游戏进程；请确认权限后重试",
                    "RETRY",
                ));
            }
            ProcessTermination::Uncertain => {
                return Err(error(
                    "PROCESS_STATE_UNKNOWN",
                    "无法确认游戏是否已退出，请稍后检查运行状态",
                    "CHECK_RUNNING_STATE",
                ));
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            self.reap_processes();
            if self.process_state_for(&input.game_id) == ProcessState::Stopped {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(error(
                    "GAME_TERMINATE_TIMEOUT",
                    "已请求结束游戏，但进程尚未退出；请稍后检查运行状态",
                    "CHECK_RUNNING_STATE",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(TerminateGameResult {
            game_id: input.game_id,
            stopped: true,
            process_state: ProcessState::Stopped,
        })
    }

    /// 真正启动已登记程序。只给公开 `launch_game`（有活跃任务保护）和动作线程
    /// （`RESTORE_AND_LAUNCH` 在自己的任务内）调用。
    pub(crate) fn launch_registered(&mut self, stored: &StoredGame) -> AppResult<LaunchGameResult> {
        self.reap_processes();
        self.ensure_process_available(&stored.game_id)?;
        match stored.save_state {
            SaveState::Offloaded | SaveState::Missing => {
                return Err(error(
                    "OFFLOADED",
                    "本地存档不在本机，不能直接开始游戏；请先重新连接网盘并恢复",
                    "RESTORE_FROM_CLOUD",
                ));
            }
            SaveState::Unknown => {
                return Err(error(
                    "SAVE_STATE_UNKNOWN",
                    "本地进度状态尚未核对，请先检查存档位置",
                    "CHECK_PATH",
                ));
            }
            _ => {}
        }
        let program = canonical_program(Path::new(&stored.program_path)).map_err(|failure| {
            if failure.code == "PATH_LINK_NOT_ALLOWED" {
                failure
            } else {
                error(
                    "GAME_MISSING",
                    "找不到已登记的游戏程序，请重新关联本机程序",
                    "RELINK_PROGRAM",
                )
            }
        })?;
        // Record an intent before the side effect. A crash in the small spawn-to-update
        // window then yields UNKNOWN instead of forgetting a possibly running game.
        let game_id = stored.game_id.clone();
        self.tracked.insert(
            game_id.clone(),
            TrackedProcess {
                record: ProcessRecord {
                    game_id: game_id.clone(),
                    pid: None,
                    created_at: None,
                },
                child: None,
                uncertain: true,
            },
        );
        if let Err(failure) = self.persist_tracking() {
            self.tracked.remove(&game_id);
            let _ = self.persist_tracking();
            return Err(failure);
        }
        let spawned = match self.processes.spawn(&program) {
            Ok(spawned) => spawned,
            Err(_) => {
                self.tracked.remove(&game_id);
                let _ = self.persist_tracking();
                return Err(error(
                    "LAUNCH_FAILED",
                    "Windows 未能启动这个游戏程序，请确认文件完整且可以运行",
                    "CHECK_PROGRAM",
                ));
            }
        };
        let pid = spawned.pid;
        self.tracked.insert(
            game_id.clone(),
            TrackedProcess {
                record: ProcessRecord {
                    game_id,
                    pid: Some(pid),
                    created_at: spawned.created_at,
                },
                child: Some(spawned.child),
                uncertain: false,
            },
        );
        // The pending record is already durable. If this update cannot be saved, the
        // current session still tracks the child and the next restart stays conservative.
        let _ = self.persist_tracking();
        self.playtime.begin(&stored.game_id, Local::now());
        Ok(LaunchGameResult {
            game_id: stored.game_id.clone(),
            launched: true,
            pid: Some(pid),
            process_state: ProcessState::Running,
        })
    }

    pub fn open_location(&mut self, input: OpenLocationInput) -> AppResult<OpenLocationResult> {
        self.check_ready()?;
        let stored = self
            .library
            .as_ref()
            .expect("checked ready")
            .games
            .iter()
            .find(|game| game.game_id == input.game_id)
            .cloned()
            .ok_or_else(|| {
                error(
                    "GAME_NOT_FOUND",
                    "这款游戏已不在本机登记中",
                    "REFRESH_LIBRARY",
                )
            })?;
        let program = PathBuf::from(&stored.program_path);
        let target = if program.exists() {
            program
        } else {
            program
                .parent()
                .filter(|parent| parent.exists())
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    error(
                        "LOCATION_MISSING",
                        "登记的安装位置已不存在，无法打开",
                        "RELINK_PROGRAM",
                    )
                })?
        };
        Command::new("explorer.exe")
            .arg(format!("/select,{}", target.to_string_lossy()))
            .spawn()
            .map_err(|_| {
                error(
                    "OPEN_LOCATION_FAILED",
                    "无法调用 Windows 资源管理器打开该位置",
                    "RETRY",
                )
            })?;
        Ok(OpenLocationResult { opened: true })
    }

    pub fn get_task(&mut self, input: GetTaskInput) -> AppResult<TaskView> {
        self.check_ready()?;
        self.jobs()?.get_task(&input.task_id)
    }

    pub fn get_request(&mut self, input: GetRequestInput) -> AppResult<crate::jobs::RequestView> {
        self.check_ready()?;
        self.jobs()?.get_request(&input.request_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::SpawnedProcess;
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    struct FakeProcessState {
        next_pid: u32,
        next_created: u64,
        observations: HashMap<(u32, u64), ProcessObservation>,
        spawned: Vec<PathBuf>,
    }

    impl FakeProcessState {
        fn new() -> Self {
            Self {
                next_pid: 40_000,
                next_created: 1_000,
                observations: HashMap::new(),
                spawned: Vec::new(),
            }
        }
    }

    struct FakeChild {
        state: Arc<Mutex<FakeProcessState>>,
        pid: u32,
        created_at: u64,
    }

    impl ManagedChild for FakeChild {
        fn try_wait(&mut self) -> std::io::Result<Option<()>> {
            match self
                .state
                .lock()
                .unwrap()
                .observations
                .get(&(self.pid, self.created_at))
            {
                Some(ProcessObservation::Running) => Ok(None),
                Some(ProcessObservation::Exited) => Ok(Some(())),
                Some(ProcessObservation::Uncertain) | None => {
                    Err(std::io::Error::other("fake process identity unavailable"))
                }
            }
        }
    }

    struct FakeProcessService {
        state: Arc<Mutex<FakeProcessState>>,
    }

    impl FakeProcessService {
        fn new() -> (Self, Arc<Mutex<FakeProcessState>>) {
            let state = Arc::new(Mutex::new(FakeProcessState::new()));
            (
                Self {
                    state: state.clone(),
                },
                state,
            )
        }

        fn from_state(state: Arc<Mutex<FakeProcessState>>) -> Self {
            Self { state }
        }
    }

    impl ProcessService for FakeProcessService {
        fn spawn(&mut self, program: &Path) -> std::io::Result<SpawnedProcess> {
            let mut state = self.state.lock().unwrap();
            let pid = state.next_pid;
            let created_at = state.next_created;
            state.next_pid += 1;
            state.next_created += 1;
            state.spawned.push(program.to_path_buf());
            state
                .observations
                .insert((pid, created_at), ProcessObservation::Running);
            Ok(SpawnedProcess {
                pid,
                created_at: Some(created_at),
                child: Box::new(FakeChild {
                    state: self.state.clone(),
                    pid,
                    created_at,
                }),
            })
        }

        fn observe(&mut self, pid: u32, created_at: u64) -> ProcessObservation {
            self.state
                .lock()
                .unwrap()
                .observations
                .get(&(pid, created_at))
                .copied()
                .unwrap_or(ProcessObservation::Exited)
        }

        fn terminate(&mut self, pid: u32, created_at: u64) -> ProcessTermination {
            let mut state = self.state.lock().unwrap();
            match state.observations.get(&(pid, created_at)) {
                Some(ProcessObservation::Running) => {
                    state
                        .observations
                        .insert((pid, created_at), ProcessObservation::Exited);
                    ProcessTermination::Terminated
                }
                Some(ProcessObservation::Exited) => ProcessTermination::AlreadyExited,
                Some(ProcessObservation::Uncertain) | None => ProcessTermination::IdentityMismatch,
            }
        }
    }

    struct Fixture {
        _tmp: TempDir,
        root: PathBuf,
        program: PathBuf,
        saves: PathBuf,
        data_dir: PathBuf,
        service: AppService,
    }

    fn create_fake_exe(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, b"MZ-gamehub-test-fixture").unwrap();
        path
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let program = create_fake_exe(&root.join("Game"), "Demo.exe");
        let saves = root.join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = root.join("data");
        let service = AppService::open_at(data_dir.clone());
        Fixture {
            _tmp: tmp,
            root,
            program,
            saves,
            data_dir,
            service,
        }
    }

    fn appearance() -> AppearanceInput {
        AppearanceInput {
            backdrop: None,
            cover: None,
            logo: None,
            expected_revision: 0,
            poster: ArtworkChoice {
                mode: ArtworkMode::Keep,
                preview_id: None,
            },
            icon: ArtworkChoice {
                mode: ArtworkMode::Keep,
                preview_id: None,
            },
            poster_focus: PosterFocus::default(),
        }
    }

    fn select(
        service: &mut AppService,
        edit_id: &str,
        purpose: PickPurpose,
        path: &Path,
    ) -> String {
        service
            .record_selection(edit_id, purpose, path.to_path_buf())
            .unwrap()
            .selection_id
    }

    fn input_for(
        edit_id: &str,
        program_selection: Option<String>,
        root_selection: Option<String>,
        name: &str,
    ) -> SaveGameInput {
        let roots = root_selection
            .map(|selection_id| RootInput {
                root_id: None,
                kind: RootKind::Directory,
                selection_id: Some(selection_id),
            })
            .into_iter()
            .collect();
        SaveGameInput {
            edit_id: edit_id.to_owned(),
            game_id: None,
            expected_revision: 0,
            name: name.to_owned(),
            program_selection_id: program_selection,
            roots,
            appearance: appearance(),
        }
    }

    fn add_game(fx: &mut Fixture, name: &str, with_saves: bool) -> GameDetail {
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let saves = with_saves.then(|| {
            select(
                &mut fx.service,
                &edit,
                PickPurpose::SaveDirectory,
                &fx.saves,
            )
        });
        fx.service
            .save_game(input_for(&edit, Some(program), saves, name))
            .unwrap()
            .game
    }

    fn add_game_to(
        service: &mut AppService,
        program: &Path,
        saves: &Path,
        name: &str,
    ) -> GameDetail {
        let edit = service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let selected_program = select(service, &edit, PickPurpose::Program, program);
        let selected_saves = select(service, &edit, PickPurpose::SaveDirectory, saves);
        service
            .save_game(input_for(
                &edit,
                Some(selected_program),
                Some(selected_saves),
                name,
            ))
            .unwrap()
            .game
    }

    fn edit_input(detail: &GameDetail, edit_id: &str, name: &str) -> SaveGameInput {
        SaveGameInput {
            edit_id: edit_id.to_owned(),
            game_id: Some(detail.game_id.clone()),
            expected_revision: detail.revision,
            name: name.to_owned(),
            program_selection_id: None,
            roots: detail
                .roots
                .iter()
                .map(|root| RootInput {
                    root_id: Some(root.root_id.clone()),
                    kind: root.kind,
                    selection_id: None,
                })
                .collect(),
            appearance: AppearanceInput {
                backdrop: None,
                cover: None,
                logo: None,
                expected_revision: detail.revision,
                poster: ArtworkChoice {
                    mode: ArtworkMode::Keep,
                    preview_id: None,
                },
                icon: ArtworkChoice {
                    mode: ArtworkMode::Keep,
                    preview_id: None,
                },
                poster_focus: detail.poster_focus,
            },
        }
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        let image = RgbaImage::from_fn(width, height, |_x, y| {
            Rgba([210, 110, (y % 255) as u8, 255])
        });
        DynamicImage::ImageRgba8(image)
            .save_with_format(path, ImageFormat::Png)
            .unwrap();
    }

    #[cfg(windows)]
    fn make_test_junction(link: &Path, target: &Path) {
        let output = Command::new("cmd.exe")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink for a temporary junction");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::os::windows::fs::MetadataExt;
        assert_ne!(
            fs::symlink_metadata(link).unwrap().file_attributes() & 0x400,
            0
        );
    }

    #[test]
    fn registers_trimmed_name_in_empty_local_library() {
        let mut fx = fixture();
        let game = add_game(&mut fx, "  雾谷纪行  ", true);
        assert_eq!(game.name, "雾谷纪行");
        assert_eq!(game.revision, 1);
        assert_eq!(game.rules_version, 1);
        assert_eq!(game.save_state, SaveState::Local);
        assert_eq!(game.primary_action, PrimaryAction::Launch);
        assert!(game.allowed_actions.contains(&GameAction::Launch));
        assert!(game.roots.len() == 1);
        assert_eq!(game.install_state, InstallState::Installed);
        assert_eq!(game.cloud_state, CloudState::Disconnected);
        assert!(fx.data_dir.join("library.json").exists());

        let bootstrap = fx.service.get_bootstrap().unwrap();
        assert_eq!(bootstrap.games.len(), 1);
        assert_eq!(bootstrap.storage.state, StorageState::Disconnected);
        assert!(bootstrap.tasks.is_empty());

        let listed = fx.service.list_games().unwrap();
        assert_eq!(listed.games[0].name, "雾谷纪行");
        assert_eq!(
            fx.service
                .get_game(GetGameInput {
                    game_id: game.game_id.clone()
                })
                .unwrap()
                .game,
            game
        );
    }

    #[test]
    fn zero_save_roots_is_launch_only_and_empty_name_is_rejected() {
        let mut fx = fixture();
        let game = add_game(&mut fx, "仅启动", false);
        assert_eq!(game.rules_version, 0);
        assert_eq!(game.save_state, SaveState::NotConfigured);
        assert_eq!(game.primary_action, PrimaryAction::LaunchOnly);

        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let failed = fx
            .service
            .save_game(input_for(&edit, Some(program), None, "   "))
            .unwrap_err();
        assert_eq!(failed.code, "INVALID_NAME");
        assert_eq!(failed.next, "EDIT_NAME");
    }

    #[test]
    fn same_exe_cannot_be_registered_twice() {
        let mut fx = fixture();
        let first = add_game(&mut fx, "第一款", false);
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let failed = fx
            .service
            .save_game(input_for(&edit, Some(program), None, "重复"))
            .unwrap_err();
        assert_eq!(failed.code, "PROGRAM_ALREADY_REGISTERED");
        assert_eq!(failed.next, "OPEN_EXISTING_GAME");
        assert!(failed.message.contains(&first.name));
        assert_eq!(fx.service.get_bootstrap().unwrap().games.len(), 1);
    }

    #[test]
    fn mixed_install_directory_overlapping_roots_and_app_data_are_rejected() {
        let mut fx = fixture();

        // 安装/混合目录
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let mixed = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &fx.root.join("Game"),
        );
        let failed = fx
            .service
            .save_game(input_for(&edit, Some(program), Some(mixed), "混合目录"))
            .unwrap_err();
        assert_eq!(failed.code, "ROOT_MIXED_DIRECTORY");
        assert_eq!(failed.next, "CHOOSE_SAVE_SUBDIR");

        // 同一次提交的两个目录重叠
        let nested = fx.root.join("Saves").join("Slot1");
        fs::create_dir_all(&nested).unwrap();
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let parent = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &fx.saves,
        );
        let child = select(&mut fx.service, &edit, PickPurpose::SaveDirectory, &nested);
        let mut input = input_for(&edit, Some(program), Some(parent), "重叠目录");
        input.roots.push(RootInput {
            root_id: None,
            kind: RootKind::Directory,
            selection_id: Some(child),
        });
        assert_eq!(
            fx.service.save_game(input).unwrap_err().code,
            "ROOT_OVERLAP"
        );

        // GameHub 自己的数据目录
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let data_root = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &fx.data_dir,
        );
        assert_eq!(
            fx.service
                .save_game(input_for(&edit, Some(program), Some(data_root), "应用目录"))
                .unwrap_err()
                .code,
            "ROOT_APP_DATA"
        );
        assert!(fx.service.get_bootstrap().unwrap().games.is_empty());
    }

    #[test]
    fn two_games_cannot_share_or_nest_a_writable_save_root() {
        let mut fx = fixture();
        add_game(&mut fx, "第一款", true);
        let second_program = create_fake_exe(&fx.root.join("Game2"), "Second.exe");
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(
            &mut fx.service,
            &edit,
            PickPurpose::Program,
            &second_program,
        );
        let saves = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &fx.saves,
        );
        let failed = fx
            .service
            .save_game(input_for(&edit, Some(program), Some(saves), "第二款"))
            .unwrap_err();
        assert_eq!(failed.code, "ROOT_SHARED_WITH_GAME");
        assert!(failed.message.contains("第一款"));
        assert_eq!(fx.service.get_bootstrap().unwrap().games.len(), 1);
    }

    #[test]
    fn rename_keeps_rules_version_while_adding_a_root_increments_it() {
        let mut fx = fixture();
        let first = add_game(&mut fx, "原名称", true);
        assert_eq!(first.rules_version, 1);

        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(first.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let mut rename = edit_input(&first, &edit, "新名称");
        rename.appearance.expected_revision = first.revision;
        let renamed = fx.service.save_game(rename).unwrap().game;
        assert_eq!(renamed.name, "新名称");
        assert_eq!(renamed.revision, 2);
        assert_eq!(renamed.rules_version, 1);
        assert_eq!(renamed.created_at, first.created_at);

        let extra_dir = fx.root.join("SavesExtra");
        fs::create_dir_all(&extra_dir).unwrap();
        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(first.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let selection = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &extra_dir,
        );
        let mut add_root = edit_input(&renamed, &edit, "新名称");
        add_root.roots.push(RootInput {
            root_id: None,
            kind: RootKind::Directory,
            selection_id: Some(selection),
        });
        let expanded = fx.service.save_game(add_root).unwrap().game;
        assert_eq!(expanded.revision, 3);
        assert_eq!(expanded.rules_version, 2);
        assert_eq!(expanded.roots.len(), 2);
    }

    #[test]
    fn stale_revision_and_reused_consumed_draft_are_rejected() {
        let mut fx = fixture();
        let first = add_game(&mut fx, "雾谷纪行", true);
        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(first.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let mut stale = edit_input(&first, &edit, "旧版本提交");
        stale.expected_revision = first.revision.saturating_sub(1);
        stale.appearance.expected_revision = stale.expected_revision;
        let failed = fx.service.save_game(stale).unwrap_err();
        assert_eq!(failed.code, "REVISION_CONFLICT");
        assert_eq!(
            fx.service
                .get_game(GetGameInput {
                    game_id: first.game_id.clone()
                })
                .unwrap()
                .game
                .name,
            "雾谷纪行"
        );

        // 草稿在成功后失效；不能复用同一个 editId 再次写入。
        let mut ok = edit_input(&first, &edit, "新名字");
        ok.expected_revision = first.revision;
        ok.appearance.expected_revision = first.revision;
        fx.service.save_game(ok).unwrap();
        let replay = edit_input(&first, &edit, "重放");
        let failed = fx
            .service
            .save_game(SaveGameInput {
                expected_revision: first.revision + 1,
                ..replay
            })
            .unwrap_err();
        assert_eq!(failed.code, "DRAFT_EXPIRED");
    }

    #[test]
    fn cinema_art_is_saved_separately_and_overrides_downloads() {
        let mut fx = fixture();
        let path = fx.root.join("hero.png");
        write_png(&path, 80, 42);
        assert!(artwork::prepare_artwork(&path, ArtworkSlot::Logo).is_err());
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let selection_id = select(&mut fx.service, &edit, PickPurpose::Backdrop, &path);
        let preview = fx
            .service
            .preview_artwork(PreviewArtworkInput {
                edit_id: edit.clone(),
                selection_id,
            })
            .unwrap();
        let mut input = input_for(&edit, Some(program), None, "cinema");
        input.appearance.backdrop = Some(ArtworkChoice {
            mode: ArtworkMode::Replace,
            preview_id: Some(preview.preview_id),
        });
        let game = fx.service.save_game(input).unwrap().game;
        assert!(game.poster_id.is_none());
        let dir = fx.data_dir.join("media").join(&game.game_id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("meta.json"),
            r#"{"backdrop":"backdrop.png","cover":"cover.png"}"#,
        )
        .unwrap();
        write_png(&dir.join("backdrop.png"), 25, 10);
        write_png(&dir.join("cover.png"), 20, 10);
        let appearance = fx.service.stored_game(&game.game_id).unwrap().appearance;
        let view =
            crate::game_media::read_game_media(&fx.data_dir, &game.game_id, &appearance).unwrap();
        assert_eq!(view.backdrop_url, Some(preview.data_url));
        assert!(view.cover_url.is_some());
    }

    #[test]
    fn artwork_preview_saves_inside_app_directory_and_survives_source_deletion() {
        let mut fx = fixture();
        let poster_source = fx.root.join("poster.png");
        write_png(&poster_source, 320, 180);
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let picked = select(&mut fx.service, &edit, PickPurpose::Poster, &poster_source);
        let preview = fx
            .service
            .preview_artwork(PreviewArtworkInput {
                edit_id: edit.clone(),
                selection_id: picked,
            })
            .unwrap();
        assert_eq!(preview.slot, ArtworkSlot::Poster);
        assert_eq!((preview.width, preview.height), (320, 180));
        assert!(preview.data_url.starts_with("data:image/png;base64,"));

        let mut input = input_for(&edit, Some(program), None, "有海报的游戏");
        input.appearance.poster = ArtworkChoice {
            mode: ArtworkMode::Replace,
            preview_id: Some(preview.preview_id.clone()),
        };
        let saved = fx.service.save_game(input).unwrap().game;
        let asset_id = saved.poster_id.clone().expect("poster asset id");
        assert!(fx
            .data_dir
            .join("artwork")
            .join(&saved.game_id)
            .join(&asset_id)
            .exists());
        assert!(saved
            .poster_url
            .as_deref()
            .is_some_and(|url| url.starts_with("data:image/png;base64,")));

        fs::remove_file(&poster_source).unwrap();
        let reloaded = fx
            .service
            .get_game(GetGameInput {
                game_id: saved.game_id.clone(),
            })
            .unwrap()
            .game;
        assert!(reloaded.poster_url.is_some());

        // 取消编辑不修改已保存海报。
        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(saved.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        fx.service
            .cancel_edit(CancelEditInput { edit_id: edit })
            .unwrap();
        let unchanged = fx
            .service
            .get_game(GetGameInput {
                game_id: saved.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(unchanged.poster_id, saved.poster_id);

        // 恢复默认后照片引用清空，旧文件在保存成功后才移除。
        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(saved.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let mut reset = edit_input(&saved, &edit, &saved.name);
        reset.appearance.poster = ArtworkChoice {
            mode: ArtworkMode::Reset,
            preview_id: None,
        };
        let cleared = fx.service.save_game(reset).unwrap().game;
        assert!(cleared.poster_id.is_none());
        assert!(cleared.poster_url.is_none());
        assert!(!fx
            .data_dir
            .join("artwork")
            .join(&saved.game_id)
            .join(&asset_id)
            .exists());
    }

    #[test]
    fn cancel_or_invalid_artwork_preserves_previous_preview_and_image() {
        let mut fx = fixture();
        let good = fx.root.join("good.png");
        let bad = fx.root.join("bad.png");
        write_png(&good, 64, 64);
        fs::write(&bad, b"not an image").unwrap();
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let picked = select(&mut fx.service, &edit, PickPurpose::Poster, &good);
        let preview = fx
            .service
            .preview_artwork(PreviewArtworkInput {
                edit_id: edit.clone(),
                selection_id: picked,
            })
            .unwrap();
        let bad_pick = select(&mut fx.service, &edit, PickPurpose::Poster, &bad);
        let failure = fx
            .service
            .preview_artwork(PreviewArtworkInput {
                edit_id: edit.clone(),
                selection_id: bad_pick,
            })
            .unwrap_err();
        assert_eq!(failure.code, "ARTWORK_UNSUPPORTED_FORMAT");

        // 失败预览已被拒绝；原预览凭据仍可保存，不会写入损坏图片。
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let mut input = input_for(&edit, Some(program), None, "失败不改旧图");
        input.appearance.poster = ArtworkChoice {
            mode: ArtworkMode::Replace,
            preview_id: Some(preview.preview_id),
        };
        let saved = fx.service.save_game(input).unwrap().game;
        assert_eq!(saved.poster_url, Some(preview.data_url));
    }

    #[test]
    fn unlink_removes_only_registration_and_keeps_files_artwork_and_saves() {
        let mut fx = fixture();
        let poster_source = fx.root.join("poster.png");
        write_png(&poster_source, 40, 40);
        let edit = fx
            .service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program = select(&mut fx.service, &edit, PickPurpose::Program, &fx.program);
        let saves = select(
            &mut fx.service,
            &edit,
            PickPurpose::SaveDirectory,
            &fx.saves,
        );
        let poster = select(&mut fx.service, &edit, PickPurpose::Poster, &poster_source);
        let preview = fx
            .service
            .preview_artwork(PreviewArtworkInput {
                edit_id: edit.clone(),
                selection_id: poster,
            })
            .unwrap();
        let mut input = input_for(&edit, Some(program), Some(saves), "移出测试");
        input.appearance.poster = ArtworkChoice {
            mode: ArtworkMode::Replace,
            preview_id: Some(preview.preview_id),
        };
        let saved = fx.service.save_game(input).unwrap().game;
        let asset = saved.poster_id.clone().unwrap();
        let asset_path = fx
            .data_dir
            .join("artwork")
            .join(&saved.game_id)
            .join(&asset);
        let save_file = fx.saves.join("slot.dat");
        fs::write(&save_file, b"precious save").unwrap();

        let result = fx
            .service
            .unlink_game(RequestInput {
                game_id: saved.game_id.clone(),
                request_id: "request-1".to_owned(),
            })
            .unwrap();
        assert!(result.unlinked);
        assert!(fx.service.get_bootstrap().unwrap().games.is_empty());
        assert!(fx.program.exists());
        assert!(save_file.exists());
        assert!(asset_path.exists());
        assert!(
            fx.service
                .get_game(GetGameInput {
                    game_id: saved.game_id
                })
                .unwrap_err()
                .code
                == "GAME_NOT_FOUND"
        );
    }

    #[test]
    fn missing_program_changes_primary_action_and_blocks_launch() {
        let mut fx = fixture();
        let saved = add_game(&mut fx, "失踪程序", true);
        let moved = fx.root.join("Moved.exe");
        fs::rename(&fx.program, &moved).unwrap();
        let detail = fx
            .service
            .get_game(GetGameInput {
                game_id: saved.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(detail.install_state, InstallState::Missing);
        assert_eq!(detail.primary_action, PrimaryAction::Relink);
        assert!(!detail.allowed_actions.contains(&GameAction::Launch));
        let failed = fx
            .service
            .launch_game(RequestInput {
                game_id: saved.game_id,
                request_id: "r".to_owned(),
            })
            .unwrap_err();
        assert_eq!(failed.code, "GAME_MISSING");
        assert_eq!(failed.next, "RELINK_PROGRAM");
    }

    #[test]
    fn policy_never_downgrades_offloaded_to_launch_when_storage_is_missing() {
        let (primary, allowed) = compute_policy(
            InstallState::Installed,
            ProcessState::Stopped,
            SaveState::Offloaded,
            CloudState::Disconnected,
            false,
            false,
            false,
        );
        assert_eq!(primary, PrimaryAction::ConnectStorage);
        assert!(allowed.contains(&GameAction::FindBackup));
        assert!(!allowed.contains(&GameAction::Launch));
        assert!(!allowed.contains(&GameAction::StartNew));

        let (primary, allowed) = compute_policy(
            InstallState::Installed,
            ProcessState::Stopped,
            SaveState::NewGame,
            CloudState::Disconnected,
            false,
            false,
            false,
        );
        assert_eq!(primary, PrimaryAction::StartNew);
        assert!(allowed.contains(&GameAction::StartNew));

        let (primary, allowed) = compute_policy(
            InstallState::Installed,
            ProcessState::Running,
            SaveState::Local,
            CloudState::Disconnected,
            false,
            false,
            false,
        );
        assert_eq!(primary, PrimaryAction::Running);
        assert_eq!(allowed, vec![GameAction::Running]);
    }

    #[test]
    fn connected_local_game_offers_cloud_backup_and_never_offload() {
        let (primary, allowed) = compute_policy(
            InstallState::Installed,
            ProcessState::Stopped,
            SaveState::Local,
            CloudState::Available,
            true,
            false,
            false,
        );
        assert_eq!(primary, PrimaryAction::Launch);
        assert!(allowed.contains(&GameAction::CloudBackup));
        assert!(allowed.contains(&GameAction::Backup));
        assert!(allowed.contains(&GameAction::Launch));
        assert!(!allowed.contains(&GameAction::Offload));

        let (_, disconnected) = compute_policy(
            InstallState::Installed,
            ProcessState::Stopped,
            SaveState::Local,
            CloudState::Disconnected,
            false,
            false,
            false,
        );
        assert!(!disconnected.contains(&GameAction::CloudBackup));
        assert!(!disconnected.contains(&GameAction::Offload));
    }

    #[cfg(windows)]
    #[test]
    fn retained_root_revalidates_reparse_points() {
        let mut fx = fixture();
        let game = add_game(&mut fx, "保留根检查", true);
        let replacement = fx.root.join("ReplacementSaves");
        fs::create_dir_all(&replacement).unwrap();
        fs::remove_dir(&fx.saves).unwrap();
        make_test_junction(&fx.saves, &replacement);

        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(game.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let failure = fx
            .service
            .save_game(edit_input(&game, &edit, "只改名称"))
            .unwrap_err();
        assert_eq!(failure.code, "ROOT_LINK_NOT_ALLOWED");
        assert_eq!(failure.next, "CHOOSE_ANOTHER");
        let unchanged = fx
            .service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(unchanged.name, game.name);
        assert_eq!(unchanged.revision, game.revision);
        assert_eq!(unchanged.roots, game.roots);
        fs::remove_dir(&fx.saves).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn retained_program_does_not_follow_a_reparse_point() {
        let mut fx = fixture();
        let game = add_game(&mut fx, "原程序", false);
        let original_dir = fx.root.join("Game");
        let moved_dir = fx.root.join("MovedOriginal");
        fs::rename(&original_dir, &moved_dir).unwrap();
        let replacement_dir = fx.root.join("ReplacementProgram");
        fs::create_dir_all(&replacement_dir).unwrap();
        fs::rename(moved_dir.join("Demo.exe"), replacement_dir.join("Demo.exe")).unwrap();
        make_test_junction(&original_dir, &replacement_dir);

        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(game.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let failure = fx
            .service
            .save_game(edit_input(&game, &edit, "不应保存"))
            .unwrap_err();
        assert_eq!(failure.code, "PATH_LINK_NOT_ALLOWED");
        let unchanged = fx
            .service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(unchanged.name, game.name);
        assert_eq!(unchanged.program_path, game.program_path);
        assert_eq!(unchanged.revision, game.revision);
        fs::remove_dir(&original_dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn canonicalized_data_dir_overlap_cannot_be_bypassed_by_a_junction_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let actual_data = tmp.path().join("actual-data");
        fs::create_dir_all(&actual_data).unwrap();
        let alias = tmp.path().join("data-link");
        make_test_junction(&alias, &actual_data);
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let mut service = AppService::open_at(alias.clone());
        let edit = service
            .begin_edit(BeginEditInput { game_id: None })
            .unwrap()
            .edit_id;
        let program_selection = select(&mut service, &edit, PickPurpose::Program, &program);
        let data_selection = select(
            &mut service,
            &edit,
            PickPurpose::SaveDirectory,
            &actual_data,
        );
        let failure = service
            .save_game(input_for(
                &edit,
                Some(program_selection),
                Some(data_selection),
                "应用目录别名",
            ))
            .unwrap_err();
        assert_eq!(failure.code, "ROOT_APP_DATA");
        assert!(service.get_bootstrap().unwrap().games.is_empty());
        fs::remove_dir(&alias).unwrap();
    }

    #[test]
    fn missing_retained_program_can_still_be_renamed() {
        let mut fx = fixture();
        let game = add_game(&mut fx, "程序缺失", false);
        fs::remove_file(&fx.program).unwrap();
        let edit = fx
            .service
            .begin_edit(BeginEditInput {
                game_id: Some(game.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let renamed = fx
            .service
            .save_game(edit_input(&game, &edit, "仍可改名"))
            .unwrap()
            .game;
        assert_eq!(renamed.name, "仍可改名");
        assert_eq!(renamed.program_path, game.program_path);
        assert_eq!(renamed.install_state, InstallState::Missing);
    }

    #[test]
    fn editing_never_downgrades_protected_save_state() {
        for state in [
            SaveState::Offloaded,
            SaveState::NewGame,
            SaveState::Missing,
            SaveState::Unknown,
        ] {
            let mut fx = fixture();
            let game = add_game(&mut fx, "受保护状态", true);
            fx.service.library.as_mut().unwrap().games[0].save_state = state;
            persistence::save_library(&fx.data_dir, fx.service.library.as_ref().unwrap()).unwrap();
            let detail = fx
                .service
                .get_game(GetGameInput {
                    game_id: game.game_id.clone(),
                })
                .unwrap()
                .game;
            assert_eq!(detail.save_state, state);

            let edit = fx
                .service
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap()
                .edit_id;
            let renamed = fx
                .service
                .save_game(edit_input(&detail, &edit, "只改名称"))
                .unwrap()
                .game;
            assert_eq!(renamed.roots.len(), 1);
            assert_eq!(renamed.save_state, state);

            let edit = fx
                .service
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap()
                .edit_id;
            let mut remove_all_roots = edit_input(&renamed, &edit, "移除全部根");
            remove_all_roots.roots.clear();
            let without_roots = fx.service.save_game(remove_all_roots).unwrap().game;
            assert!(without_roots.roots.is_empty());
            assert_eq!(without_roots.save_state, state);

            let (primary, _) = compute_policy(
                without_roots.install_state,
                ProcessState::Stopped,
                without_roots.save_state,
                without_roots.cloud_state,
                false,
                false,
                false,
            );
            match state {
                SaveState::Offloaded | SaveState::Missing => {
                    assert_eq!(primary, PrimaryAction::ConnectStorage);
                    assert_eq!(
                        fx.service
                            .launch_game(RequestInput {
                                game_id: game.game_id,
                                request_id: "request-launch".to_owned(),
                            })
                            .unwrap_err()
                            .code,
                        "OFFLOADED"
                    );
                }
                SaveState::NewGame => assert_eq!(primary, PrimaryAction::StartNew),
                SaveState::Unknown => {
                    assert_eq!(primary, PrimaryAction::CheckPath);
                    assert_eq!(
                        fx.service
                            .launch_game(RequestInput {
                                game_id: game.game_id,
                                request_id: "request-launch".to_owned(),
                            })
                            .unwrap_err()
                            .code,
                        "SAVE_STATE_UNKNOWN"
                    );
                }
                _ => unreachable!("only protected states are tested"),
            }
        }
    }

    #[test]
    fn running_process_identity_survives_restart_and_blocks_mutations() {
        let tmp = tempfile::tempdir().unwrap();
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let saves = tmp.path().join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = tmp.path().join("data");
        let (fake, state) = FakeProcessService::new();
        let mut service =
            AppService::open_at_with_process_service(data_dir.clone(), Box::new(fake));
        let game = add_game_to(&mut service, &program, &saves, "运行中的游戏");

        // A draft opened before launch must still be blocked at save time.
        let edit = service
            .begin_edit(BeginEditInput {
                game_id: Some(game.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let rename = edit_input(&game, &edit, "不应保存的新名字");
        let launched = service
            .launch_game(RequestInput {
                game_id: game.game_id.clone(),
                request_id: "request-launch".to_owned(),
            })
            .unwrap();
        assert!(launched.launched);
        assert_eq!(launched.process_state, ProcessState::Running);
        assert_eq!(launched.pid, Some(40_000));
        assert_eq!(
            state.lock().unwrap().spawned,
            vec![canonical_program(&program).unwrap()]
        );

        let live = service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(live.process_state, ProcessState::Running);
        assert_eq!(live.primary_action, PrimaryAction::Running);
        assert_eq!(live.allowed_actions, vec![GameAction::Running]);
        assert_eq!(service.save_game(rename).unwrap_err().code, "GAME_RUNNING");
        assert_eq!(
            service
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap_err()
                .code,
            "GAME_RUNNING"
        );

        // Dropping AppService only drops our handles; the fake process stays alive.
        drop(service);
        let mut restarted = AppService::open_at_with_process_service(
            data_dir,
            Box::new(FakeProcessService::from_state(state)),
        );
        let detail = restarted
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(detail.process_state, ProcessState::Running);
        assert_eq!(detail.primary_action, PrimaryAction::Running);
        assert_eq!(detail.allowed_actions, vec![GameAction::Running]);
        assert_eq!(
            restarted
                .launch_game(RequestInput {
                    game_id: game.game_id.clone(),
                    request_id: "request-again".to_owned(),
                })
                .unwrap_err()
                .code,
            "GAME_RUNNING"
        );
        assert_eq!(
            restarted
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap_err()
                .code,
            "GAME_RUNNING"
        );
        assert_eq!(
            restarted
                .unlink_game(RequestInput {
                    game_id: game.game_id.clone(),
                    request_id: "request-unlink".to_owned(),
                })
                .unwrap_err()
                .code,
            "GAME_RUNNING"
        );
        assert_eq!(restarted.get_bootstrap().unwrap().games.len(), 1);
    }

    #[test]
    fn uncertain_process_state_is_unknown_and_reconciles_when_identity_is_confirmed() {
        let tmp = tempfile::tempdir().unwrap();
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let saves = tmp.path().join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = tmp.path().join("data");
        let (fake, state) = FakeProcessService::new();
        let mut service =
            AppService::open_at_with_process_service(data_dir.clone(), Box::new(fake));
        let game = add_game_to(&mut service, &program, &saves, "状态待核对");
        let edit = service
            .begin_edit(BeginEditInput {
                game_id: Some(game.game_id.clone()),
            })
            .unwrap()
            .edit_id;
        let rename = edit_input(&game, &edit, "不应保存");
        service
            .launch_game(RequestInput {
                game_id: game.game_id.clone(),
                request_id: "request-launch".to_owned(),
            })
            .unwrap();
        let identity = *state
            .lock()
            .unwrap()
            .observations
            .keys()
            .next()
            .expect("spawned identity");
        state
            .lock()
            .unwrap()
            .observations
            .insert(identity, ProcessObservation::Uncertain);

        let uncertain = service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(uncertain.process_state, ProcessState::Unknown);
        assert_eq!(uncertain.primary_action, PrimaryAction::Running);
        assert_eq!(uncertain.allowed_actions, vec![GameAction::Running]);
        assert_eq!(
            service.save_game(rename).unwrap_err().code,
            "PROCESS_STATE_UNKNOWN"
        );
        assert_eq!(
            service
                .launch_game(RequestInput {
                    game_id: game.game_id.clone(),
                    request_id: "request-again".to_owned(),
                })
                .unwrap_err()
                .code,
            "PROCESS_STATE_UNKNOWN"
        );
        assert_eq!(
            service
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap_err()
                .code,
            "PROCESS_STATE_UNKNOWN"
        );
        assert_eq!(
            service
                .unlink_game(RequestInput {
                    game_id: game.game_id.clone(),
                    request_id: "request-unlink".to_owned(),
                })
                .unwrap_err()
                .code,
            "PROCESS_STATE_UNKNOWN"
        );

        drop(service);
        state
            .lock()
            .unwrap()
            .observations
            .insert(identity, ProcessObservation::Running);
        let mut alive_again = AppService::open_at_with_process_service(
            data_dir.clone(),
            Box::new(FakeProcessService::from_state(state.clone())),
        );
        assert_eq!(
            alive_again
                .get_game(GetGameInput {
                    game_id: game.game_id.clone(),
                })
                .unwrap()
                .game
                .process_state,
            ProcessState::Running
        );
        drop(alive_again);

        state
            .lock()
            .unwrap()
            .observations
            .insert(identity, ProcessObservation::Exited);
        let mut exited = AppService::open_at_with_process_service(
            data_dir.clone(),
            Box::new(FakeProcessService::from_state(state)),
        );
        let stopped = exited
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(stopped.process_state, ProcessState::Stopped);
        assert_eq!(stopped.primary_action, PrimaryAction::Launch);
        assert!(crate::process::load_records(&data_dir).unwrap().is_empty());
    }

    #[test]
    fn corrupt_process_tracking_is_fail_closed_not_treated_as_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let saves = tmp.path().join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = tmp.path().join("data");
        let (fake, _) = FakeProcessService::new();
        let mut service =
            AppService::open_at_with_process_service(data_dir.clone(), Box::new(fake));
        let game = add_game_to(&mut service, &program, &saves, "状态文件损坏");
        drop(service);
        fs::write(process::records_path(&data_dir), b"{ broken").unwrap();

        let (fake, _) = FakeProcessService::new();
        let mut service = AppService::open_at_with_process_service(data_dir, Box::new(fake));
        let detail = service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(detail.process_state, ProcessState::Unknown);
        assert_eq!(detail.primary_action, PrimaryAction::Running);
        assert_eq!(
            service
                .launch_game(RequestInput {
                    game_id: game.game_id.clone(),
                    request_id: "request-launch".to_owned(),
                })
                .unwrap_err()
                .code,
            "PROCESS_TRACKING_INVALID"
        );
        assert_eq!(
            service
                .begin_edit(BeginEditInput {
                    game_id: Some(game.game_id.clone()),
                })
                .unwrap_err()
                .code,
            "PROCESS_TRACKING_INVALID"
        );
        assert_eq!(
            service
                .unlink_game(RequestInput {
                    game_id: game.game_id,
                    request_id: "request-unlink".to_owned(),
                })
                .unwrap_err()
                .code,
            "PROCESS_TRACKING_INVALID"
        );
    }

    #[test]
    fn corrupt_startup_library_never_becomes_an_empty_writable_library() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path()).unwrap();
        fs::write(tmp.path().join("library.json"), b"{ broken").unwrap();
        let mut service = AppService::open_at(tmp.path().to_path_buf());
        let failure = service.get_bootstrap().unwrap_err();
        assert_eq!(failure.code, "LIBRARY_CORRUPT");
        assert_eq!(
            fs::read(tmp.path().join("library.json")).unwrap(),
            b"{ broken".to_vec()
        );
    }

    #[test]
    fn play_history_persists_completed_launch_and_matches_status() {
        let tmp = tempfile::tempdir().unwrap();
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let saves = tmp.path().join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = tmp.path().join("data");
        let (fake, state) = FakeProcessService::new();
        let mut service =
            AppService::open_at_with_process_service(data_dir.clone(), Box::new(fake));
        let game = add_game_to(&mut service, &program, &saves, "游玩统计");
        let request = |request_id: &str| RequestInput {
            game_id: game.game_id.clone(),
            request_id: request_id.to_owned(),
        };
        service.launch_game(request("launch")).unwrap();
        assert!(service.get_play_history().unwrap()[&game.game_id].is_empty());
        std::thread::sleep(std::time::Duration::from_secs(1));
        service.terminate_game(request("stop")).unwrap();
        let status = service.get_process_statuses().unwrap().games.remove(0);
        assert_eq!(status.process_state, ProcessState::Stopped);
        assert!(status.playtime_seconds >= 1);
        drop(service);
        let mut reopened = AppService::open_at_with_process_service(
            data_dir,
            Box::new(FakeProcessService::from_state(state)),
        );
        let history = serde_json::to_value(reopened.get_play_history().unwrap()).unwrap();
        let sessions = history[&game.game_id].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        let session = &sessions[0];
        let start = chrono::DateTime::parse_from_rfc3339(session["startedAt"].as_str().unwrap()).unwrap();
        let end = chrono::DateTime::parse_from_rfc3339(session["endedAt"].as_str().unwrap()).unwrap();
        assert_eq!((end - start).num_seconds() as u64, status.playtime_seconds);
        assert_eq!(session["endedAt"], status.last_played_at.unwrap());
    }

    #[test]
    fn terminate_game_only_stops_tracked_matching_identity_and_updates_state() {
        let tmp = tempfile::tempdir().unwrap();
        let program = create_fake_exe(&tmp.path().join("Game"), "Demo.exe");
        let saves = tmp.path().join("Saves");
        fs::create_dir_all(&saves).unwrap();
        let data_dir = tmp.path().join("data");
        let (fake, state) = FakeProcessService::new();
        let mut service =
            AppService::open_at_with_process_service(data_dir.clone(), Box::new(fake));
        let game = add_game_to(&mut service, &program, &saves, "Terminate test");
        let request = |request_id: &str| RequestInput {
            game_id: game.game_id.clone(),
            request_id: request_id.to_owned(),
        };

        assert_eq!(
            service
                .terminate_game(request("not-running"))
                .unwrap_err()
                .code,
            "GAME_NOT_RUNNING"
        );
        service.launch_game(request("launch")).unwrap();
        let (pid, created_at) = *state
            .lock()
            .unwrap()
            .observations
            .keys()
            .next()
            .expect("spawned identity");
        // A reused pid with a different creation time must not be terminated.
        assert_eq!(
            service.processes.terminate(pid, created_at.wrapping_add(1)),
            ProcessTermination::IdentityMismatch
        );
        assert_eq!(
            service
                .get_game(GetGameInput {
                    game_id: game.game_id.clone()
                })
                .unwrap()
                .game
                .process_state,
            ProcessState::Running
        );

        let result = service.terminate_game(request("stop")).unwrap();
        assert!(result.stopped);
        assert_eq!(result.process_state, ProcessState::Stopped);
        let detail = service
            .get_game(GetGameInput {
                game_id: game.game_id.clone(),
            })
            .unwrap()
            .game;
        assert_eq!(detail.process_state, ProcessState::Stopped);
        assert_eq!(detail.primary_action, PrimaryAction::Launch);
        assert!(process::load_records(&data_dir).unwrap().is_empty());
        assert_eq!(
            service
                .terminate_game(request("stop-again"))
                .unwrap_err()
                .code,
            "GAME_NOT_RUNNING"
        );
    }
}
