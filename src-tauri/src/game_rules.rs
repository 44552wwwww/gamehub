//! Offline Windows game rule matching from a compact, bundled Ludusavi Manifest
//! dataset. Rules only suggest local values; the editor still performs the normal
//! server-side validation before saving a game.
use crate::models::RootKind;
use glob::{glob_with, MatchOptions};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const RULES_JSON: &str = include_str!("../resources/game-rules.json");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameRuleDatabase {
    games: Vec<GameRule>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameRule {
    name: String,
    #[serde(default)]
    steam_id: Option<u32>,
    #[serde(default)]
    install_dirs: Vec<String>,
    #[serde(default)]
    executables: Vec<String>,
    #[serde(default)]
    launch_paths: Vec<String>,
    #[serde(default)]
    save_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedRoot {
    pub path: String,
    pub kind: RootKind,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameRuleMatch {
    pub name: String,
    pub steam_id: Option<u32>,
    pub score: u32,
    pub install_dirs: Vec<String>,
    pub executables: Vec<String>,
    pub save_roots: Vec<SuggestedRoot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameRuleLookup {
    /// Only populated for a clear, high-confidence match.
    pub selected: Option<GameRuleMatch>,
    pub candidates: Vec<GameRuleMatch>,
}

fn database() -> &'static GameRuleDatabase {
    static DATABASE: OnceLock<GameRuleDatabase> = OnceLock::new();
    DATABASE.get_or_init(|| {
        serde_json::from_str(RULES_JSON).unwrap_or_else(|_| GameRuleDatabase { games: Vec::new() })
    })
}

fn lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

fn install_base(program_path: &Path, rule: &GameRule) -> Option<PathBuf> {
    let exe = lower(program_path.file_name()?.to_string_lossy().as_ref());
    if let Some(base) = program_path.ancestors().find(|ancestor| {
        ancestor
            .file_name()
            .map(|name| {
                let name = name.to_string_lossy();
                rule.install_dirs
                    .iter()
                    .any(|dir| dir.eq_ignore_ascii_case(&name))
            })
            .unwrap_or(false)
    }) {
        return Some(base.to_path_buf());
    }
    // From launch paths such as "<base>/bin/Win64/Game.exe" we know how many
    // directory levels to climb from the selected EXE.
    for relative in &rule.launch_paths {
        let parts: Vec<&str> = relative
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.last().map(|part| lower(part)) != Some(exe.clone()) {
            continue;
        }
        if let Some(base) = program_path.ancestors().nth(parts.len()) {
            return Some(base.to_path_buf());
        }
    }
    program_path.parent().map(Path::to_path_buf)
}

fn expand_variables(template: &str, base: &Path) -> Option<String> {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from)?;
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from)?;
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let documents = home.join("Documents");
    let expanded = template
        .replace("<base>", &base.to_string_lossy())
        .replace("<home>", &home.to_string_lossy())
        .replace("<winDocuments>", &documents.to_string_lossy())
        .replace("<winAppData>", &appdata.to_string_lossy())
        .replace("<winLocalAppData>", &local_appdata.to_string_lossy())
        .replace("<storeUserId>", "*");
    Some(expanded)
}

fn normalize_path(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn add_root(
    roots: &mut Vec<SuggestedRoot>,
    seen: &mut std::collections::HashSet<String>,
    path: &Path,
    kind: RootKind,
    base: &Path,
) {
    if path.as_os_str().is_empty() {
        return;
    }
    if let (Ok(base_canon), Ok(path_canon)) =
        (std::fs::canonicalize(base), std::fs::canonicalize(path))
    {
        if base_canon == path_canon {
            return;
        }
    }
    let path = normalize_path(path);
    let key = path.to_lowercase();
    if roots.len() >= 24 || !seen.insert(key) {
        return;
    }
    roots.push(SuggestedRoot { path, kind });
}

fn resolve_roots(rule: &GameRule, base: Option<&Path>) -> Vec<SuggestedRoot> {
    let Some(base) = base else {
        return Vec::new();
    };
    let options = MatchOptions {
        case_sensitive: false,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    let mut roots = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for template in rule.save_paths.iter().take(32) {
        let Some(pattern) = expand_variables(template, base) else {
            continue;
        };
        if pattern.contains('<') {
            continue;
        }
        let wildcard = pattern.contains('*') || pattern.contains('?') || pattern.contains('[');
        if !wildcard {
            let path = PathBuf::from(&pattern);
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    add_root(&mut roots, &mut seen, &path, RootKind::Directory, base)
                }
                Ok(meta) if meta.is_file() => {
                    add_root(&mut roots, &mut seen, &path, RootKind::File, base)
                }
                _ => {}
            }
            continue;
        }
        let Ok(paths) = glob_with(&pattern, options) else {
            continue;
        };
        for path in paths.flatten().take(80) {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                add_root(&mut roots, &mut seen, &path, RootKind::Directory, base);
            } else if meta.is_file() {
                if let Some(parent) = path.parent() {
                    add_root(&mut roots, &mut seen, parent, RootKind::Directory, base);
                }
            }
            if roots.len() >= 24 {
                break;
            }
        }
    }
    roots
}

