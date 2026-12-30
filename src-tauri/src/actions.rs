//! 动作编排：把 `jobs` 的不可变计划 / 受理幂等 / 任务日志与 `saves` 的本地文件操作连接起来。
//!
//! 真正执行的动作：`BACKUP`、`CLOUD_BACKUP`、`RESTORE`、`RESTORE_AND_LAUNCH`、
//! `CLEAR_LOCAL`、`UNDO_CLEAR`。
//!
//! * `BACKUP` 生成的是 `%LOCALAPPDATA%\GameHub\snapshots\{gameId}\{snapshotId}\` 下的
//!   **本地受管快照**（`save.zip` + `manifest.json`），不是云端备份，也不与网盘绑定混淆。
//! * `RESTORE` / `RESTORE_AND_LAUNCH` 从本地快照或已校验的云端缓存恢复；计划阶段先做差异预览并把
//!   staging 解包校验好，`startAction` 后仍由 `saves::restore` 再次校验并比较差异，目标在
//!   预览后发生变化会以 `RESTORE_PLAN_STALE` 拒绝且不写目标。
//! * `CLEAR_LOCAL` 复核预检指纹后用 `clear_scanned` 生成可撤销恢复包（`recovery/{gameId}/ghrec-*`），
//!   成功后把 `library.json` 中的 `saveState` 持久化为 `NEW_GAME`；`UNDO_CLEAR` 用
//!   `options.recoveryId` 恢复并把状态写回 `LOCAL`。
//! * `CLOUD_BACKUP` 冻结打包 -> 流式上传 save.zip + manifest.json -> 新连接完整回读校验
//!   （大小/SHA/清单）并逐文件隔离解包核对 -> 记录已验证云端快照。它**不会删除本地存档**，
//!   成功后 `saveState` 仍保持原样（LOCAL）、本地仍可启动，云端只是新增一份可恢复快照。
//!   失败、校验不符或结果未知时本地文件不动；结果未知的 PUT 只做只读复查，绝不重发。
//! * `OFFLOAD`（上传后删除本地）已彻底移除新执行路径：`planAction`/`acceptAction` 一律返回
//!   `OFFLOAD_REMOVED`，旧持久化计划/任务也不能继续执行；旧任务在 resume/直接执行时安全失败，
//!   不调用删除、不删除云端对象。`SaveState::Offloaded` 与旧云端快照的 list/restore 保留。
//! * `UNINSTALL` 仍返回明确的业务错误，不创建计划/任务、不删除文件、不调用卸载器。
//!
//! 后台线程只持有 `Arc<Mutex<AppService>>` 做短暂的状态写回，文件操作与任务日志都在锁外；
//! 每个副作用前先由 `jobs::JobStore::begin_step` 持久化意图，成功后写结果，落盘失败或
//! 回读失败绝不会把任务标成成功。

use crate::error::{ApiError, AppResult};
use crate::game_delete::{
    DeleteCandidate, DeleteMode, DeletePreview, DeleteScope, OfficialOutcome, ProgramPresence,
};
use crate::jobs::{
    self, AcceptResult, CreatePlanInput, JobAction, JobPlan, JobStore, StepOutcome, StepRecord,
    StepStatus, TaskLogView, TaskOutcome,
};
use crate::models::*;
#[cfg(test)]
use crate::saves::clear::clear_local;
use crate::saves::clear::{clear_scanned, undo_clear, ExclusiveOpenProbe, RecoveryToken};
use crate::saves::codes as save_codes;
use crate::saves::manifest::{
    parse_manifest, SnapshotFile, SnapshotManifest, ARCHIVE_FILE_NAME, MANIFEST_FILE_NAME,
};
use crate::saves::package::{
    create_snapshot, stage_package, verify_package, verify_staged, SnapshotMeta, StagedSnapshot,
};
use crate::saves::restore::{
    execute_restore, inspect_restore_journal, preview_restore, read_restore_journal,
    recover_restore, verify_restore_result, DirectoryStrategy, JournalRecord, RestoreAction,
    RestoreJournalState, RestorePlan, RestoreTarget,
};
use crate::saves::scan::{scan_roots, ScannedSave};
use crate::saves::util::{join_relative_path, sha256_bytes, SaveLimits};
use crate::AppService;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

