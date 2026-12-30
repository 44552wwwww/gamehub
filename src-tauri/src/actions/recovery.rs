//! 可撤销清空恢复项（listRecoveryItems / UNDO_CLEAR）
//!
use super::*;

/// `saves::clear` 写出的 `recovery.json` 的只读镜像（不修改该文件）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryRecordOnDisk {
    #[serde(default)]
    pub(crate) token: String,
    #[serde(default)]
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) roots: Vec<RecoveryRootOnDisk>,
    #[serde(default)]
    pub(crate) files: Vec<SnapshotFile>,
    #[serde(default)]
    pub(crate) total_bytes: u64,
    #[serde(default)]
    pub(crate) undone_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryRootOnDisk {
    pub(crate) root_id: String,
    pub(crate) kind: RootKind,
    pub(crate) path: String,
}

/// 动作层写在恢复包里的侧车：把恢复令牌关联到任务，便于重启后核对。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryActionSidecar {
    pub(crate) task_id: String,
    pub(crate) game_id: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RecoveryBundleOnDisk {
    pub(crate) token: String,
    pub(crate) dir: PathBuf,
    pub(crate) record: RecoveryRecordOnDisk,
    pub(crate) sidecar: Option<RecoveryActionSidecar>,
}

pub(crate) fn read_recovery_record(bundle_dir: &Path) -> Option<RecoveryRecordOnDisk> {
    let token = bundle_dir.file_name()?.to_str()?.to_owned();
    let bytes = fs::read(bundle_dir.join("recovery.json")).ok()?;
    let record: RecoveryRecordOnDisk = serde_json::from_slice(&bytes).ok()?;
    if record.token != token || record.created_at.trim().is_empty() {
        return None;
    }
    Some(record)
}

pub(crate) fn read_recovery_sidecar(bundle_dir: &Path) -> Option<RecoveryActionSidecar> {
    let bytes = fs::read(bundle_dir.join(ACTION_SIDECAR)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn scan_recovery_bundles(root: &Path) -> Vec<RecoveryBundleOnDisk> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut bundles: Vec<RecoveryBundleOnDisk> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let dir = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?.to_owned();
            if !name.starts_with("ghrec-") {
                return None;
            }
            let record = read_recovery_record(&dir)?;
            let sidecar = read_recovery_sidecar(&dir);
            Some(RecoveryBundleOnDisk {
                token: name,
                dir,
                record,
                sidecar,
            })
        })
        .collect();
    bundles.sort_by(|left, right| {
        right
            .record
            .created_at
            .cmp(&left.record.created_at)
            .then_with(|| right.token.cmp(&left.token))
    });
    bundles
}

pub(crate) fn recovery_item(game_id: &str, bundle: &RecoveryBundleOnDisk) -> RecoveryItem {
    RecoveryItem {
        recovery_id: bundle.token.clone(),
        game_id: game_id.to_owned(),
        task_id: bundle
            .sidecar
            .as_ref()
            .map(|sidecar| sidecar.task_id.clone()),
        created_at: bundle.record.created_at.clone(),
        total_bytes: bundle.record.total_bytes,
        file_count: bundle.record.files.len(),
        status: if bundle.record.undone_at.is_some() {
            RecoveryStatus::Undone
        } else {
            RecoveryStatus::Available
        },
    }
}

pub(crate) fn find_recovery_bundle(
    data_dir: &Path,
    game_id: &str,
    token: &str,
) -> AppResult<RecoveryBundleOnDisk> {
    if !is_safe_segment(token) {
        return Err(api_error(
            ERR_RECOVERY_NOT_FOUND,
            "恢复标识格式无效",
            "CHECK_RECOVERY",
        ));
    }
    let root = recovery_dir(data_dir, game_id);
    let bundles = scan_recovery_bundles(&root);
    bundles
        .into_iter()
        .find(|b| b.token == token)
        .ok_or_else(|| {
            api_error(
                ERR_RECOVERY_NOT_FOUND,
                format!("没有找到恢复项 {token}（可能已被清理或不属于这款游戏）"),
                "LIST_RECOVERY",
            )
        })
}

