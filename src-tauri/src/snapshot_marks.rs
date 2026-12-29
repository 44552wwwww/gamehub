//! Per-snapshot notes and "keep forever" marks. Kept in a separate sidecar so the
//! on-disk snapshot manifests remain compatible with older GameHub versions.
use crate::error::{ApiError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MARKS_FILE: &str = "snapshot-marks.json";
pub const MAX_NOTE_CHARS: usize = 120;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMark {
    pub game_id: String,
    pub snapshot_id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub keep: bool,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSnapshotMarkInput {
    pub game_id: String,
    pub snapshot_id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub keep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotMarkFile {
    #[serde(default = "schema")]
    schema_version: u32,
    #[serde(default)]
    marks: Vec<SnapshotMark>,
}

fn schema() -> u32 {
    1
}

fn marks_path(data_dir: &Path) -> PathBuf {
    data_dir.join("storage").join(MARKS_FILE)
}

fn read_file(data_dir: &Path) -> AppResult<SnapshotMarkFile> {
    let bytes = match fs::read(marks_path(data_dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotMarkFile {
                schema_version: schema(),
                marks: Vec::new(),
            });
        }
        Err(_) => {
            return Err(ApiError::new(
                "SNAPSHOT_MARK_IO",
                "无法读取存档备注，请检查文件权限后重试",
                "RETRY",
            ));
        }
    };
    serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::new(
            "SNAPSHOT_MARK_INVALID",
            "存档备注文件格式错误，未改动原文件",
            "RETRY",
        )
    })
}

fn write_file(data_dir: &Path, file: &SnapshotMarkFile) -> AppResult<()> {
    let path = marks_path(data_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|_| ApiError::new("SNAPSHOT_MARK_IO", "无法创建存档备注目录", "RETRY"))?;
    }
    let temp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|_| ApiError::new("SNAPSHOT_MARK_IO", "无法保存存档备注", "RETRY"))?;
    fs::write(&temp, bytes)
        .map_err(|_| ApiError::new("SNAPSHOT_MARK_IO", "无法保存存档备注", "RETRY"))?;
    fs::rename(&temp, &path)
        .map_err(|_| ApiError::new("SNAPSHOT_MARK_IO", "无法保存存档备注", "RETRY"))?;
    Ok(())
}

fn same_key(left: &SnapshotMark, right: &SnapshotMark) -> bool {
    left.game_id == right.game_id
        && left.snapshot_id == right.snapshot_id
        && left.binding_id == right.binding_id
}

fn validate_input(input: &SetSnapshotMarkInput) -> AppResult<()> {
    for (name, value) in [
        ("gameId", input.game_id.as_str()),
        ("snapshotId", input.snapshot_id.as_str()),
    ] {
        if value.trim().is_empty()
            || value.chars().count() > 256
            || value.contains('/')
            || value.contains('\\')
        {
            return Err(ApiError::new(
                "SNAPSHOT_MARK_INVALID",
                &format!("{name} 不合法，无法保存存档标记"),
                "REFRESH",
            ));
        }
    }
    if input.note.trim().chars().count() > MAX_NOTE_CHARS {
        return Err(ApiError::new(
            "SNAPSHOT_MARK_NOTE_TOO_LONG",
            &format!("备注最多 {MAX_NOTE_CHARS} 个字"),
            "EDIT_NOTE",
        ));
    }
    Ok(())
}

pub fn list(data_dir: &Path, game_id: &str) -> AppResult<Vec<SnapshotMark>> {
    if game_id.trim().is_empty() || game_id.chars().count() > 256 {
        return Err(ApiError::new(
            "SNAPSHOT_MARK_INVALID",
            "gameId 不合法，无法读取存档备注",
            "REFRESH",
        ));
    }
    Ok(read_file(data_dir)?
        .marks
        .into_iter()
        .filter(|mark| mark.game_id == game_id)
        .collect())
}

