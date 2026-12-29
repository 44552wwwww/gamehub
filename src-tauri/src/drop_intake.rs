//! Dropped-program intake and a deliberately bounded save-folder search.
//! Search results are suggestions only; callers must require an explicit user choice.
use crate::error::{ApiError, AppResult};
use crate::game_rules::SuggestedRoot;
use crate::path_policy::canonical_program;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DroppedProgram {
    pub program_path: String,
    pub name_hint: String,
}

fn invalid_drop(message: &str) -> ApiError {
    ApiError::new("DROP_PROGRAM_INVALID", message, "CHOOSE_PROGRAM")
}

#[cfg(windows)]
fn resolve_lnk(path: &Path) -> AppResult<PathBuf> {
    let script = "$ErrorActionPreference='Stop'; $s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:GAMEHUB_LNK_PATH); if(-not $s.TargetPath){ exit 2 }; [Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); [Console]::Out.Write($s.TargetPath)";
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("GAMEHUB_LNK_PATH", path.as_os_str())
        .output()
        .map_err(|_| invalid_drop("无法读取这个快捷方式，请改为拖入游戏 .exe"))?;
    if !output.status.success() {
        return Err(invalid_drop("无法解析快捷方式目标，请改为拖入游戏 .exe"));
    }
    let target = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if target.is_empty() {
        return Err(invalid_drop(
            "快捷方式没有有效的程序目标，请改为拖入游戏 .exe",
        ));
    }
    let target = PathBuf::from(target);
    if target
        .extension()
        .and_then(|value| value.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("exe"))
    {
        return Err(invalid_drop("快捷方式指向的不是 .exe 程序，无法添加为游戏"));
    }
    Ok(target)
}

#[cfg(not(windows))]
fn resolve_lnk(_path: &Path) -> AppResult<PathBuf> {
    Err(invalid_drop(
        "快捷方式解析仅支持 Windows，请改为拖入游戏 .exe",
    ))
}

pub fn resolve_dropped_program(raw_path: &str) -> AppResult<DroppedProgram> {
    let path = PathBuf::from(raw_path);
    if !path.is_file() {
        return Err(invalid_drop(
            "拖入的路径不是文件，请只拖入游戏 .exe 或 .lnk",
        ));
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let original_name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    if extension.eq_ignore_ascii_case("exe") {
        let canonical = canonical_program(&path)
            .map_err(|_| invalid_drop("无法使用这个程序文件，请检查路径是否存在"))?;
        return Ok(DroppedProgram {
            program_path: canonical.to_string_lossy().into_owned(),
            name_hint: original_name,
        });
    }
    if !extension.eq_ignore_ascii_case("lnk") {
        return Err(invalid_drop("只支持拖入单个 .exe 或 .lnk 文件"));
    }
    let target = resolve_lnk(&path)?;
    let canonical = canonical_program(&target)
        .map_err(|_| invalid_drop("快捷方式指向的程序不存在或无法使用"))?;
    let target_name = canonical
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .trim();
    Ok(DroppedProgram {
        program_path: canonical.to_string_lossy().into_owned(),
        name_hint: if original_name.is_empty() {
            target_name.to_owned()
        } else {
            original_name
        },
    })
}

fn normalized(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect()
}

fn name_tokens(value: &str) -> Vec<String> {
    value
        .split(|character: char| !character.is_alphanumeric())
        .map(normalized)
        .filter(|token| token.chars().count() >= 2)
        .collect()
}

fn collect_candidates(
    root: &Path,
    game_name: &str,
    depth_limit: u8,
    results: &mut Vec<PathBuf>,
    seen: &mut HashSet<String>,
) {
    let tokens = name_tokens(game_name);
    let whole = normalized(game_name);
    if whole.chars().count() < 2 && tokens.is_empty() {
        return;
    }
    let mut queue: VecDeque<(PathBuf, u8)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));
    let mut visited = 0usize;
    while let Some((directory, depth)) = queue.pop_front() {
        if visited > 4000 || results.len() >= 3 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 4000 || results.len() >= 3 {
                break;
            }
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            if !file_type.is_dir() || file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let candidate_name = normalized(name);
            let matches = (!whole.is_empty() && candidate_name.contains(&whole))
                || tokens
                    .iter()
                    .any(|token| token.chars().count() >= 3 && candidate_name.contains(token));
            if matches && path != root && !seen.contains(&path.to_string_lossy().to_lowercase()) {
                seen.insert(path.to_string_lossy().to_lowercase());
                results.push(path.clone());
                if results.len() >= 3 {
                    break;
                }
            }
            if depth < depth_limit {
                queue.push_back((path, depth + 1));
            }
        }
    }
}

/// Bounded search only under Documents, Saved Games, Roaming/Local AppData and up
/// to two ancestors of the game directory. Never scans a drive. Never auto-binds.
pub fn discover_save_candidates(program_path: &str, game_name: &str) -> Vec<SuggestedRoot> {
    let program = Path::new(program_path);
    let mut roots: Vec<(PathBuf, u8)> = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let home = PathBuf::from(home);
        roots.push((home.join("Documents"), 4));
        roots.push((home.join("Saved Games"), 4));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push((PathBuf::from(appdata), 3));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push((PathBuf::from(local), 3));
    }
    let mut ancestor = program.parent();
    for _ in 0..2 {
        if let Some(dir) = ancestor {
            if let Some(parent) = dir.parent() {
                roots.push((dir.to_path_buf(), 5));
                ancestor = Some(parent);
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for (root, depth) in roots {
        if root.is_dir() {
            collect_candidates(&root, game_name, depth, &mut results, &mut seen);
        }
        if results.len() >= 3 {
            break;
        }
    }
    results
        .into_iter()
        .take(3)
        .map(|path| SuggestedRoot {
            path: path.to_string_lossy().into_owned(),
            kind: crate::models::RootKind::Directory,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn name_search_is_bounded_and_caps_at_three() {
        let root = std::env::temp_dir().join(format!("gh-drop-test-{}", uuid::Uuid::new_v4()));
        for index in 0..5 {
            fs::create_dir_all(root.join(format!("My Great Game save {index}"))).unwrap();
        }
        fs::create_dir_all(root.join("Unrelated")).unwrap();
        let mut results = Vec::new();
        let mut seen = HashSet::new();
        collect_candidates(&root, "My Great Game", 2, &mut results, &mut seen);
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|path| path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("My Great Game")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_accepts_existing_exe_or_lnk_and_does_not_auto_select_ambiguous_candidates() {
        let root = std::env::temp_dir().join(format!("gh-drop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("a game save")).unwrap();
        fs::create_dir_all(root.join("another game save")).unwrap();
        let mut results = Vec::new();
        let mut seen = HashSet::new();
        collect_candidates(&root, "game", 2, &mut results, &mut seen);
        assert_eq!(results.len(), 2);
        // A missing / wrong-extension drop is rejected before the editor can open.
        assert!(resolve_dropped_program(&root.join("missing.exe").to_string_lossy()).is_err());
        assert!(resolve_dropped_program(&root.join("save.txt").to_string_lossy()).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
