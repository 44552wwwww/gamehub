use crate::error::{ApiError, AppResult};
use crate::models::{LibraryFile, SCHEMA_VERSION};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn library_path(data_dir: &Path) -> PathBuf {
    data_dir.join("library.json")
}

pub fn backup_path(data_dir: &Path) -> PathBuf {
    data_dir.join("library.json.bak")
}

enum Candidate {
    Missing,
    Valid(LibraryFile),
    Corrupt,
    Unsupported(String),
}

fn newer_version_error(version: &str) -> ApiError {
    ApiError::new(
        "LIBRARY_NEWER_VERSION",
        format!("本地游戏库版本为 {version}，当前 GameHub 只能只读识别 1.0；不会降级覆盖"),
        "UPDATE_APP",
    )
}

fn read_candidate(path: &Path) -> Candidate {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Candidate::Missing,
        Err(_) => return Candidate::Corrupt,
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Candidate::Corrupt,
    };
    let version = match value.get("schemaVersion").and_then(Value::as_str) {
        Some(version) => version.to_owned(),
        None => return Candidate::Corrupt,
    };
    if version != SCHEMA_VERSION {
        return Candidate::Unsupported(version);
    }
    match serde_json::from_value::<LibraryFile>(value) {
        Ok(library) => Candidate::Valid(library),
        Err(_) => Candidate::Corrupt,
    }
}

fn neither_readable(primary_corrupt: bool, backup_corrupt: bool) -> ApiError {
    let detail = if primary_corrupt && backup_corrupt {
        "library.json 与上一份备份都无法读取"
    } else {
        "library.json 无法读取，且没有可用的上一份有效备份"
    };
    ApiError::new(
        "LIBRARY_CORRUPT",
        format!("{detail}。为避免清空已有游戏，GameHub 没有创建空库，也没有覆盖原文件"),
        "RESTORE_LIBRARY",
    )
}

/// 读取主库；损坏时尝试上一份有效备份；无法识别的新版本直接只读拒绝。
/// 主库与备份都不存在时返回内存空库，首次保存才会写入磁盘。
pub fn load_library(data_dir: &Path) -> AppResult<LibraryFile> {
    let primary = read_candidate(&library_path(data_dir));
    match primary {
        Candidate::Valid(library) => Ok(library),
        Candidate::Unsupported(version) => Err(newer_version_error(&version)),
        Candidate::Missing => match read_candidate(&backup_path(data_dir)) {
            Candidate::Valid(library) => Ok(library),
            Candidate::Missing => Ok(LibraryFile::empty()),
            Candidate::Unsupported(version) => Err(newer_version_error(&version)),
            Candidate::Corrupt => Err(neither_readable(false, true)),
        },
        Candidate::Corrupt => match read_candidate(&backup_path(data_dir)) {
            Candidate::Valid(library) => Ok(library),
            Candidate::Unsupported(version) => Err(newer_version_error(&version)),
            Candidate::Corrupt => Err(neither_readable(true, true)),
            Candidate::Missing => Err(neither_readable(true, false)),
        },
    }
}