pub fn set(data_dir: &Path, input: SetSnapshotMarkInput) -> AppResult<SnapshotMark> {
    validate_input(&input)?;
    let mut file = read_file(data_dir)?;
    let updated = SnapshotMark {
        game_id: input.game_id.trim().to_owned(),
        snapshot_id: input.snapshot_id.trim().to_owned(),
        binding_id: input.binding_id.filter(|value| !value.trim().is_empty()),
        note: input.note.trim().to_owned(),
        keep: input.keep,
        updated_at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
    };
    let existing = file.marks.iter().position(|mark| same_key(mark, &updated));
    if updated.note.is_empty() && !updated.keep {
        if let Some(index) = existing {
            file.marks.remove(index);
        }
    } else if let Some(index) = existing {
        file.marks[index] = updated.clone();
    } else {
        file.marks.push(updated.clone());
    }
    write_file(data_dir, &file)?;
    Ok(updated)
}

/// Snapshot ids which the user explicitly marked "keep forever" for this game and
/// binding. A local mark (binding_id=None) never protects a cloud snapshot.
pub fn protected_snapshot_ids(
    data_dir: &Path,
    game_id: &str,
    binding_id: Option<&str>,
) -> HashSet<String> {
    read_file(data_dir)
        .map(|file| {
            file.marks
                .into_iter()
                .filter(|mark| {
                    mark.game_id == game_id && mark.keep && mark.binding_id.as_deref() == binding_id
                })
                .map(|mark| mark.snapshot_id)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("gamehub-marks-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn marks_persist_and_are_scoped_by_game_snapshot_and_binding() {
        let dir = temp_dir();
        let base = SetSnapshotMarkInput {
            game_id: "game-a".into(),
            snapshot_id: "snap-1".into(),
            binding_id: None,
            note: "  最终 Boss 前  ".into(),
            keep: false,
        };
        let saved = set(&dir, base.clone()).unwrap();
        assert_eq!(saved.note, "最终 Boss 前");
        assert!(protected_snapshot_ids(&dir, "game-a", None).is_empty());

        let cloud = SetSnapshotMarkInput {
            binding_id: Some("binding-a".into()),
            keep: true,
            note: "别自动清理".into(),
            ..base.clone()
        };
        set(&dir, cloud).unwrap();
        assert!(protected_snapshot_ids(&dir, "game-a", Some("binding-a")).contains("snap-1"));
        assert!(protected_snapshot_ids(&dir, "game-a", None).is_empty());
        assert!(protected_snapshot_ids(&dir, "game-a", Some("binding-b")).is_empty());

        let listed = list(&dir, "game-a").unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed
            .iter()
            .any(|mark| mark.binding_id.is_none() && mark.note == "最终 Boss 前"));
        assert!(list(&dir, "game-b").unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_note_and_keep_removes_the_mark_and_rejects_long_notes() {
        let dir = temp_dir();
        set(
            &dir,
            SetSnapshotMarkInput {
                game_id: "g".into(),
                snapshot_id: "s".into(),
                binding_id: None,
                note: "note".into(),
                keep: true,
            },
        )
        .unwrap();
        set(
            &dir,
            SetSnapshotMarkInput {
                game_id: "g".into(),
                snapshot_id: "s".into(),
                binding_id: None,
                note: " ".into(),
                keep: false,
            },
        )
        .unwrap();
        assert!(list(&dir, "g").unwrap().is_empty());
        let result = set(
            &dir,
            SetSnapshotMarkInput {
                game_id: "g".into(),
                snapshot_id: "s".into(),
                binding_id: None,
                note: "x".repeat(MAX_NOTE_CHARS + 1),
                keep: false,
            },
        );
        assert_eq!(result.unwrap_err().code, "SNAPSHOT_MARK_NOTE_TOO_LONG");
        let _ = fs::remove_dir_all(&dir);
    }
}
