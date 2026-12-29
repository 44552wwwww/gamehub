use crate::error::{ApiError, AppResult};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

pub(crate) const PROCESS_FILE_SCHEMA_VERSION: &str = "1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessObservation {
    Running,
    Exited,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessTermination {
    Terminated,
    AlreadyExited,
    IdentityMismatch,
    Denied,
    Uncertain,
}

/// A child handle owned for this session. Dropping it must not terminate the game.
pub(crate) trait ManagedChild: Send {
    fn try_wait(&mut self) -> io::Result<Option<()>>;
}

pub(crate) struct SpawnedProcess {
    pub pid: u32,
    pub created_at: Option<u64>,
    pub child: Box<dyn ManagedChild>,
}

/// Injectable boundary for process creation and identity checks.
pub(crate) trait ProcessService: Send {
    fn spawn(&mut self, program: &Path) -> io::Result<SpawnedProcess>;
    fn observe(&mut self, pid: u32, created_at: u64) -> ProcessObservation;
    fn terminate(&mut self, pid: u32, created_at: u64) -> ProcessTermination;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProcessRecord {
    pub game_id: String,
    pub pid: Option<u32>,
    pub created_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessFile {
    schema_version: String,
    processes: Vec<ProcessRecord>,
}

fn process_error(code: &str, message: &str, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

pub(crate) fn records_path(data_dir: &Path) -> PathBuf {
    data_dir.join("processes.json")
}

pub(crate) fn load_records(data_dir: &Path) -> AppResult<Vec<ProcessRecord>> {
    let bytes = match fs::read(records_path(data_dir)) {
        Ok(bytes) => bytes,
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(process_error(
                "PROCESS_TRACKING_UNAVAILABLE",
                "无法读取已保存的游戏运行状态；为避免重复启动，受保护操作已暂停",
                "CHECK_RUNNING_STATE",
            ))
        }
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        process_error(
            "PROCESS_TRACKING_INVALID",
            "已保存的游戏运行状态损坏；为避免重复启动，受保护操作已暂停",
            "CHECK_RUNNING_STATE",
        )
    })?;
    let version = value
        .get("schemaVersion")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            process_error(
                "PROCESS_TRACKING_INVALID",
                "已保存的游戏运行状态缺少版本信息",
                "CHECK_RUNNING_STATE",
            )
        })?;
    if version != PROCESS_FILE_SCHEMA_VERSION {
        return Err(process_error(
            "PROCESS_TRACKING_NEWER_VERSION",
            "游戏运行状态的版本高于当前 GameHub，未改动该文件",
            "UPDATE_APP",
        ));
    }
    let file: ProcessFile = serde_json::from_value(value).map_err(|_| {
        process_error(
            "PROCESS_TRACKING_INVALID",
            "已保存的游戏运行状态格式无效；未改动该文件",
            "CHECK_RUNNING_STATE",
        )
    })?;
    let mut seen = std::collections::HashSet::new();
    if file
        .processes
        .iter()
        .any(|record| record.game_id.is_empty() || !seen.insert(record.game_id.as_str()))
    {
        return Err(process_error(
            "PROCESS_TRACKING_INVALID",
            "已保存的游戏运行状态含有无效或重复的游戏标识",
            "CHECK_RUNNING_STATE",
        ));
    }
    Ok(file.processes)
}