/// Match the selected EXE against the bundled table. Exact exe + install-dir matches are
/// high confidence; ambiguous names stay as candidates for a manual pick.
pub fn lookup_game_rule(program_path: &str) -> GameRuleLookup {
    let path = Path::new(program_path);
    let Some(file_name) = path.file_name() else {
        return GameRuleLookup {
            selected: None,
            candidates: Vec::new(),
        };
    };
    let exe = lower(file_name.to_string_lossy().as_ref());
    let path_lower = lower(&program_path.replace('\\', "/"));
    let components: Vec<String> = path
        .components()
        .filter_map(|part| part.as_os_str().to_str().map(lower))
        .collect();
    let mut matches: Vec<(u32, &'static GameRule)> = Vec::new();
    for rule in &database().games {
        let exe_match = rule.executables.iter().any(|item| lower(item) == exe);
        let install_match = rule.install_dirs.iter().any(|dir| {
            let dir = lower(dir);
            components.iter().any(|part| part == &dir)
        });
        if !exe_match && !install_match {
            continue;
        }
        let mut score = 0u32;
        if exe_match {
            score += 40;
        }
        if install_match {
            score += 50;
        }
        let name = lower(&rule.name);
        if name.len() >= 4 && path_lower.contains(&name) {
            score += 20;
        }
        matches.push((score, rule));
    }
    matches.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.name.cmp(&right.1.name))
    });
    let mut candidates = Vec::new();
    for (score, rule) in matches.into_iter().take(8) {
        let base = install_base(path, rule);
        candidates.push(GameRuleMatch {
            name: rule.name.clone(),
            steam_id: rule.steam_id,
            score,
            install_dirs: rule.install_dirs.clone(),
            executables: rule.executables.iter().take(8).cloned().collect(),
            save_roots: resolve_roots(rule, base.as_deref()),
        });
    }
    let selected = candidates
        .first()
        .filter(|best| {
            best.score >= 90
                || (candidates.len() == 1 && best.score >= 40)
                || (best.score >= 40
                    && candidates
                        .get(1)
                        .map(|next| best.score >= next.score + 20)
                        .unwrap_or(true))
        })
        .cloned();
    GameRuleLookup {
        selected,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_black_myth_and_resolves_existing_save_directory() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("BlackMythWukong");
        let exe = base.join("b1.exe");
        let saves = base.join("b1/Saved/SaveGames/12345");
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(saves.join("slot.sav"), b"x").unwrap();
        let result = lookup_game_rule(&exe.to_string_lossy());
        let selected = result.selected.expect("high-confidence Black Myth match");
        assert_eq!(selected.name, "Black Myth: Wukong");
        assert_eq!(selected.steam_id, Some(2358720));
        assert!(selected.save_roots.iter().any(|root| {
            root.kind == RootKind::Directory && Path::new(&root.path).ends_with("12345")
        }));
    }

    #[test]
    fn generic_exe_name_alone_stays_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("Game.exe");
        std::fs::write(&exe, b"").unwrap();
        let result = lookup_game_rule(&exe.to_string_lossy());
        assert!(result.selected.is_none());
        assert!(!result.candidates.is_empty());
    }
}
