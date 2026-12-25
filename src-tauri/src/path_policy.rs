use crate::error::{ApiError, AppResult};
use crate::models::RootKind;
use std::env;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

#[cfg(windows)]
fn has_reparse_attribute(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT: 符号链接、目录联接、挂载点等重解析点。
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn has_reparse_attribute(_metadata: &Metadata) -> bool {
    false
}

fn comparison_components(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// ancestor 等于 candidate 或为其上级目录（按组件比较，不把 `C:\saves2` 当成 `C:\saves` 的子目录）。
pub fn is_same_or_descendant(ancestor: &Path, candidate: &Path) -> bool {
    let a = comparison_components(ancestor);
    let b = comparison_components(candidate);
    !a.is_empty() && a.len() <= b.len() && a.iter().zip(b.iter()).all(|(left, right)| left == right)
}

pub fn paths_overlap(left: &Path, right: &Path) -> bool {
    is_same_or_descendant(left, right) || is_same_or_descendant(right, left)
}

fn canonical_for_compare(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn system_roots() -> Vec<PathBuf> {
    [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "SystemRoot",
        "windir",
    ]
    .into_iter()
    .filter_map(env_path)
    .collect()
}

fn app_data_roots() -> Vec<PathBuf> {
    ["APPDATA", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(env_path)
        .collect()
}

/// 禁止把整盘、系统目录、用户主目录、公共目录或 AppData 根目录本身登记成存档位置。
///
/// 允许用户主目录的普通子目录（例如 `Documents\MyGame\Saves`）与自己游戏的
/// `AppData\Local\MyGame\Saves`；但会拒绝对整个 AppData、Program Files、Windows
/// 或用户主目录的宽泛登记。GameHub 自身目录由服务层再单独拒绝。
pub fn is_forbidden_save_root(candidate: &Path) -> bool {
    let candidate = canonical_for_compare(candidate);
    if candidate.parent().is_none() {
        return true;
    }

    // 系统目录及其下任何位置。
    for protected in system_roots() {
        let protected = canonical_for_compare(&protected);
        if is_same_or_descendant(&protected, &candidate) {
            return true;
        }
        // 也不允许登记一个包含系统目录的宽泛上级目录。
        if is_same_or_descendant(&candidate, &protected) {
            return true;
        }
    }

    // AppData 根及其上级不允许；AppData 下具体游戏自己的子目录允许。
    for protected in app_data_roots() {
        let protected = canonical_for_compare(&protected);
        if protected == candidate || is_same_or_descendant(&candidate, &protected) {
            return true;
        }
    }

    // 用户主目录本身及主目录的宽泛上级不允许，普通子目录允许。
    if let Some(home) = env_path("USERPROFILE").or_else(|| env_path("HOME")) {
        let home = canonical_for_compare(&home);
        if is_same_or_descendant(&candidate, &home) {
            return true;
        }
        // 常见“用户文件夹根”不能作为游戏的专属存档目录。
        for name in ["Documents", "Desktop", "Downloads", "OneDrive", "Public"] {
            let common = canonical_for_compare(&home.join(name));
            if candidate == common || is_same_or_descendant(&candidate, &common) {
                return true;
            }
        }
    }

    // 公共目录及其下位置都不应被某个游戏独占登记。
    if let Some(public) = env_path("PUBLIC") {
        let public = canonical_for_compare(&public);
        if is_same_or_descendant(&public, &candidate) || is_same_or_descendant(&candidate, &public)
        {
            return true;
        }
    }

    false
}

/// 读取一个已存在路径并拒绝任何一级符号链接、目录联接或其他重解析点。
/// 返回便于展示和比较的规范绝对路径（去掉 Windows `\\?\` 前缀）。
pub fn canonical_existing_no_link(path: &Path) -> AppResult<PathBuf> {
    if !path.is_absolute() {
        return Err(ApiError::new(
            "INVALID_PATH",
            "必须选择本机的绝对路径",
            "CHOOSE_ANOTHER",
        ));
    }

    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let metadata = fs::symlink_metadata(ancestor).map_err(|_| {
            ApiError::new(
                "PATH_NOT_FOUND",
                "选择的位置不存在或当前无法读取",
                "CHOOSE_ANOTHER",
            )
        })?;
        if metadata.file_type().is_symlink() || has_reparse_attribute(&metadata) {
            return Err(ApiError::new(
                "PATH_LINK_NOT_ALLOWED",
                "该路径经过符号链接、目录联接或其他重解析点，不能作为受管位置",
                "CHOOSE_ANOTHER",
            ));
        }
    }

    dunce::canonicalize(path)
        .map_err(|_| ApiError::new("PATH_NOT_FOUND", "无法解析所选路径", "CHOOSE_ANOTHER"))
}

pub fn canonical_program(path: &Path) -> AppResult<PathBuf> {
    let canonical = canonical_existing_no_link(path).map_err(|error| {
        if error.code == "PATH_LINK_NOT_ALLOWED" {
            error
        } else {
            ApiError::new("INVALID_PROGRAM", "找不到所选的游戏程序", "CHOOSE_PROGRAM")
        }
    })?;
    let metadata = fs::metadata(&canonical).map_err(|_| {
        ApiError::new(
            "INVALID_PROGRAM",
            "无法读取所选的游戏程序",
            "CHOOSE_PROGRAM",
        )
    })?;
    let extension_ok = canonical
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("exe"));
    if !metadata.is_file() || !extension_ok {
        return Err(ApiError::new(
            "INVALID_PROGRAM",
            "游戏程序必须是本机普通 .exe 文件",
            "CHOOSE_PROGRAM",
        ));
    }
    Ok(canonical)
}

pub fn canonical_save_root(path: &Path, kind: RootKind) -> AppResult<PathBuf> {
    let canonical = canonical_existing_no_link(path).map_err(|error| {
        if error.code == "PATH_LINK_NOT_ALLOWED" {
            ApiError::new(
                "ROOT_LINK_NOT_ALLOWED",
                "存档位置不能经过符号链接、目录联接或其他重解析点",
                "CHOOSE_ANOTHER",
            )
        } else {
            ApiError::new(
                "ROOT_NOT_FOUND",
                "选择的存档位置不存在或无法读取",
                "CHOOSE_ANOTHER",
            )
        }
    })?;
    let metadata = fs::metadata(&canonical)
        .map_err(|_| ApiError::new("ROOT_NOT_FOUND", "无法读取所选的存档位置", "CHOOSE_ANOTHER"))?;
    let kind_matches = match kind {
        RootKind::Directory => metadata.is_dir(),
        RootKind::File => metadata.is_file(),
    };
    if !kind_matches {
        return Err(ApiError::new(
            "ROOT_KIND_MISMATCH",
            "所选位置类型与登记方式不一致，请重新选择目录或文件",
            "CHOOSE_ANOTHER",
        ));
    }
    if metadata.permissions().readonly() {
        return Err(ApiError::new(
            "ROOT_READ_ONLY",
            "所选位置是只读的，GameHub 不会把它登记成可写存档位置",
            "CHOOSE_ANOTHER",
        ));
    }
    if is_forbidden_save_root(&canonical) {
        return Err(ApiError::new(
            "ROOT_FORBIDDEN",
            "不能把整盘、系统目录、用户主目录、公共目录或 AppData 根目录登记为存档位置",
            "CHOOSE_ANOTHER",
        ));
    }
    Ok(canonical)
}

/// 游戏安装目录、exe 所在目录以及它们的任意上级目录都不能被当成专属存档目录。
pub fn is_mixed_install_directory(root: &Path, program: &Path) -> bool {
    is_same_or_descendant(root, program)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fake_exe(dir: &Path) -> PathBuf {
        let program = dir.join("Game.exe");
        fs::write(&program, b"MZ-test-only").unwrap();
        program
    }

    #[test]
    fn prefix_check_uses_path_components() {
        assert!(is_same_or_descendant(
            Path::new(r"D:\Saves"),
            Path::new(r"D:\Saves\Game")
        ));
        assert!(!is_same_or_descendant(
            Path::new(r"D:\Saves"),
            Path::new(r"D:\Saves2\Game")
        ));
        assert!(paths_overlap(
            Path::new(r"D:\Saves"),
            Path::new(r"D:\Saves\Game")
        ));
        assert!(!paths_overlap(
            Path::new(r"D:\Saves"),
            Path::new(r"D:\Other")
        ));
    }

    #[test]
    fn drive_root_and_user_home_are_forbidden() {
        assert!(is_forbidden_save_root(Path::new(r"C:\")));
        if let Some(home) = env_path("USERPROFILE") {
            assert!(is_forbidden_save_root(&home));
            assert!(is_forbidden_save_root(&home.join("Documents")));
        }
        if let Some(appdata) = env_path("LOCALAPPDATA") {
            assert!(is_forbidden_save_root(&appdata));
        }
    }

    #[test]
    fn program_must_be_existing_plain_exe() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_fake_exe(dir.path());
        assert!(canonical_program(&program).is_ok());
        let text = dir.path().join("Game.txt");
        fs::write(&text, b"not an exe").unwrap();
        assert_eq!(
            canonical_program(&text).unwrap_err().code,
            "INVALID_PROGRAM"
        );
        assert_eq!(
            canonical_program(&dir.path().join("missing.exe"))
                .unwrap_err()
                .code,
            "INVALID_PROGRAM"
        );
    }

    #[test]
    fn root_kind_and_readonly_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Saves");
        fs::create_dir(&folder).unwrap();
        assert!(canonical_save_root(&folder, RootKind::Directory).is_ok());
        assert_eq!(
            canonical_save_root(&folder, RootKind::File)
                .unwrap_err()
                .code,
            "ROOT_KIND_MISMATCH"
        );
        let file = folder.join("slot.dat");
        fs::write(&file, b"save").unwrap();
        assert!(canonical_save_root(&file, RootKind::File).is_ok());
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
        assert_eq!(
            canonical_save_root(&file, RootKind::File).unwrap_err().code,
            "ROOT_READ_ONLY"
        );
    }

    #[test]
    fn install_directory_is_rejected_as_mixed_save_directory() {
        let dir = tempfile::tempdir().unwrap();
        let game_dir = dir.path().join("Game");
        fs::create_dir(&game_dir).unwrap();
        let program = write_fake_exe(&game_dir);
        let root = canonical_save_root(&game_dir, RootKind::Directory).unwrap();
        let canonical_program = canonical_program(&program).unwrap();
        assert!(is_mixed_install_directory(&root, &canonical_program));
        let dedicated_dir = dir.path().join("DedicatedSaves");
        fs::create_dir(&dedicated_dir).unwrap();
        let dedicated = canonical_save_root(&dedicated_dir, RootKind::Directory).unwrap();
        assert!(!is_mixed_install_directory(&dedicated, &canonical_program));
    }
}
