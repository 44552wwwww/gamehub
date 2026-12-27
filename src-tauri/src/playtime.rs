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
    /// Last time GameHub actually observed the game process alive (or checked it while running).
    #[serde(default)]
    last_seen_at: Option<String>,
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
        record.last_seen_at = Some(now.to_rfc3339());
        self.save();
    }

    /// Heartbeat while the game is still observed running. If GameHub is closed/crashes
    /// before the game exits, finish() can end the session at this last known-alive point
    /// instead of billing the whole overnight/off period to the game.
    pub fn touch(&mut self, game_id: &str, now: DateTime<Local>) {
        let Some(record) = self.data.games.get_mut(game_id) else {
            return;
        };
        if record.session_started_at.is_some() {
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
            // If the last alive heartbeat is recent, the exit was observed in the current
            // polling session -> now is accurate. Otherwise GameHub was closed/suspended
            // while the game exited; never include the unobserved gap.
            let end = match last_seen {
                Some(seen) if (now - seen.with_timezone(&Local)).num_seconds() <= 15 => now,
                Some(seen) => seen.with_timezone(&Local),
                None => now,
            };
            let seconds = (end - start.with_timezone(&Local)).num_seconds().max(0) as u64;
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
