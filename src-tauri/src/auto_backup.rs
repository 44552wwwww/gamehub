//! Per-game exit-time cloud-backup preference and content fingerprint. Kept separate
//! from library.json so old libraries remain readable and settings survive edits.
use crate::error::{ApiError, AppResult};
use crate::models::{SaveRoot, StoredGame};
use crate::saves::scan::scan_roots;
use crate::saves::util::{sha256_bytes, SaveLimits};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const SETTINGS_FILE: &str = "auto-backup.json";

// The receipt identifies the actual verified package and the destination account.
// Missing legacy receipts cannot prove that an upload is still present.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    binding_id: String,
    snapshot_id: String,
    manifest_sha256: String,
}

impl Receipt {
    fn matches(&self, snapshot: &crate::cloud::CloudSnapshotInfo) -> bool {
        self.binding_id == snapshot.binding_id
            && self.snapshot_id == snapshot.snapshot_id
            && self.manifest_sha256 == snapshot.manifest_sha256
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupEntry {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_fingerprint: Option<String>,
    #[serde(default)]
    last_upload: Option<Receipt>,
    #[serde(default)]
    automatic: Vec<Receipt>,
    #[serde(default)]
    pub last_success_at: Option<String>,
    #[serde(default)]
    pub last_local_snapshot_id: Option<String>,
    #[serde(default)]
    last_local_fingerprint: Option<String>,
    #[serde(default)]
    unbound_snapshot: Option<UnboundSnapshot>,
    #[serde(default)]
    pub last_local_backup_at: Option<String>,
    #[serde(default)]
    pub pending_uploads: Vec<PendingUpload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnboundSnapshot {
    snapshot_id: String,
    manifest_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingUpload {
    pub snapshot_id: String,
    pub binding_id: String,
    pub request_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingAutoUploadView {
    pub game_id: String,
    pub snapshot_id: String,
    pub binding_id: String,
    pub request_id: String,
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupQueueView {
    pub current_binding_id: Option<String>,
    pub pending: Vec<PendingAutoUploadView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupExitResult {
    pub enabled: bool,
    pub changed: bool,
    pub snapshot_id: Option<String>,
    pub pending: Option<PendingAutoUploadView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoBackupFile {
    #[serde(default = "schema")]
    schema_version: u32,
    games: BTreeMap<String, AutoBackupEntry>,
}

fn schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupState {
    pub enabled: bool,
    pub last_success_at: Option<String>,
    pub changed: bool,
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupSettingView {
    pub enabled: bool,
    pub last_success_at: Option<String>,
}

fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("storage").join(SETTINGS_FILE)
}

fn read_file(data_dir: &Path) -> AppResult<AutoBackupFile> {
    let bytes = match fs::read(settings_path(data_dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AutoBackupFile {
                schema_version: schema(),
                games: BTreeMap::new(),
            });
        }
        Err(_) => {
            return Err(ApiError::new(
                "AUTO_BACKUP_SETTINGS",
                "无法读取自动备份设置，请检查文件权限后重试",
                "RETRY",
            ));
        }
    };
    serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::new(
            "AUTO_BACKUP_SETTINGS",
            "自动备份设置文件格式错误，请检查 auto-backup.json 后重试",
            "RETRY",
        )
    })
}

fn write_file(data_dir: &Path, file: &AutoBackupFile) -> AppResult<()> {
    let path = settings_path(data_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| {
            ApiError::new("AUTO_BACKUP_SETTINGS", "无法创建自动备份设置目录", "RETRY")
        })?;
    }
    let temp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|_| ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY"))?;
    fs::write(&temp, bytes)
        .map_err(|_| ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY"))?;
    fs::rename(&temp, &path)
        .map_err(|_| ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY"))?;
    Ok(())
}

pub fn get_setting(data_dir: &Path, game_id: &str) -> AppResult<AutoBackupSettingView> {
    let file = read_file(data_dir)?;
    let entry = file.games.get(game_id).cloned().unwrap_or_default();
    Ok(AutoBackupSettingView {
        enabled: entry.enabled,
        last_success_at: entry.last_success_at,
    })
}

pub fn set_enabled(
    data_dir: &Path,
    game_id: &str,
    enabled: bool,
) -> AppResult<AutoBackupSettingView> {
    let mut file = read_file(data_dir)?;
    let entry = file.games.entry(game_id.to_owned()).or_default();
    entry.enabled = enabled;
    let view = AutoBackupSettingView {
        enabled: entry.enabled,
        last_success_at: entry.last_success_at.clone(),
    };
    write_file(data_dir, &file)?;
    Ok(view)
}

fn manifest_fingerprint(manifest: &crate::saves::SnapshotManifest) -> String {
    let mut lines = Vec::new();
    for root in &manifest.roots {
        let kind = match root.kind {
            crate::saves::ManifestRootKind::Directory => "directory",
            crate::saves::ManifestRootKind::File => "file",
        };
        lines.push(format!("root|{}|{kind}", root.root_id));
    }
    for file in &manifest.files {
        lines.push(format!(
            "file|{}|{}|{}|{}",
            file.root_id, file.path, file.size, file.sha256
        ));
    }
    lines.sort();
    sha256_bytes(lines.join("\n").as_bytes())
}

/// Only the worker which completed independent readback may create receipts.
pub fn record_upload(
    data_dir: &Path,
    manifest: &crate::saves::SnapshotManifest,
    snapshot: &crate::cloud::CloudSnapshotInfo,
    automatic: bool,
) -> AppResult<()> {
    let mut file = read_file(data_dir)?;
    let entry = file.games.entry(manifest.game_id.clone()).or_default();
    let receipt = Receipt {
        binding_id: snapshot.binding_id.clone(),
        snapshot_id: snapshot.snapshot_id.clone(),
        manifest_sha256: snapshot.manifest_sha256.clone(),
    };
    entry.last_fingerprint = Some(manifest_fingerprint(manifest));
    entry.last_upload = Some(receipt.clone());
    entry.pending_uploads.retain(|pending| {
        pending.binding_id != snapshot.binding_id || pending.snapshot_id != manifest.snapshot_id
    });
    if automatic {
        entry.last_success_at =
            Some(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false));
        if !entry.automatic.iter().any(|item| item.matches(snapshot)) {
            entry.automatic.push(receipt);
        }
    }
    write_file(data_dir, &file)
}

impl PendingUpload {
    fn new(snapshot_id: &str, binding_id: &str) -> Self {
        Self {
            snapshot_id: snapshot_id.to_owned(),
            binding_id: binding_id.to_owned(),
            request_id: format!("auto-backup-{}", uuid::Uuid::new_v4()),
            task_id: None,
        }
    }

    fn view(&self, game_id: &str) -> PendingAutoUploadView {
        PendingAutoUploadView {
            game_id: game_id.to_owned(),
            snapshot_id: self.snapshot_id.clone(),
            binding_id: self.binding_id.clone(),
            request_id: self.request_id.clone(),
            task_id: self.task_id.clone(),
        }
    }
}

pub fn list_pending_uploads(
    data_dir: &Path,
    verified_binding: Option<&str>,
    games: &[StoredGame],
) -> AppResult<Vec<PendingAutoUploadView>> {
    let mut file = read_file(data_dir)?;
    let mut pending = Vec::new();
    let mut changed = false;
    for (game_id, entry) in &mut file.games {
        if !entry.enabled || !games.iter().any(|game| game.game_id == game_id.as_str()) {
            continue;
        }
        if let (Some(binding), Some(source)) = (verified_binding, &entry.unbound_snapshot) {
            if entry.last_local_snapshot_id.as_ref() == Some(&source.snapshot_id)
                && crate::actions::read_snapshot_info(data_dir, game_id, &source.snapshot_id)
                    .is_some_and(|info| info.manifest_sha256 == source.manifest_sha256)
            {
                entry
                    .pending_uploads
                    .push(PendingUpload::new(&source.snapshot_id, binding));
                entry.unbound_snapshot = None;
                changed = true;
            }
        }
        pending.extend(entry.pending_uploads.iter().map(|item| item.view(game_id)));
    }
    if changed {
        write_file(data_dir, &file)?;
    }
    Ok(pending)
}

pub fn attach_pending_task(
    data_dir: &Path,
    game_id: &str,
    snapshot_id: &str,
    request_id: &str,
    task_id: &str,
) -> AppResult<()> {
    let mut file = read_file(data_dir)?;
    let Some(entry) = file.games.get_mut(game_id) else {
        return Err(ApiError::new(
            "AUTO_BACKUP_QUEUE_MISSING",
            "找不到自动备份待传记录",
            "REFRESH",
        ));
    };
    let Some(item) = entry
        .pending_uploads
        .iter_mut()
        .find(|item| item.snapshot_id == snapshot_id && item.request_id == request_id)
    else {
        return Err(ApiError::new(
            "AUTO_BACKUP_QUEUE_MISSING",
            "找不到对应的自动备份待传任务",
            "REFRESH",
        ));
    };
    item.task_id = Some(task_id.to_owned());
    write_file(data_dir, &file)
}

/// 绑定配置读取失败时仍保存本地快照，但不能把归属未知当作从未绑定。
pub fn create_exit_snapshot(
    data_dir: &Path,
    stored: &StoredGame,
    bindings: Option<&crate::cloud::StorageBindingsFile>,
) -> AppResult<AutoBackupExitResult> {
    let mut file = read_file(data_dir)?;
    let current = file.games.get(&stored.game_id).cloned().unwrap_or_default();
    if !current.enabled {
        return Ok(AutoBackupExitResult {
            enabled: false,
            changed: false,
            snapshot_id: None,
            pending: None,
        });
    }
    let fingerprint = fingerprint_roots(&stored.roots)?;
    let local_fingerprint = current
        .last_local_fingerprint
        .as_ref()
        .or(current.last_fingerprint.as_ref());
    if local_fingerprint == Some(&fingerprint)
        && current.last_local_snapshot_id.as_ref().is_some_and(|id| {
            crate::actions::read_snapshot_info(data_dir, &stored.game_id, id).is_some()
        })
    {
        return Ok(AutoBackupExitResult {
            enabled: true,
            changed: false,
            snapshot_id: current.last_local_snapshot_id.clone(),
            pending: None,
        });
    }
    let snapshot_id = format!("snap-auto-{}", uuid::Uuid::new_v4());
    let meta = crate::saves::SnapshotMeta {
        game_id: stored.game_id.clone(),
        game_name: stored.name.clone(),
        snapshot_id: snapshot_id.clone(),
        parent_id: None,
        created_at: Some(
            chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        ),
    };
    let output_dir = data_dir
        .join("snapshots")
        .join(&stored.game_id)
        .join(&snapshot_id);
    let limits = SaveLimits::default();
    let package = crate::saves::create_snapshot(&stored.roots, &meta, &output_dir, &limits)?;
    if let Err(error) = crate::saves::verify_package(
        &package.manifest_bytes,
        &package.archive_path,
        &package.manifest_sha256,
        &limits,
    ) {
        let _ = fs::remove_dir_all(&output_dir);
        return Err(error);
    }
    let actual_fingerprint = manifest_fingerprint(&package.manifest);
    let entry = file.games.entry(stored.game_id.clone()).or_default();
    entry.last_local_fingerprint = Some(actual_fingerprint);
    entry.last_local_snapshot_id = Some(snapshot_id.clone());
    entry.last_local_backup_at =
        Some(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false));
    entry.unbound_snapshot = bindings
        .filter(|file| file.active_binding_id.is_none())
        .map(|_| UnboundSnapshot {
            snapshot_id: snapshot_id.clone(),
            manifest_sha256: package.manifest_sha256,
        });
    let view = bindings
        .and_then(|file| file.active_binding_id.as_deref())
        .map(|binding| {
            let pending = PendingUpload::new(&snapshot_id, binding);
            let view = pending.view(&stored.game_id);
            entry.pending_uploads.push(pending);
            view
        });
    write_file(data_dir, &file)?;
    Ok(AutoBackupExitResult {
        enabled: true,
        changed: true,
        snapshot_id: Some(snapshot_id),
        pending: view,
    })
}

fn expired(
    entry: &AutoBackupEntry,
    current: &crate::cloud::CloudSnapshotInfo,
    snapshots: Vec<crate::cloud::CloudSnapshotInfo>,
    protected: &HashSet<String>,
) -> Vec<crate::cloud::CloudSnapshotInfo> {
    // The index is sorted by parsed timestamps, newest first. Do not clean if the
    // fresh upload is absent, the clock moved backwards or the binding changed.
    if !snapshots.first().is_some_and(|first| first == current) {
        return Vec::new();
    }
    snapshots
        .into_iter()
        .filter(|snapshot| {
            snapshot.game_id == current.game_id
                && snapshot.binding_id == current.binding_id
                && chrono::DateTime::parse_from_rfc3339(&snapshot.created_at).is_ok()
                && entry.automatic.iter().any(|item| item.matches(snapshot))
                && !protected.contains(&snapshot.snapshot_id)
        })
        .skip(10)
        .collect()
}

pub fn prune_verified_automatic(
    data_dir: &Path,
    current: &crate::cloud::CloudSnapshotInfo,
) -> AppResult<()> {
    let file = read_file(data_dir)?;
    let Some(entry) = file.games.get(&current.game_id) else {
        return Ok(());
    };
    let protected = crate::snapshot_marks::protected_snapshot_ids(
        data_dir,
        &current.game_id,
        Some(&current.binding_id),
    );
    let snapshots = crate::cloud::cached_cloud_snapshots(data_dir, &current.game_id, None);
    if expired(entry, current, snapshots, &protected).is_empty() {
        return Ok(());
    }
    // Old index entries may have been deleted on another device. Confirm that
    // ten newer automatic versions are still available before removing anything.
    let listed = crate::cloud::list_cloud_snapshots(
        data_dir,
        crate::cloud::ListCloudSnapshotsInput {
            game_id: current.game_id.clone(),
            binding_id: Some(current.binding_id.clone()),
        },
    )?;
    for snapshot in expired(entry, current, listed.snapshots, &protected) {
        crate::cloud::delete_verified_automatic(data_dir, &snapshot)?;
    }
    Ok(())
}

pub fn fingerprint_roots(roots: &[SaveRoot]) -> AppResult<String> {
    let scanned = scan_roots(roots, &SaveLimits::default())?;
    let mut lines: Vec<String> = Vec::new();
    for root in &scanned.roots {
        lines.push(format!(
            "root|{}|{}",
            root.root_id,
            match root.kind {
                crate::models::RootKind::Directory => "directory",
                crate::models::RootKind::File => "file",
            }
        ));
    }
    for file in &scanned.files {
        lines.push(format!(
            "file|{}|{}|{}|{}",
            file.root_id, file.path, file.size, file.sha256
        ));
    }
    lines.sort();
    Ok(sha256_bytes(lines.join("\n").as_bytes()))
}

pub fn evaluate(data_dir: &Path, stored: &StoredGame) -> AppResult<AutoBackupState> {
    let file = read_file(data_dir)?;
    let entry = file.games.get(&stored.game_id).cloned().unwrap_or_default();
    if !entry.enabled {
        return Ok(AutoBackupState {
            enabled: false,
            last_success_at: entry.last_success_at,
            changed: false,
            fingerprint: None,
        });
    }
    let fingerprint = fingerprint_roots(&stored.roots)?;
    let known = crate::cloud::cached_cloud_snapshots(data_dir, &stored.game_id, None);
    let changed = entry.last_fingerprint.as_deref() != Some(fingerprint.as_str())
        || !entry
            .last_upload
            .as_ref()
            .is_some_and(|receipt| known.first().is_some_and(|latest| receipt.matches(latest)));
    Ok(AutoBackupState {
        enabled: true,
        last_success_at: entry.last_success_at,
        changed,
        fingerprint: Some(fingerprint),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_game(data_dir: &Path) -> StoredGame {
        let saves = data_dir.join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot.dat"), b"first").unwrap();
        StoredGame {
            game_id: "game".into(),
            name: "测试游戏".into(),
            revision: 1,
            program_path: String::new(),
            roots: vec![SaveRoot {
                root_id: "root-1".into(),
                kind: crate::models::RootKind::Directory,
                path: saves.to_string_lossy().into_owned(),
            }],
            appearance: Default::default(),
            rules_version: 1,
            save_state: crate::models::SaveState::Local,
            created_at: "2026-12-29T00:00:00Z".into(),
            updated_at: "2026-12-29T00:00:00Z".into(),
        }
    }

    #[test]
    fn first_binding_claims_only_latest_unbound_snapshot_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let games = [sample_game(data)];
        let empty = crate::cloud::StorageBindingsFile::empty();
        set_enabled(data, "game", true).unwrap();
        let first = create_exit_snapshot(data, &games[0], Some(&empty)).unwrap();
        assert!(first.changed && first.pending.is_none());
        fs::write(data.join("saves/slot.dat"), b"second").unwrap();
        let latest = create_exit_snapshot(data, &games[0], Some(&empty)).unwrap();
        assert_ne!(first.snapshot_id, latest.snapshot_id);
        assert!(list_pending_uploads(data, None, &games).unwrap().is_empty());
        assert!(list_pending_uploads(data, Some("a"), &[]).unwrap().is_empty());
        set_enabled(data, "game", false).unwrap();
        assert!(list_pending_uploads(data, Some("a"), &games).unwrap().is_empty());
        set_enabled(data, "game", true).unwrap();
        let pending = list_pending_uploads(data, Some("b"), &games).unwrap();
        assert_eq!(pending.len(), 1);
        let snapshot_id = latest.snapshot_id.unwrap();
        assert_eq!(pending[0].snapshot_id, snapshot_id);
        assert_eq!(pending[0].binding_id, "b");
        assert_eq!(list_pending_uploads(data, Some("b"), &games).unwrap(), pending);
        assert_eq!(list_pending_uploads(data, Some("c"), &games).unwrap(), pending);
        assert!(!create_exit_snapshot(data, &games[0], Some(&empty)).unwrap().changed);
        assert_eq!(crate::actions::list_snapshots_for(data, "game").len(), 2);

        let path = data.join("snapshots/game").join(&snapshot_id);
        let bytes = fs::read(path.join("manifest.json")).unwrap();
        let manifest = crate::saves::parse_manifest(&bytes, &SaveLimits::default()).unwrap();
        let snapshot = crate::cloud::CloudSnapshotInfo {
            game_id: manifest.game_id.clone(),
            game_name: manifest.game_name.clone(),
            snapshot_id,
            parent_id: None,
            created_at: manifest.created_at.clone(),
            binding_id: "b".into(),
            file_count: manifest.file_count(),
            total_bytes: manifest.total_bytes().unwrap(),
            archive_size: manifest.archive.size,
            manifest_sha256: sha256_bytes(&bytes),
            archive_sha256: manifest.archive.sha256.clone(),
            source: crate::cloud::CloudSnapshotSource::Cloud,
        };
        record_upload(data, &manifest, &snapshot, true).unwrap();
        assert!(get_setting(data, "game").unwrap().last_success_at.is_some());
        assert!(list_pending_uploads(data, Some("c"), &games).unwrap().is_empty());
    }

    #[test]
    fn unbound_claim_rejects_missing_or_changed_package_and_unknown_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let games = [sample_game(data)];
        set_enabled(data, "game", true).unwrap();
        let unknown = create_exit_snapshot(data, &games[0], None).unwrap();
        assert!(unknown.changed && unknown.pending.is_none());
        assert!(list_pending_uploads(data, Some("a"), &games).unwrap().is_empty());
        fs::write(data.join("saves/slot.dat"), b"second").unwrap();
        let empty = crate::cloud::StorageBindingsFile::empty();
        let latest = create_exit_snapshot(data, &games[0], Some(&empty)).unwrap();
        let path = data.join("snapshots/game").join(latest.snapshot_id.unwrap());
        let manifest = path.join("manifest.json");
        let bytes = fs::read(&manifest).unwrap();
        fs::write(&manifest, [bytes.as_slice(), b" "].concat()).unwrap();
        assert!(list_pending_uploads(data, Some("a"), &games).unwrap().is_empty());
        fs::write(&manifest, bytes).unwrap();
        fs::remove_file(path.join("save.zip")).unwrap();
        assert!(list_pending_uploads(data, Some("a"), &games).unwrap().is_empty());
        assert!(create_exit_snapshot(data, &games[0], Some(&empty)).unwrap().changed);
        assert_eq!(list_pending_uploads(data, Some("a"), &games).unwrap().len(), 1);
    }

    #[test]
    fn retain_ten_and_ignore_unverified_or_foreign_versions() {
        let mut entry = AutoBackupEntry::default();
        let mut snapshots = Vec::new();
        for n in (1..=14).rev() {
            let snapshot = crate::cloud::CloudSnapshotInfo {
                game_id: "game".into(),
                game_name: "demo".into(),
                snapshot_id: format!("id-{n}"),
                parent_id: None,
                created_at: format!("2026-12-{n:02}T12:00:00Z"),
                binding_id: "account".into(),
                file_count: 1,
                total_bytes: 1,
                archive_size: 1,
                manifest_sha256: format!("digest-{n}"),
                archive_sha256: "data".into(),
                source: crate::cloud::CloudSnapshotSource::Cloud,
            };
            if n != 2 {
                entry.automatic.push(Receipt {
                    snapshot_id: snapshot.snapshot_id.clone(),
                    binding_id: if n == 3 {
                        "other".into()
                    } else {
                        snapshot.binding_id.clone()
                    },
                    manifest_sha256: if n == 4 {
                        "different".into()
                    } else {
                        snapshot.manifest_sha256.clone()
                    },
                });
            }
            snapshots.push(snapshot);
        }
        assert_eq!(
            expired(&entry, &snapshots[0], snapshots.clone(), &HashSet::new()),
            vec![snapshots[13].clone()]
        );
        assert!(expired(&entry, &snapshots[1], snapshots.clone(), &HashSet::new()).is_empty());
        assert!(expired(
            &entry,
            &snapshots[0],
            snapshots[..13].to_vec(),
            &HashSet::new()
        )
        .is_empty());
    }

    #[test]
    fn protected_snapshots_do_not_count_or_get_deleted() {
        let mut entry = AutoBackupEntry::default();
        let mut snapshots = Vec::new();
        for n in (1..=14).rev() {
            let snapshot = crate::cloud::CloudSnapshotInfo {
                game_id: "game".into(),
                game_name: "demo".into(),
                snapshot_id: format!("id-{n}"),
                parent_id: None,
                created_at: format!("2026-12-{n:02}T12:00:00Z"),
                binding_id: "account".into(),
                file_count: 1,
                total_bytes: 1,
                archive_size: 1,
                manifest_sha256: format!("digest-{n}"),
                archive_sha256: "data".into(),
                source: crate::cloud::CloudSnapshotSource::Cloud,
            };
            entry.automatic.push(Receipt {
                snapshot_id: snapshot.snapshot_id.clone(),
                binding_id: snapshot.binding_id.clone(),
                manifest_sha256: snapshot.manifest_sha256.clone(),
            });
            snapshots.push(snapshot);
        }
        // Old snapshots are id-14..id-1. Protecting id-14 and id-1 means the ten
        // unmarked versions are id-13..id-4; id-3 and id-2 remain candidates.
        let protected: HashSet<String> = ["id-14".to_owned(), "id-1".to_owned()]
            .into_iter()
            .collect();
        let expired = expired(&entry, &snapshots[0], snapshots.clone(), &protected);
        assert_eq!(
            expired
                .iter()
                .map(|item| item.snapshot_id.as_str())
                .collect::<Vec<_>>(),
            vec!["id-3", "id-2"]
        );
        assert!(!expired
            .iter()
            .any(|item| protected.contains(&item.snapshot_id)));
    }

    #[test]
    fn pending_queue_survives_restart_and_attach_is_targeted() {
        let dir = tempfile::tempdir().unwrap();
        let games = [sample_game(dir.path())];
        let mut file = AutoBackupFile {
            schema_version: schema(),
            games: BTreeMap::new(),
        };
        let mut entry = AutoBackupEntry::default();
        entry.enabled = true;
        entry.pending_uploads = vec![
            PendingUpload {
                snapshot_id: "snap-1".into(),
                binding_id: "account-a".into(),
                request_id: "req-a".into(),
                task_id: None,
            },
            PendingUpload {
                snapshot_id: "snap-2".into(),
                binding_id: "account-b".into(),
                request_id: "req-b".into(),
                task_id: None,
            },
        ];
        file.games.insert("game".into(), entry);
        write_file(dir.path(), &file).unwrap();

        let pending = list_pending_uploads(dir.path(), Some("account-a"), &games).unwrap();
        assert_eq!(pending.len(), 2);
        attach_pending_task(dir.path(), "game", "snap-1", "req-a", "task-1").unwrap();
        let pending = list_pending_uploads(dir.path(), Some("account-a"), &games).unwrap();
        assert_eq!(pending[0].task_id.as_deref(), Some("task-1"));
        assert_eq!(pending[1].task_id, None);
        // A stale/mismatched binding's pending item stays persisted; only the
        // matching game/snapshot/request can be attached.
        assert!(attach_pending_task(dir.path(), "game", "snap-2", "req-wrong", "task-x").is_err());
        let reloaded = read_file(dir.path()).unwrap();
        assert_eq!(reloaded.games["game"].pending_uploads.len(), 2);
    }
}
