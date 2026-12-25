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

#[derive(Default, Serialize, Deserialize)]
struct PlaytimeRecord {
    #[serde(default)]
    total_seconds: u64,
    #[serde(default)]
    last_played_at: Option<String>,
    /// Start of the current GameHub-launched session; lets a restart still close it later.
    #[serde(default)]
    session_started_at: Option<String>,
}

/// Local-only gameplay time. Kept separate from library.json so artwork/library edits never
/// reset stats, and written atomically next to library data (never inside game save folders).
pub struct PlaytimeStore {
    path: PathBuf,
    data: PlaytimeFile,
}

impl PlaytimeStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("playtime.json");
        let data = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    fn save(&self) {
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.data) {
            let _ = fs::write(&self.path, bytes);
        }
    }

    pub fn begin(&mut self, game_id: &str, now: DateTime<Local>) {
        let record = self.data.games.entry(game_id.to_owned()).or_default();
        if record.session_started_at.is_none() {
            record.session_started_at = Some(now.to_rfc3339());
        }
        self.save();
    }

    pub fn finish(&mut self, game_id: &str, now: DateTime<Local>) {
        let Some(record) = self.data.games.get_mut(game_id) else {
            return;
        };
        let Some(started) = record.session_started_at.take() else {
            return;
        };
        if let Ok(start) = DateTime::parse_from_rfc3339(&started) {
            let seconds = (now - start.with_timezone(&Local)).num_seconds().max(0) as u64;
            record.total_seconds = record.total_seconds.saturating_add(seconds);
            record.last_played_at = Some(now.to_rfc3339());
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