pub fn save_library(data_dir: &Path, library: &LibraryFile) -> AppResult<()> {
    fs::create_dir_all(data_dir).map_err(|_| {
        ApiError::new(
            "LIBRARY_IO",
            "无法创建 GameHub 本地数据目录，请检查磁盘写权限",
            "RETRY_OR_CHECK_DISK",
        )
    })?;

    let primary_path = library_path(data_dir);
    let backup_path = backup_path(data_dir);

    // 发现未来版本时在任何写入之前拒绝。
    if let Candidate::Unsupported(version) = read_candidate(&primary_path) {
        return Err(newer_version_error(&version));
    }

    let serialized = serde_json::to_vec_pretty(library)
        .map_err(|_| ApiError::new("LIBRARY_IO", "无法序列化本地游戏库", "RETRY_OR_CHECK_DISK"))?;
    let temp_path = data_dir.join(format!("library.json.tmp-{}", uuid::Uuid::new_v4()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(&serialized)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(ApiError::new(
            "LIBRARY_IO",
            "写入本地游戏库临时文件失败，原库保持不变",
            "RETRY_OR_CHECK_DISK",
        ));
    }

    // 只把“当前主库有效”的版本轮换为备份；绝不拿损坏主库覆盖有效备份。
    if let Candidate::Valid(_) = read_candidate(&primary_path) {
        if backup_path.exists() {
            if fs::remove_file(&backup_path).is_err() {
                let _ = fs::remove_file(&temp_path);
                return Err(ApiError::new(
                    "LIBRARY_IO",
                    "无法轮换上一份游戏库备份，原库保持不变",
                    "RETRY_OR_CHECK_DISK",
                ));
            }
        }
        if fs::rename(&primary_path, &backup_path).is_err() {
            let _ = fs::remove_file(&temp_path);
            return Err(ApiError::new(
                "LIBRARY_IO",
                "无法保存上一份游戏库备份，原库保持不变",
                "RETRY_OR_CHECK_DISK",
            ));
        }
    }

    if fs::rename(&temp_path, &primary_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(ApiError::new(
            "LIBRARY_IO",
            "无法替换本地游戏库文件；上一份有效备份仍保留",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::StoredGame;
    use crate::models::{PosterFocus, SaveState, StoredAppearance};

    fn sample(name: &str) -> LibraryFile {
        LibraryFile {
            schema_version: SCHEMA_VERSION.to_owned(),
            next_sequence: 2,
            games: vec![StoredGame {
                game_id: "game-test".to_owned(),
                revision: 1,
                name: name.to_owned(),
                program_path: r"D:\Games\Demo\Demo.exe".to_owned(),
                roots: vec![],
                appearance: StoredAppearance {
                    poster_id: None,
                    icon_id: None,
                    poster_focus: PosterFocus::default(),
                    ..Default::default()
                },
                rules_version: 0,
                save_state: SaveState::NotConfigured,
                created_at: "2026-12-25T19:00:00+08:00".to_owned(),
                updated_at: "2026-12-25T19:00:00+08:00".to_owned(),
            }],
        }
    }

    #[test]
    fn missing_library_is_empty_without_writing_files() {
        let dir = tempfile::tempdir().unwrap();
        let library = load_library(dir.path()).unwrap();
        assert_eq!(library, LibraryFile::empty());
        assert!(!library_path(dir.path()).exists());
        assert!(!backup_path(dir.path()).exists());
    }

    #[test]
    fn roundtrip_and_previous_valid_backup() {
        let dir = tempfile::tempdir().unwrap();
        save_library(dir.path(), &sample("第一版")).unwrap();
        assert!(!backup_path(dir.path()).exists());
        assert_eq!(load_library(dir.path()).unwrap().games[0].name, "第一版");

        save_library(dir.path(), &sample("第二版")).unwrap();
        assert_eq!(load_library(dir.path()).unwrap().games[0].name, "第二版");
        assert_eq!(load_library(dir.path()).unwrap().schema_version, "1.0");
        let backup: LibraryFile =
            serde_json::from_slice(&fs::read(backup_path(dir.path())).unwrap()).unwrap();
        assert_eq!(backup.games[0].name, "第一版");
    }

    #[test]
    fn corrupt_primary_falls_back_to_valid_backup() {
        let dir = tempfile::tempdir().unwrap();
        save_library(dir.path(), &sample("v1")).unwrap();
        save_library(dir.path(), &sample("v2")).unwrap();
        fs::write(library_path(dir.path()), b"{ not json").unwrap();
        let loaded = load_library(dir.path()).unwrap();
        assert_eq!(loaded.games[0].name, "v1");
        // 载入回退值不代表覆盖主库；主库仍保持原样，等待用户决策。
        assert_eq!(
            fs::read(library_path(dir.path())).unwrap(),
            b"{ not json".to_vec()
        );
    }

    #[test]
    fn both_corrupt_is_explicit_error_never_empty_library() {
        let dir = tempfile::tempdir().unwrap();
        save_library(dir.path(), &sample("v1")).unwrap();
        save_library(dir.path(), &sample("v2")).unwrap();
        fs::write(library_path(dir.path()), b"broken").unwrap();
        fs::write(backup_path(dir.path()), b"also broken").unwrap();
        let error = load_library(dir.path()).unwrap_err();
        assert_eq!(error.code, "LIBRARY_CORRUPT");
        assert_eq!(error.next, "RESTORE_LIBRARY");
        assert_eq!(
            fs::read(library_path(dir.path())).unwrap(),
            b"broken".to_vec()
        );
    }

    #[test]
    fn newer_schema_is_read_only_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let original = br#"{"schemaVersion":"9.0","future":true}"#;
        fs::write(library_path(dir.path()), original).unwrap();
        assert_eq!(
            load_library(dir.path()).unwrap_err().code,
            "LIBRARY_NEWER_VERSION"
        );
        let error = save_library(dir.path(), &sample("不应写入")).unwrap_err();
        assert_eq!(error.code, "LIBRARY_NEWER_VERSION");
        assert_eq!(
            fs::read(library_path(dir.path())).unwrap(),
            original.to_vec()
        );
    }

    #[test]
    fn saving_over_corrupt_primary_keeps_existing_valid_backup() {
        let dir = tempfile::tempdir().unwrap();
        save_library(dir.path(), &sample("v1")).unwrap();
        save_library(dir.path(), &sample("v2")).unwrap();
        fs::write(library_path(dir.path()), b"corrupt").unwrap();
        // 载入 v1 后保存 v3：应写新主库，同时保留 v1 备份而不是用 corrupt 覆盖。
        let loaded = load_library(dir.path()).unwrap();
        let mut next = loaded;
        next.games[0].name = "v3".to_owned();
        save_library(dir.path(), &next).unwrap();
        assert_eq!(load_library(dir.path()).unwrap().games[0].name, "v3");
        let backup: LibraryFile =
            serde_json::from_slice(&fs::read(backup_path(dir.path())).unwrap()).unwrap();
        assert_eq!(backup.games[0].name, "v1");
    }

    #[test]
    fn schema_version_is_written_and_roundtrips_as_camel_case() {
        let dir = tempfile::tempdir().unwrap();
        save_library(dir.path(), &sample("雾谷纪行")).unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(library_path(dir.path())).unwrap()).unwrap();
        assert_eq!(value["schemaVersion"], "1.0");
        assert_eq!(value["games"][0]["programPath"], r"D:\Games\Demo\Demo.exe");
        assert_eq!(value["games"][0]["saveState"], "NOT_CONFIGURED");
    }
}