pub(crate) fn save_records(data_dir: &Path, records: &[ProcessRecord]) -> AppResult<()> {
    fs::create_dir_all(data_dir).map_err(|_| {
        process_error(
            "PROCESS_TRACKING_IO",
            "无法创建游戏运行状态目录，请检查磁盘写权限",
            "RETRY_OR_CHECK_DISK",
        )
    })?;
    let serialized = serde_json::to_vec_pretty(&ProcessFile {
        schema_version: PROCESS_FILE_SCHEMA_VERSION.to_owned(),
        processes: records.to_vec(),
    })
    .map_err(|_| {
        process_error(
            "PROCESS_TRACKING_IO",
            "无法序列化游戏运行状态",
            "RETRY_OR_CHECK_DISK",
        )
    })?;
    let path = records_path(data_dir);
    let temp = data_dir.join(format!("processes.json.tmp-{}", uuid::Uuid::new_v4()));
    let written = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&serialized)?;
        file.flush()?;
        file.sync_all()
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(process_error(
            "PROCESS_TRACKING_IO",
            "无法保存游戏运行状态，请检查磁盘写权限",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(process_error(
            "PROCESS_TRACKING_IO",
            "无法替换游戏运行状态记录，请检查文件占用或磁盘写权限",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    Ok(())
}

struct SystemChild {
    child: Child,
}

impl ManagedChild for SystemChild {
    fn try_wait(&mut self) -> io::Result<Option<()>> {
        self.child.try_wait().map(|status| status.map(|_| ()))
    }
}

pub(crate) struct SystemProcessService;

impl SystemProcessService {
    fn spawn_command(&mut self, command: &mut Command) -> io::Result<SpawnedProcess> {
        let child = command.spawn()?;
        let pid = child.id();
        Ok(SpawnedProcess {
            pid,
            created_at: process_creation_time(pid),
            child: Box::new(SystemChild { child }),
        })
    }
}

impl ProcessService for SystemProcessService {
    fn spawn(&mut self, program: &Path) -> io::Result<SpawnedProcess> {
        let mut command = Command::new(program);
        if let Some(parent) = program.parent() {
            command.current_dir(parent);
        }
        self.spawn_command(&mut command)
    }

    #[cfg(windows)]
    fn observe(&mut self, pid: u32, created_at: u64) -> ProcessObservation {
        match lookup_process_creation_time(pid) {
            CreationLookup::Found(actual) if actual == created_at => ProcessObservation::Running,
            CreationLookup::Found(_) | CreationLookup::Exited | CreationLookup::NotFound => {
                ProcessObservation::Exited
            }
            CreationLookup::Uncertain => ProcessObservation::Uncertain,
        }
    }

    #[cfg(not(windows))]
    fn observe(&mut self, _pid: u32, _created_at: u64) -> ProcessObservation {
        ProcessObservation::Uncertain
    }

    #[cfg(windows)]
    fn terminate(&mut self, pid: u32, created_at: u64) -> ProcessTermination {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, ERROR_NOT_FOUND, FILETIME,
            WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, TerminateProcess, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        };

        // SAFETY: all handles are checked and closed; the same handle is used to
        // verify the creation time immediately before TerminateProcess so a reused
        // pid is never terminated.
        unsafe {
            let handle = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                let code = GetLastError();
                return if code == ERROR_INVALID_PARAMETER || code == ERROR_NOT_FOUND {
                    ProcessTermination::AlreadyExited
                } else {
                    ProcessTermination::Denied
                };
            }
            let wait = WaitForSingleObject(handle, 0);
            if wait == WAIT_OBJECT_0 {
                let _ = CloseHandle(handle);
                return ProcessTermination::AlreadyExited;
            }
            if wait == WAIT_FAILED || wait != WAIT_TIMEOUT {
                let _ = CloseHandle(handle);
                return ProcessTermination::Uncertain;
            }
            let mut creation = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut exit = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut kernel = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut user = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) == 0 {
                let _ = CloseHandle(handle);
                return ProcessTermination::Uncertain;
            }
            let actual =
                (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
            if actual != created_at {
                let _ = CloseHandle(handle);
                return ProcessTermination::IdentityMismatch;
            }
            if TerminateProcess(handle, 1) == 0 {
                let _ = CloseHandle(handle);
                return ProcessTermination::Denied;
            }
            let waited = WaitForSingleObject(handle, 3000);
            let _ = CloseHandle(handle);
            if waited == WAIT_OBJECT_0 {
                ProcessTermination::Terminated
            } else {
                ProcessTermination::Uncertain
            }
        }
    }

    #[cfg(not(windows))]
    fn terminate(&mut self, _pid: u32, _created_at: u64) -> ProcessTermination {
        ProcessTermination::Uncertain
    }
}

#[cfg(windows)]
enum CreationLookup {
    Found(u64),
    Exited,
    NotFound,
    Uncertain,
}

#[cfg(windows)]
fn lookup_process_creation_time(pid: u32) -> CreationLookup {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, ERROR_NOT_FOUND, FILETIME, WAIT_FAILED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    };

    // SAFETY: The handle is checked before use, all pointers refer to initialized local
    // FILETIME values, and the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            let code = GetLastError();
            return if code == ERROR_INVALID_PARAMETER || code == ERROR_NOT_FOUND {
                CreationLookup::NotFound
            } else {
                CreationLookup::Uncertain
            };
        }
        let wait = WaitForSingleObject(handle, 0);
        if wait == WAIT_OBJECT_0 {
            let _ = CloseHandle(handle);
            return CreationLookup::Exited;
        }
        if wait == WAIT_FAILED || wait != WAIT_TIMEOUT {
            let _ = CloseHandle(handle);
            return CreationLookup::Uncertain;
        }
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        if ok == 0 {
            return CreationLookup::Uncertain;
        }
        CreationLookup::Found(
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime),
        )
    }
}

