use crate::error::{ApiError, AppResult};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct PlaytimeFile {
    #[serde(default = "schema_version")]
    schema_version: u32,
    #[serde(default)]
    games: BTreeMap<String, PlaytimeRecord>,
}

fn schema_version() -> u32 {
    1
}

impl Default for PlaytimeFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            games: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaySession {
    started_at: String,
    ended_at: String,
}

pub type PlayHistory = BTreeMap<String, Vec<PlaySession>>;

#[derive(Default, Serialize, Deserialize)]
struct PlaytimeRecord {
    #[serde(default)]
    sessions: Vec<PlaySession>,
    #[serde(default)]
    total_seconds: u64,
    #[serde(default)]
    last_played_at: Option<String>,
    #[serde(default)]
    session_started_at: Option<String>,
    #[serde(default)]
    last_seen_at: Option<String>,
}

pub struct PlaytimeStore {
    path: PathBuf,
    data: PlaytimeFile,
    unreadable: bool,
    dirty: bool,
}

impl PlaytimeStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("playtime.json");
        let data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<PlaytimeFile>(&bytes)
                .ok()
                .filter(|file| file.schema_version == schema_version()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Some(PlaytimeFile::default())
            }
            Err(_) => None,
        };
        Self {
            path,
            unreadable: data.is_none(),
            data: data.unwrap_or_default(),
            dirty: false,
        }
    }

    fn save(&mut self) {
        if !self.unreadable {
            self.dirty = serde_json::to_vec(&self.data)
                .map_err(std::io::Error::from)
                .and_then(|bytes| crate::jobs::atomic_write(&self.path, &bytes))
                .is_err();
        }
    }

    pub fn history(&mut self, ids: &[String]) -> AppResult<PlayHistory> {
        if self.unreadable {
            return Err(ApiError::new(
                "PLAYTIME_READ",
                "游玩记录读取失败，原文件已保留，请检查后重新启动",
                "RESTART_APP",
            ));
        }
        if self.dirty {
            self.save();
            if self.dirty {
                return Err(ApiError::new(
                    "PLAYTIME_WRITE",
                    "游玩记录尚未保存，请检查磁盘后重试",
                    "RETRY",
                ));
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| {
                let record = self.data.games.get(id)?;
                Some((id.clone(), record.sessions.clone()))
            })
            .collect())
    }

    pub fn begin(&mut self, game_id: &str, now: DateTime<Local>) {
        let record = self.data.games.entry(game_id.to_owned()).or_default();
        if record.session_started_at.is_none() {
            record.session_started_at = Some(now.to_rfc3339());
        }
        record.last_seen_at = Some(now.to_rfc3339());
        self.save();
    }

    pub fn touch(&mut self, game_id: &str, now: DateTime<Local>) {
        let Some(record) = self.data.games.get_mut(game_id) else {
            return;
        };
        if record.session_started_at.is_some() {
            if record
                .last_seen_at
                .as_deref()
                .and_then(|seen| DateTime::parse_from_rfc3339(seen).ok())
                .is_some_and(|seen| {
                    (0..5).contains(&(now - seen.with_timezone(&Local)).num_seconds())
                })
            {
                return;
            }
            record.last_seen_at = Some(now.to_rfc3339());
            self.save();
        }
    }

    pub fn finish(&mut self, game_id: &str, now: DateTime<Local>) {
        let Some(record) = self.data.games.get_mut(game_id) else {
            return;
        };
        let Some(started) = record.session_started_at.take() else {
            return;
        };
        if let Ok(start) = DateTime::parse_from_rfc3339(&started) {
            let last_seen = record
                .last_seen_at
                .take()
                .and_then(|value| DateTime::parse_from_rfc3339(&value).ok());
            let end = match last_seen {
                Some(seen) if (now - seen.with_timezone(&Local)).num_seconds() <= 15 => now,
                Some(seen) => seen.with_timezone(&Local),
                None => start.with_timezone(&Local),
            };
            let seconds = (end - start.with_timezone(&Local)).num_seconds().max(0) as u64;
            if seconds > 0 {
                record.total_seconds = record.total_seconds.saturating_add(seconds);
                record.last_played_at = Some(end.to_rfc3339());
                record.sessions.push(PlaySession {
                    started_at: started,
                    ended_at: end.to_rfc3339(),
                });
            }
        }
        self.save();
    }

    pub fn summary(&self, game_id: &str) -> (u64, Option<String>) {
        self.data
            .games
            .get(game_id)
            .map(|record| (record.total_seconds, record.last_played_at.clone()))
            .unwrap_or((0, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn upgrades_totals_and_finishes_only_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("playtime.json"),
            br#"{"games":{"one":{"total_seconds":50}}}"#,
        )
        .unwrap();
        let mut store = PlaytimeStore::open(dir.path());
        let start = Local::now();
        let ids = [String::from("one")];
        assert!(store.history(&ids).unwrap()["one"].is_empty());
        store.begin("one", start);
        store.begin("one", start + Duration::seconds(3));
        store.touch("one", start + Duration::seconds(120));
        store.finish("one", start + Duration::seconds(121));
        store.finish("one", start + Duration::seconds(125));
        let mut reopened = PlaytimeStore::open(dir.path());
        assert_eq!(reopened.summary("one").0, 171);
        let history = reopened.history(&ids).unwrap();
        assert_eq!(history["one"].len(), 1);
        assert_eq!(history["one"][0].started_at, start.to_rfc3339());
        assert!(reopened.history(&[]).unwrap().is_empty());
    }

    #[test]
    fn restart_uses_last_observation_for_end_and_summary() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PlaytimeStore::open(dir.path());
        let start = Local::now();
        let seen = start + Duration::minutes(32);
        store.begin("one", start);
        store.touch("one", seen);
        let mut reopened = PlaytimeStore::open(dir.path());
        reopened.finish("one", seen + Duration::days(1));
        assert_eq!(reopened.summary("one"), (1920, Some(seen.to_rfc3339())));
        assert_eq!(
            reopened.history(&["one".into()]).unwrap()["one"][0].ended_at,
            seen.to_rfc3339()
        );
        reopened.begin("one", seen);
        reopened.finish("one", start);
        assert_eq!(reopened.summary("one").0, 1920);
        assert_eq!(reopened.history(&["one".into()]).unwrap()["one"].len(), 1);
    }

    #[test]
    fn failed_write_retries_without_replaying_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("playtime.json");
        let mut store = PlaytimeStore::open(dir.path());
        let ids = [String::from("one")];
        let start = Local::now();
        fs::create_dir(&path).unwrap();
        store.begin("one", start);
        store.finish("one", start + Duration::seconds(10));
        assert_eq!(store.history(&ids).unwrap_err().code, "PLAYTIME_WRITE");
        fs::remove_dir(path).unwrap();
        assert_eq!(store.history(&ids).unwrap()["one"].len(), 1);
        let mut reopened = PlaytimeStore::open(dir.path());
        assert_eq!(reopened.summary("one").0, 10);
        assert_eq!(reopened.history(&ids).unwrap()["one"].len(), 1);
    }

    #[test]
    fn invalid_history_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("playtime.json");
        fs::write(&path, b"{").unwrap();
        let mut store = PlaytimeStore::open(dir.path());
        store.begin("one", Local::now());
        assert!(store.history(&[]).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }
}