pub(crate) fn recovery_already_used() -> ApiError {
    api_error(
        ERR_RECOVERY_ALREADY_USED,
        "这份清空恢复项已经撤销过，不能重复恢复；请重新选择",
        "LIST_RECOVERY",
    )
}

pub(crate) fn recovery_target_changed() -> ApiError {
    api_error(
        ERR_RECOVERY_TARGET_CHANGED,
        "这款游戏的存档位置登记已经变化，不能直接用旧的清空恢复项；请重新登记或重新核对",
        "CHECK_PATH",
    )
}

pub(crate) fn normalize_path_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// 恢复包记录的根必须与当前登记的根集完全一致，避免把旧位置的文件“撤”回未登记处。
pub(crate) fn recovery_roots_match(record: &RecoveryRecordOnDisk, roots: &[SaveRoot]) -> bool {
    let recorded: BTreeSet<(String, &'static str, String)> = record
        .roots
        .iter()
        .map(|root| {
            (
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path),
            )
        })
        .collect();
    let current: BTreeSet<(String, &'static str, String)> = roots
        .iter()
        .map(|root| {
            (
                root.root_id.to_lowercase(),
                kind_key(root.kind),
                normalize_path_key(&root.path),
            )
        })
        .collect();
    !recorded.is_empty() && recorded == current
}

pub(crate) fn recovery_bundle_corrupt(message: impl Into<String>) -> ApiError {
    api_error(ERR_RECOVERY_BUNDLE_CORRUPT, message, "KEEP_LOCAL")
}

/// 核对恢复包内每个备份文件仍在、大小与 SHA-256 与 `recovery.json` 一致。
pub(crate) fn verify_recovery_bundle_files(bundle: &RecoveryBundleOnDisk) -> AppResult<()> {
    let files_root = bundle.dir.join("files");
    for file in &bundle.record.files {
        if !crate::saves::util::is_valid_root_id(&file.root_id)
            || !crate::saves::util::is_safe_relative_path(&file.path)
        {
            return Err(recovery_bundle_corrupt("恢复包中的文件条目路径不合法"));
        }
        let backup = join_relative_path(&files_root.join(&file.root_id), &file.path);
        let metadata = fs::symlink_metadata(&backup).map_err(|_| {
            recovery_bundle_corrupt(format!("恢复包缺少备份文件 {}/{}", file.root_id, file.path))
        })?;
        if crate::saves::util::is_link_like(&metadata) || !metadata.is_file() {
            return Err(recovery_bundle_corrupt(format!(
                "恢复包里的备份不是普通文件 {}/{}",
                file.root_id, file.path
            )));
        }
        let (size, sha) = crate::saves::util::hash_file(&backup).map_err(|error| {
            recovery_bundle_corrupt(format!("无法读取恢复包备份: {}", error.message))
        })?;
        if size != file.size || sha != file.sha256 {
            return Err(recovery_bundle_corrupt(format!(
                "恢复包备份指纹与记录不一致 {}/{}",
                file.root_id, file.path
            )));
        }
    }
    Ok(())
}

pub(crate) fn write_recovery_sidecar(bundle_dir: &Path, task_id: &str, game_id: &str) -> std::io::Result<()> {
    let sidecar = RecoveryActionSidecar {
        task_id: task_id.to_owned(),
        game_id: game_id.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&sidecar)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    fs::write(bundle_dir.join(ACTION_SIDECAR), bytes)
}

pub(crate) fn has_available_recovery(data_dir: &Path, game_id: &str) -> bool {
    if !is_safe_segment(game_id) {
        return false;
    }
    scan_recovery_bundles(&recovery_dir(data_dir, game_id))
        .iter()
        .any(|bundle| bundle.record.undone_at.is_none() && !bundle.record.files.is_empty())
}