#[cfg(windows)]
fn process_creation_time(pid: u32) -> Option<u64> {
    match lookup_process_creation_time(pid) {
        CreationLookup::Found(value) => Some(value),
        CreationLookup::Exited | CreationLookup::NotFound | CreationLookup::Uncertain => None,
    }
}

#[cfg(not(windows))]
fn process_creation_time(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_process_file_is_empty_and_records_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_records(dir.path()).unwrap().is_empty());
        let records = vec![
            ProcessRecord {
                game_id: "game-a".to_owned(),
                pid: None,
                created_at: None,
            },
            ProcessRecord {
                game_id: "game-b".to_owned(),
                pid: Some(4321),
                created_at: Some(123456789),
            },
        ];
        save_records(dir.path(), &records).unwrap();
        assert_eq!(load_records(dir.path()).unwrap(), records);
    }

    #[test]
    fn corrupt_or_future_process_state_is_not_treated_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = records_path(dir.path());
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(
            load_records(dir.path()).unwrap_err().code,
            "PROCESS_TRACKING_INVALID"
        );
        let future = br#"{"schemaVersion":"9.0","processes":[]}"#;
        fs::write(&path, future).unwrap();
        assert_eq!(
            load_records(dir.path()).unwrap_err().code,
            "PROCESS_TRACKING_NEWER_VERSION"
        );
        assert_eq!(fs::read(&path).unwrap(), future.to_vec());
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_identity_uses_creation_time_not_just_pid() {
        let pid = std::process::id();
        let created_at =
            process_creation_time(pid).expect("query creation time of current test process");
        assert_ne!(created_at, 0);
        let mut service = SystemProcessService;
        assert_eq!(
            service.observe(pid, created_at),
            ProcessObservation::Running
        );
        assert_eq!(
            service.observe(pid, created_at.wrapping_add(1)),
            ProcessObservation::Exited
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_spawn_captures_a_real_identity_until_the_helper_exits() {
        use std::time::{Duration, Instant};

        let mut service = SystemProcessService;
        let mut command = Command::new("cmd.exe");
        command.args(["/C", "ping.exe -n 3 127.0.0.1 > nul"]);
        let mut spawned = service
            .spawn_command(&mut command)
            .expect("spawn harmless built-in test helper");
        let created_at = spawned
            .created_at
            .expect("capture creation time after spawn");
        assert_eq!(
            service.observe(spawned.pid, created_at),
            ProcessObservation::Running
        );
        assert_eq!(
            service.observe(spawned.pid, created_at.wrapping_add(1)),
            ProcessObservation::Exited
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match spawned.child.try_wait() {
                Ok(Some(())) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(None) => panic!("test helper did not exit in time"),
                Err(failure) => panic!("could not wait for test helper: {failure}"),
            }
        }
        assert_eq!(
            service.observe(spawned.pid, created_at),
            ProcessObservation::Exited
        );
    }
}
