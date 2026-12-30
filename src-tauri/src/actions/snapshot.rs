//! 本地快照（listSnapshots / BACKUP 产物）
//!
use super::*;

/// 只做结构检查（清单可解析、字段完整、归档存在且大小相符）；完整 SHA-256 回读在校验
/// 快照与生成恢复计划时执行，避免 `listSnapshots` 对大快照每次全量哈希。
pub(crate) fn read_snapshot_info(
    data_dir: &Path,
    game_id: &str,
    snapshot_id: &str,
) -> Option<SnapshotInfo> {
    if !is_safe_segment(game_id) || !is_safe_segment(snapshot_id) {
        return None;
    }
    let dir = snapshot_dir(data_dir, game_id, snapshot_id);
    let manifest_path = dir.join(MANIFEST_FILE_NAME);
    let metadata = fs::symlink_metadata(&manifest_path).ok()?;
    if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
        return None;
    }
    let bytes = fs::read(&manifest_path).ok()?;
    let limits = SaveLimits::default();
    let manifest = parse_manifest(&bytes, &limits).ok()?;
    if manifest.game_id != game_id || manifest.snapshot_id != snapshot_id {
        return None;
    }
    if manifest.archive.path != ARCHIVE_FILE_NAME {
        return None;
    }
    let archive = dir.join(ARCHIVE_FILE_NAME);
    let archive_meta = fs::symlink_metadata(&archive).ok()?;
    if !archive_meta.is_file() || archive_meta.len() != manifest.archive.size {
        return None;
    }
    Some(SnapshotInfo {
        snapshot_id: manifest.snapshot_id.clone(),
        game_id: manifest.game_id.clone(),
        game_name: manifest.game_name.clone(),
        created_at: manifest.created_at.clone(),
        parent_id: manifest.parent_id.clone(),
        file_count: manifest.file_count(),
        total_bytes: manifest.total_bytes().unwrap_or(0),
        manifest_sha256: sha256_bytes(&bytes),
        archive_sha256: manifest.archive.sha256.clone(),
        source: "LOCAL".to_owned(),
    })
}

pub(crate) fn verify_local_snapshot(
    data_dir: &Path,
    game_id: &str,
    snapshot_id: &str,
) -> AppResult<SnapshotInfo> {
    let info = read_snapshot_info(data_dir, game_id, snapshot_id).ok_or_else(|| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("本地受管快照 {snapshot_id} 不存在或不完整；本地快照不是云端备份"),
            "REPLAN",
        )
    })?;
    let dir = snapshot_dir(data_dir, game_id, snapshot_id);
    let manifest_bytes = fs::read(dir.join(MANIFEST_FILE_NAME)).map_err(|error| {
        api_error(
            ERR_SNAPSHOT_NOT_FOUND,
            format!("无法读取本地快照 {snapshot_id} 的清单: {error}"),
            "REPLAN",
        )
    })?;
    let limits = SaveLimits::default();
    let verified = verify_package(
        &manifest_bytes,
        &dir.join(ARCHIVE_FILE_NAME),
        &info.manifest_sha256,
        &limits,
    )?;
    if verified.archive_sha256 != info.archive_sha256
        || verified.file_count != info.file_count
        || verified.total_bytes != info.total_bytes
    {
        return Err(api_error(
            "SNAPSHOT_INVALID",
            format!("本地快照 {snapshot_id} 的清单与归档校验结果不一致"),
            "REPLAN",
        ));
    }
    Ok(info)
}

/// 列出某游戏本地受管快照（按创建时间倒序）。`bindingId` 当前被忽略：没有可信网盘连接，
/// 这里绝不返回云端快照。
pub fn list_snapshots_for(data_dir: &Path, game_id: &str) -> Vec<SnapshotInfo> {
    if !is_safe_segment(game_id) {
        return Vec::new();
    }
    let root = snapshots_root(data_dir).join(game_id);
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut snapshots: Vec<SnapshotInfo> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            read_snapshot_info(data_dir, game_id, name)
        })
        .collect();
    snapshots.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.snapshot_id.cmp(&left.snapshot_id))
    });
    snapshots
}

pub(crate) fn has_local_snapshots(data_dir: &Path, game_id: &str) -> bool {
    if !is_safe_segment(game_id) {
        return false;
    }
    let root = snapshots_root(data_dir).join(game_id);
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && entry.path().join(MANIFEST_FILE_NAME).is_file()
    })
}
