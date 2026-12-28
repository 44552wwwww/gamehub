//! Per-game exit-time cloud-backup preference and content fingerprint. Kept separate
//! from library.json so old libraries remain readable and settings survive edits.
use crate::error::AppResult;
use crate::models::{SaveRoot, StoredGame};
use crate::saves::scan::scan_roots;
use crate::saves::util::{sha256_bytes, SaveLimits};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const SETTINGS_FILE: &str = "auto-backup.json";
const BACKUP_SOURCE_FILE: &str = "backup-sources.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BackupSourceFile {
    #[serde(default)]
    snapshots: BTreeMap<String, String>,
}

pub fn tag_backup_source(data_dir: &Path, snapshot_id: &str, source: &str) {
    if snapshot_id.is_empty() {
        return;
    }
    let path = data_dir.join("storage").join(BACKUP_SOURCE_FILE);
    let mut file: BackupSourceFile = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    file.snapshots
        .insert(snapshot_id.to_owned(), source.to_owned());
    if file.snapshots.len() > 2000 {
        let keep: Vec<String> = file.snapshots.keys().rev().take(1000).cloned().collect();
        let mut next = BTreeMap::new();
        for key in keep.into_iter().rev() {
            if let Some(value) = file.snapshots.get(&key) {
                next.insert(key, value.clone());
            }
        }
        file.snapshots = next;
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&file) {
        let _ = fs::write(path, bytes);
    }
}

pub fn backup_sources(data_dir: &Path) -> BTreeMap<String, String> {
    let path = data_dir.join("storage").join(BACKUP_SOURCE_FILE);
    fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<BackupSourceFile>(&text).ok())
        .map(|file| file.snapshots)
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoBackupEntry {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_fingerprint: Option<String>,
    #[serde(default)]
    pub last_success_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AutoBackupFile {
    #[serde(default = "schema")]
    schema_version: u32,
    #[serde(default)]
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

fn read_file(data_dir: &Path) -> AutoBackupFile {
    fs::read_to_string(settings_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_file(data_dir: &Path, file: &AutoBackupFile) -> AppResult<()> {
    let path = settings_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(file).map_err(|_| {
        crate::error::ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY")
    })?;
    fs::write(&temp, bytes).map_err(|_| {
        crate::error::ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY")
    })?;
    fs::rename(&temp, &path).map_err(|_| {
        crate::error::ApiError::new("AUTO_BACKUP_SETTINGS", "自动备份设置无法保存", "RETRY")
    })?;
    Ok(())
}

pub fn get_setting(data_dir: &Path, game_id: &str) -> AutoBackupSettingView {
    let file = read_file(data_dir);
    let entry = file.games.get(game_id).cloned().unwrap_or_default();
    AutoBackupSettingView {
        enabled: entry.enabled,
        last_success_at: entry.last_success_at,
    }
}

pub fn set_enabled(
    data_dir: &Path,
    game_id: &str,
    enabled: bool,
) -> AppResult<AutoBackupSettingView> {
    let mut file = read_file(data_dir);
    let entry = file.games.entry(game_id.to_owned()).or_default();
    entry.enabled = enabled;
    let view = AutoBackupSettingView {
        enabled: entry.enabled,
        last_success_at: entry.last_success_at.clone(),
    };
    write_file(data_dir, &file)?;
    Ok(view)
}

pub fn mark_success(
    data_dir: &Path,
    game_id: &str,
    fingerprint: &str,
    snapshot_id: Option<&str>,
) -> AppResult<()> {
    let mut file = read_file(data_dir);
    let entry = file.games.entry(game_id.to_owned()).or_default();
    entry.last_fingerprint = Some(fingerprint.to_owned());
    entry.last_success_at =
        Some(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false));
    if let Some(snapshot_id) = snapshot_id {
        tag_backup_source(data_dir, snapshot_id, "auto");
    }
    write_file(data_dir, &file)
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
    let file = read_file(data_dir);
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
    let changed = entry.last_fingerprint.as_deref() != Some(fingerprint.as_str());
    Ok(AutoBackupState {
        enabled: true,
        last_success_at: entry.last_success_at,
        changed,
        fingerprint: Some(fingerprint),
    })
}

#[allow(dead_code)]
fn _schema_is_used(_: u32) {}