pub const ERR_CLOUD_NOT_CONNECTED: &str = "CLOUD_NOT_CONNECTED";
pub const ERR_OFFLOAD_REMOVED: &str = "OFFLOAD_REMOVED";
pub const ERR_UNINSTALL_NOT_AUTHORIZED: &str = "UNINSTALL_NOT_AUTHORIZED";
pub const ERR_TASK_CANNOT_CANCEL: &str = "TASK_CANNOT_CANCEL";
pub const ERR_STATE_PERSIST_FAILED: &str = "SAVE_STATE_PERSIST_FAILED";
pub const ERR_LAUNCH_FAILED: &str = "LAUNCH_FAILED";
pub const ERR_SNAPSHOT_NOT_FOUND: &str = "SNAPSHOT_NOT_FOUND";
pub const ERR_SNAPSHOT_REQUIRED: &str = "SNAPSHOT_REQUIRED";
pub const ERR_RECOVERY_NOT_FOUND: &str = "RECOVERY_NOT_FOUND";
pub const ERR_RECOVERY_ALREADY_USED: &str = "RECOVERY_ALREADY_USED";
pub const ERR_RECOVERY_TARGET_CHANGED: &str = "RECOVERY_TARGET_CHANGED";
pub const ERR_RECOVERY_BUNDLE_CORRUPT: &str = "RECOVERY_BUNDLE_CORRUPT";
pub const ERR_RESTORE_PREVIEW_MISSING: &str = "RESTORE_PREVIEW_MISSING";
pub const ERR_RESTORE_PREVIEW_CHANGED: &str = "RESTORE_PREVIEW_CHANGED";

const KIND_BACKUP: &str = "BACKUP_SNAPSHOT";
const KIND_CLEAR: &str = "CLEAR_LOCAL_FILES";
const KIND_RESTORE: &str = "RESTORE_FILES";
const KIND_LAUNCH: &str = "LAUNCH_GAME";
const KIND_UNDO: &str = "UNDO_CLEAR_RESTORE";
const KIND_CLOUD_BACKUP_PACKAGE: &str = "CLOUD_BACKUP_PACKAGE";
const KIND_CLOUD_BACKUP_UPLOAD: &str = "CLOUD_BACKUP_UPLOAD";
const KIND_CLOUD_BACKUP_VERIFY: &str = "CLOUD_BACKUP_VERIFY";
const KIND_DELETE_FILES: &str = "DELETE_GAME_FILES";
const KIND_DELETE_UNINSTALL: &str = "DELETE_GAME_UNINSTALL";
const KIND_DELETE_FINALIZE: &str = "DELETE_GAME_FINALIZE";

const ACTION_SIDECAR: &str = "action.json";

// 契约类型 / 工具 / 只读查询：无副作用，可被任何子模块依赖
mod contract;
mod preview;
mod recovery;
mod snapshot;
mod util;

// 计划与执行骨架：plan 只做只读预检，worker 负责任务记账与线程入口
mod plan;
mod worker;

// 各动作的执行体：副作用只出现在这里
mod exec_backup;
mod exec_clear;
mod exec_cloud_backup;
mod exec_restore;
mod exec_undo;

// 重启后核对与删除
mod delete;
mod verify;

#[cfg(test)]
mod tests;

// 子模块对 crate 内保持与原单文件一致的可见面，外部调用路径（crate::actions::X）不变。
pub(crate) use contract::*;
pub(crate) use delete::*;
pub(crate) use exec_backup::*;
pub(crate) use exec_clear::*;
pub(crate) use exec_cloud_backup::*;
pub(crate) use exec_restore::*;
pub(crate) use exec_undo::*;
pub(crate) use preview::*;
pub(crate) use recovery::*;
pub(crate) use snapshot::*;
pub(crate) use util::*;
pub(crate) use verify::*;
pub(crate) use worker::*;
