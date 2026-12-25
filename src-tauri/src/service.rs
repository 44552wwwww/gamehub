use crate::artwork::{self, PreparedArtwork};
use crate::error::{ApiError, AppResult};
use crate::jobs::JobStore;
use crate::models::*;
use crate::path_policy::{
    canonical_program, canonical_save_root, is_mixed_install_directory, is_same_or_descendant,
    paths_overlap,
};
use crate::persistence;
use chrono::{Local, SecondsFormat};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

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

struct RunningProcess {
    child: Child,
}

enum AssetPlan {
    Existing(Option<String>),
    Replace(DraftPreview),
}

pub struct AppService {
    data_dir: PathBuf,
    library: Option<LibraryFile>,
    startup_error: Option<ApiError>,
    sessions: HashMap<String, EditSession>,
    running: HashMap<String, RunningProcess>,
    jobs: Option<JobStore>,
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
) -> (PrimaryAction, Vec<GameAction>) {
    if process_state == ProcessState::Running {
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
    if primary == PrimaryAction::Launch && storage_connected {
        allowed.extend([
            GameAction::Backup,
            GameAction::Offload,
            GameAction::ClearLocal,
        ]);
    }
    if primary == PrimaryAction::StartNew && storage_connected {
        allowed.push(GameAction::Backup);
    }
    if primary == PrimaryAction::RestoreAndLaunch {
        allowed.push(GameAction::Restore);
    }
    if primary == PrimaryAction::ConnectStorage {
        allowed.push(GameAction::FindBackup);
    }
    (primary, allowed)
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
        PickPurpose::Poster => dialog
            .set_title("选择详情海报（PNG / JPEG / 静态 WebP）")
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
        let mut library = None;
        let mut startup_error = None;
        match fs::create_dir_all(&data_dir) {
            Err(_) => {
                startup_error = Some(error(
                    "LIBRARY_IO",
                    "无法创建 GameHub 本地数据目录，请检查磁盘写权限",
                    "RETRY_OR_CHECK_DISK",
                ));
            }
            Ok(()) => match persistence::load_library(&data_dir) {
                Ok(loaded) => library = Some(loaded),
                Err(failure) => startup_error = Some(failure),
            },
        }
        let jobs = if startup_error.is_none() {
            match JobStore::open(&data_dir) {
                Ok(store) => Some(store),
                Err(failure) => {
                    startup_error = Some(failure);
                    None
                }
            }
        } else {
            None
        };
        Self {
            data_dir,
            library,
            startup_error,
            sessions: HashMap::new(),
            running: HashMap::new(),
            jobs,
        }
    }

    fn check_ready(&self) -> AppResult<()> {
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

    fn jobs(&self) -> AppResult<&JobStore> {
        self.jobs.as_ref().ok_or_else(|| {
            self.startup_error.clone().unwrap_or_else(|| {
                error("JOBS_UNAVAILABLE", "任务日志当前不可用", "RETRY_OR_RESTORE")
            })
        })
    }

    /// 启动时由外壳消费一次：只返回保守恢复产生的事件，不会重新执行任何副作用。
    pub fn recover_task_events(&self) -> Vec<TaskChangedEvent> {
        self.jobs
            .as_ref()
            .and_then(|store| store.recover_after_restart().ok())
            .unwrap_or_default()
    }

    fn reap_processes(&mut self) {
        let mut exited = Vec::new();
        for (game_id, running) in self.running.iter_mut() {
            match running.child.try_wait() {
                Ok(Some(_)) => exited.push(game_id.clone()),
                Ok(None) => {}
                Err(_) => {
                    // 无法核对子进程时不能宣称它已退出，保留“运行中”。
                }
            }
        }
        for game_id in exited {
            self.running.remove(&game_id);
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
        let process_state = if self.running.contains_key(&stored.game_id) {
            ProcessState::Running
        } else {
            ProcessState::Stopped
        };
        let storage_connected = false;
        let cloud_state = CloudState::Disconnected;
        let (primary_action, allowed_actions) = compute_policy(
            install_state,
            process_state,
            stored.save_state,
            cloud_state,
            storage_connected,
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
            storage: StorageStatus::disconnected(),
            tasks,
        })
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
        existing_roots: &[SaveRoot],
        program: &Path,
        existing_index: Option<usize>,
    ) -> AppResult<()> {
        let mut canonical_roots: Vec<PathBuf> = roots
            .iter()
            .map(|root| canonical_or_stored(Path::new(&root.path)))
            .collect();
        for (index, root) in roots.iter().enumerate() {
            let candidate: &PathBuf = &canonical_roots[index];
            // 已登记根被重新提交时仍必须满足当前规则（例如程序换到同一目录）。
            if paths_overlap(candidate, &self.data_dir) {
                return Err(error(
                    "ROOT_APP_DATA",
                    "存档位置与 GameHub 自己的数据目录重叠",
                    "CHOOSE_ANOTHER",
                ));
            }
            if root.kind == RootKind::Directory && is_mixed_install_directory(candidate, program) {
                return Err(error(
                    "ROOT_MIXED_DIRECTORY",
                    "存档目录包含游戏程序，属于安装或混合目录；请改选专用存档子目录",
                    "CHOOSE_SAVE_SUBDIR",
                ));
            }
            if root.kind == RootKind::File && same_path(candidate, program) {
                return Err(error(
                    "ROOT_INVALID",
                    "不能把游戏程序本身登记成存档文件",
                    "CHOOSE_ANOTHER",
                ));
            }
        }
        // 保留已登记根时以重新解析后的路径作为后续跨游戏比较基准。
        for index in 0..roots.len() {
            canonical_roots[index] = canonical_or_stored(Path::new(&roots[index].path));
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
        let _ = existing_roots;
        Ok(())
    }

    pub fn save_game(&mut self, input: SaveGameInput) -> AppResult<SaveGameResult> {
        self.reap_processes();
        self.check_ready()?;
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
            if self.running.contains_key(&previous.game_id) {
                return Err(error(
                    "GAME_RUNNING",
                    "游戏正在运行，退出游戏后再编辑登记",
                    "WAIT_OR_EXIT",
                ));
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
            canonical_or_stored(Path::new(&previous.program_path))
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
        self.validate_root_set(
            &roots,
            existing.map(|game| game.roots.as_slice()).unwrap_or(&[]),
            &program_path,
            existing_index,
        )?;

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
        let save_state = if roots.is_empty() {
            SaveState::NotConfigured
        } else {
            match existing.map(|game| game.save_state) {
                None => SaveState::Local,
                Some(SaveState::NotConfigured | SaveState::Unknown | SaveState::Missing) => {
                    SaveState::Local
                }
                Some(previous) => previous,
            }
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
            .unwrap_or_else(|| format!("game-{}", uuid::Uuid::new_v4()));
        let timestamp = now_rfc3339();
        let mut new_asset_ids: Vec<String> = Vec::new();
        let rollback_new_assets = |data_dir: &Path, game_id: &str, ids: &[String]| {
            for asset in ids {
                artwork::remove_asset(data_dir, game_id, asset);
            }
        };

        let mut poster_id = match &poster_plan {
            AssetPlan::Existing(asset) => asset.clone(),
            AssetPlan::Replace(_) => None,
        };
        if let AssetPlan::Replace(preview) = &poster_plan {
            match artwork::persist_asset(
                &self.data_dir,
                &game_id,
                ArtworkSlot::Poster,
                &preview.prepared,
            ) {
                Ok(asset) => {
                    new_asset_ids.push(asset.clone());
                    poster_id = Some(asset);
                }
                Err(failure) => {
                    rollback_new_assets(&self.data_dir, &game_id, &new_asset_ids);
                    return Err(failure);
                }
            }
        }
        let mut icon_id = match &icon_plan {
            AssetPlan::Existing(asset) => asset.clone(),
            AssetPlan::Replace(_) => None,
        };
        if let AssetPlan::Replace(preview) = &icon_plan {
            match artwork::persist_asset(
                &self.data_dir,
                &game_id,
                ArtworkSlot::Icon,
                &preview.prepared,
            ) {
                Ok(asset) => {
                    new_asset_ids.push(asset.clone());
                    icon_id = Some(asset);
                }
                Err(failure) => {
                    rollback_new_assets(&self.data_dir, &game_id, &new_asset_ids);
                    return Err(failure);
                }
            }
        }

        let clamp_focus = |value: f64| -> f64 {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        let poster_focus = PosterFocus {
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
            appearance: StoredAppearance {
                poster_id: poster_id.clone(),
                icon_id: icon_id.clone(),
                poster_focus,
            },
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
        let mut stale_assets = Vec::new();
        if old_appearance.poster_id != poster_id {
            if let Some(old) = old_appearance.poster_id {
                stale_assets.push(old);
            }
        }
        if old_appearance.icon_id != icon_id {
            if let Some(old) = old_appearance.icon_id {
                stale_assets.push(old);
            }
        }
        for stale in stale_assets {
            artwork::remove_asset(&self.data_dir, &game_id, &stale);
        }

        Ok(SaveGameResult {
            game: self.detail_from_stored(&stored_game),
        })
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
        if self.running.contains_key(&input.game_id) {
            return Err(error(
                "GAME_RUNNING",
                "游戏正在运行，退出后才能把登记移出列表",
                "WAIT_OR_EXIT",
            ));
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
        if self.running.contains_key(&stored.game_id) {
            return Err(error("GAME_RUNNING", "游戏已经在运行中", "WAIT_OR_EXIT"));
        }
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
        let mut command = Command::new(&program);
        if let Some(parent) = program.parent() {
            command.current_dir(parent);
        }
        let child = command.spawn().map_err(|_| {
            error(
                "LAUNCH_FAILED",
                "Windows 未能启动这个游戏程序，请确认文件完整且可以运行",
                "CHECK_PROGRAM",
            )
        })?;
        let pid = child.id();
        self.running
            .insert(stored.game_id.clone(), RunningProcess { child });
        let _request_id = input.request_id;
        Ok(LaunchGameResult {
            game_id: stored.game_id,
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
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use tempfile::TempDir;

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
        );
        assert_eq!(primary, PrimaryAction::StartNew);
        assert!(allowed.contains(&GameAction::StartNew));

        let (primary, allowed) = compute_policy(
            InstallState::Installed,
            ProcessState::Running,
            SaveState::Local,
            CloudState::Disconnected,
            false,
        );
        assert_eq!(primary, PrimaryAction::Running);
        assert_eq!(allowed, vec![GameAction::Running]);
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
}
