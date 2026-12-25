//! 存档安全引擎：本地扫描 / 快照打包 / 校验解包 / 恢复事务 / 清空撤销 / 验证后释放。
//!
//! 模块只接受调用方显式传入的本地根目录和文件；引擎本身不联网、不启动游戏进程、
//! 不访问任何硬编码的用户目录。测试全部在 `tempfile` 夹具上执行。
//!
//! 公开入口按任务拆在四个子模块：
//!
//! - [`scan`]：从 [`crate::models::SaveRoot`] 扫描普通文件（不跟随符号链接/重解析点）。
//! - [`manifest`]：快照清单结构与 SHA-256 校验（`manifest_sha256` / `parse_manifest`）。
//! - [`package`]：`create_snapshot`、`verify_package`、`stage_package`、`verify_staged`。
//! - [`restore`]：`preview_restore`、`execute_restore*`、`recover_restore*`（WAL 日志与逆序回滚）。
//! - [`clear`]：`clear_local`、`undo_clear`、`remove_local_after_verified` 三个独立入口。
//!
//! 集成约定：
//!
//! * 所有业务失败都是 [`crate::error::ApiError`]，`code` 见 [`codes`]；`next` 只作为界面提示，
//!   服务层可再按 `code` 映射。
//! * 引擎不会启动进程。`restore::execute_restore*` 的 `Ok(RestoreOutcome)` 仅代表“文件恢复完成”；
//!   是否启动游戏由服务层在取得该结果后单独决定并单独记录结果。
//! * 根路径映射（换机后 `rootId -> 新目标目录/文件`）由调用方以 [`restore::RestoreTarget`] 传入；
//!   清单里没有任何原设备绝对路径。

pub mod clear;
pub mod manifest;
pub mod package;
pub mod restore;
pub mod scan;
pub mod util;

#[cfg(test)]
mod tests;

pub use clear::{
    clear_local, remove_local_after_verified, undo_clear, ClearResult, DenyAllOccupancyProbe,
    ExclusiveOpenProbe, ExternalReadback, OccupancyProbe, RecoveryToken, RemoveResult,
    UndoClearResult, VerifiedRemoteEvidence,
};
pub use manifest::{
    manifest_sha256, manifest_to_bytes, parse_manifest, parse_manifest_with_digest,
    verify_manifest_digest, ArchiveRef, ManifestRoot, ManifestRootKind, SnapshotFile,
    SnapshotManifest, ARCHIVE_FILE_NAME, MANIFEST_FILE_NAME, SNAPSHOT_SCHEMA_VERSION,
};
pub use package::{
    create_snapshot, create_snapshot_with_observer, sha256_file, stage_package, verify_archive,
    verify_manifest_only, verify_package, verify_staged, NoopSnapshotObserver, SnapshotMeta,
    SnapshotObserver, SnapshotPackage, StagedSnapshot, VerifiedArchive, VerifiedPackage,
};
pub use restore::{
    execute_restore, execute_restore_with_hooks, inspect_restore_journal, preview_restore,
    read_restore_journal, recover_restore, recover_restore_with_hooks, verify_restore_result,
    DirectoryStrategy, JournalRecord, NoopRestoreHooks, RestoreAction, RestoreCheckpoint,
    RestoreHooks, RestoreItem, RestoreJournalState, RestoreJournalSummary, RestoreOutcome,
    RestorePlan, RestoreRecovery, RestoreTarget, RollbackBackup,
};
pub use scan::{canonicalize_roots, scan_roots, ScannedFile, ScannedRoot, ScannedSave};
pub use util::{
    is_sha256_hex, sha256_bytes, SaveLimits, DEFAULT_MAX_FILES, DEFAULT_MAX_MANIFEST_BYTES,
    DEFAULT_MAX_TOTAL_BYTES,
};

/// 引擎所有 `ApiError::code` 的集中定义，便于服务层/前端按 code 分支。
pub mod codes {
    // 扫描 / 根校验
    pub const SAVE_EMPTY: &str = "SAVE_EMPTY";
    pub const SAVE_ROOT_INVALID_PATH: &str = "SAVE_ROOT_INVALID_PATH";
    pub const SAVE_ROOT_NOT_FOUND: &str = "SAVE_ROOT_NOT_FOUND";
    pub const SAVE_ROOT_LINK_NOT_ALLOWED: &str = "SAVE_ROOT_LINK_NOT_ALLOWED";
    pub const SAVE_ROOT_KIND_MISMATCH: &str = "SAVE_ROOT_KIND_MISMATCH";
    pub const SAVE_ROOT_DUPLICATE_ID: &str = "SAVE_ROOT_DUPLICATE_ID";
    pub const SAVE_ROOT_ID_INVALID: &str = "SAVE_ROOT_ID_INVALID";
    pub const SAVE_ROOT_OVERLAP: &str = "SAVE_ROOT_OVERLAP";
    pub const SAVE_LINK_NOT_ALLOWED: &str = "SAVE_LINK_NOT_ALLOWED";
    pub const SAVE_UNSUPPORTED_FILE_TYPE: &str = "SAVE_UNSUPPORTED_FILE_TYPE";
    pub const SAVE_INVALID_PATH: &str = "SAVE_INVALID_PATH";
    pub const SAVE_LIMIT_EXCEEDED: &str = "SAVE_LIMIT_EXCEEDED";
    pub const SAVE_SCAN_FAILED: &str = "SAVE_SCAN_FAILED";
    pub const SAVE_SOURCE_CHANGED: &str = "SAVE_SOURCE_CHANGED";

    // 清单
    pub const MANIFEST_TOO_LARGE: &str = "MANIFEST_TOO_LARGE";
    pub const MANIFEST_INVALID: &str = "MANIFEST_INVALID";
    pub const MANIFEST_SCHEMA_UNSUPPORTED: &str = "MANIFEST_SCHEMA_UNSUPPORTED";
    pub const MANIFEST_DIGEST_MISMATCH: &str = "MANIFEST_DIGEST_MISMATCH";
    pub const MANIFEST_LIMIT_EXCEEDED: &str = "MANIFEST_LIMIT_EXCEEDED";
    pub const MANIFEST_DUPLICATE_ENTRY: &str = "MANIFEST_DUPLICATE_ENTRY";

    // 快照 / 归档校验 / staging
    pub const SNAPSHOT_OUTPUT_OVERLAP: &str = "SNAPSHOT_OUTPUT_OVERLAP";
    pub const SNAPSHOT_OUTPUT_NOT_EMPTY: &str = "SNAPSHOT_OUTPUT_NOT_EMPTY";
    pub const SNAPSHOT_ARCHIVE_FAILED: &str = "SNAPSHOT_ARCHIVE_FAILED";
    pub const SNAPSHOT_SOURCE_CHANGED: &str = "SNAPSHOT_SOURCE_CHANGED";
    pub const SNAPSHOT_WRITE_FAILED: &str = "SNAPSHOT_WRITE_FAILED";
    pub const SNAPSHOT_META_INVALID: &str = "SNAPSHOT_META_INVALID";
    pub const ARCHIVE_NOT_FOUND: &str = "ARCHIVE_NOT_FOUND";
    pub const ARCHIVE_NOT_REGULAR: &str = "ARCHIVE_NOT_REGULAR";
    pub const ARCHIVE_SIZE_MISMATCH: &str = "ARCHIVE_SIZE_MISMATCH";
    pub const ARCHIVE_DIGEST_MISMATCH: &str = "ARCHIVE_DIGEST_MISMATCH";
    pub const ARCHIVE_INVALID: &str = "ARCHIVE_INVALID";
    pub const ARCHIVE_UNSUPPORTED: &str = "ARCHIVE_UNSUPPORTED";
    pub const ARCHIVE_ENTRY_MISMATCH: &str = "ARCHIVE_ENTRY_MISMATCH";
    pub const ARCHIVE_EXTRA_ENTRY: &str = "ARCHIVE_EXTRA_ENTRY";
    pub const ARCHIVE_MISSING_ENTRY: &str = "ARCHIVE_MISSING_ENTRY";
    pub const ARCHIVE_DUPLICATE_ENTRY: &str = "ARCHIVE_DUPLICATE_ENTRY";
    pub const ARCHIVE_UNSAFE_PATH: &str = "ARCHIVE_UNSAFE_PATH";
    pub const ARCHIVE_LINK_NOT_ALLOWED: &str = "ARCHIVE_LINK_NOT_ALLOWED";
    pub const ARCHIVE_ENTRY_TYPE_NOT_ALLOWED: &str = "ARCHIVE_ENTRY_TYPE_NOT_ALLOWED";
    pub const ARCHIVE_ENCRYPTED: &str = "ARCHIVE_ENCRYPTED";
    pub const ARCHIVE_FILE_SIZE_MISMATCH: &str = "ARCHIVE_FILE_SIZE_MISMATCH";
    pub const ARCHIVE_FILE_DIGEST_MISMATCH: &str = "ARCHIVE_FILE_DIGEST_MISMATCH";
    pub const ARCHIVE_EXPANSION_LIMIT: &str = "ARCHIVE_EXPANSION_LIMIT";
    pub const STAGING_NOT_EMPTY: &str = "STAGING_NOT_EMPTY";
    pub const STAGING_FAILED: &str = "STAGING_FAILED";
    pub const STAGING_LINK_NOT_ALLOWED: &str = "STAGING_LINK_NOT_ALLOWED";
    pub const STAGING_CHANGED: &str = "STAGING_CHANGED";

    // 恢复事务
    pub const RESTORE_TARGET_INVALID: &str = "RESTORE_TARGET_INVALID";
    pub const RESTORE_TARGET_MISSING: &str = "RESTORE_TARGET_MISSING";
    pub const RESTORE_TARGET_UNKNOWN_ROOT: &str = "RESTORE_TARGET_UNKNOWN_ROOT";
    pub const RESTORE_TARGET_DUPLICATE: &str = "RESTORE_TARGET_DUPLICATE";
    pub const RESTORE_TARGET_OVERLAP: &str = "RESTORE_TARGET_OVERLAP";
    pub const RESTORE_TARGET_LINK_NOT_ALLOWED: &str = "RESTORE_TARGET_LINK_NOT_ALLOWED";
    pub const RESTORE_TARGET_KIND_MISMATCH: &str = "RESTORE_TARGET_KIND_MISMATCH";
    pub const RESTORE_TARGET_CONFLICT: &str = "RESTORE_TARGET_CONFLICT";
    pub const RESTORE_TARGET_SCAN_FAILED: &str = "RESTORE_TARGET_SCAN_FAILED";
    pub const RESTORE_PLAN_STALE: &str = "RESTORE_PLAN_STALE";
    pub const RESTORE_PLAN_MISMATCH: &str = "RESTORE_PLAN_MISMATCH";
    pub const RESTORE_STAGED_CHANGED: &str = "RESTORE_STAGED_CHANGED";
    pub const RESTORE_ROLLBACK_OVERLAP: &str = "RESTORE_ROLLBACK_OVERLAP";
    pub const RESTORE_ROLLBACK_DIR_NOT_EMPTY: &str = "RESTORE_ROLLBACK_DIR_NOT_EMPTY";
    pub const RESTORE_RECOVERY_REQUIRED: &str = "RESTORE_RECOVERY_REQUIRED";
    pub const RESTORE_JOURNAL_FAILED: &str = "RESTORE_JOURNAL_FAILED";
    pub const RESTORE_JOURNAL_CORRUPT: &str = "RESTORE_JOURNAL_CORRUPT";
    pub const RESTORE_JOURNAL_NOT_FOUND: &str = "RESTORE_JOURNAL_NOT_FOUND";
    pub const RESTORE_BACKUP_MISMATCH: &str = "RESTORE_BACKUP_MISMATCH";
    pub const RESTORE_APPLY_FAILED: &str = "RESTORE_APPLY_FAILED";
    pub const RESTORE_TARGET_CHANGED: &str = "RESTORE_TARGET_CHANGED";
    pub const RESTORE_VERIFY_FAILED: &str = "RESTORE_VERIFY_FAILED";
    pub const RESTORE_ROLLBACK_FAILED: &str = "RESTORE_ROLLBACK_FAILED";
    pub const RESTORE_ALREADY_COMMITTED: &str = "RESTORE_ALREADY_COMMITTED";

    // 清空 / 撤销 / 验证后释放
    pub const CLEAR_SOURCE_CHANGED: &str = "CLEAR_SOURCE_CHANGED";
    pub const CLEAR_RECOVERY_OVERLAP: &str = "CLEAR_RECOVERY_OVERLAP";
    pub const CLEAR_RECOVERY_FAILED: &str = "CLEAR_RECOVERY_FAILED";
    pub const CLEAR_FILE_OCCUPIED: &str = "CLEAR_FILE_OCCUPIED";
    pub const CLEAR_DELETE_FAILED: &str = "CLEAR_DELETE_FAILED";
    pub const CLEAR_ROLLBACK_FAILED: &str = "CLEAR_ROLLBACK_FAILED";
    pub const RECOVERY_TOKEN_INVALID: &str = "RECOVERY_TOKEN_INVALID";
    pub const RECOVERY_BUNDLE_INVALID: &str = "RECOVERY_BUNDLE_INVALID";
    pub const RECOVERY_BUNDLE_NOT_FOUND: &str = "RECOVERY_BUNDLE_NOT_FOUND";
    pub const UNDO_CLEAR_BACKUP_CORRUPT: &str = "UNDO_CLEAR_BACKUP_CORRUPT";
    pub const UNDO_CLEAR_TARGET_CHANGED: &str = "UNDO_CLEAR_TARGET_CHANGED";
    pub const UNDO_CLEAR_FAILED: &str = "UNDO_CLEAR_FAILED";
    pub const UNDO_CLEAR_ROLLBACK_FAILED: &str = "UNDO_CLEAR_ROLLBACK_FAILED";
    pub const REMOVE_EVIDENCE_MISMATCH: &str = "REMOVE_EVIDENCE_MISMATCH";
    pub const REMOVE_FILE_OCCUPIED: &str = "REMOVE_FILE_OCCUPIED";
    pub const REMOVE_DELETE_FAILED: &str = "REMOVE_DELETE_FAILED";
    pub const REMOVE_SOURCE_CHANGED: &str = "REMOVE_SOURCE_CHANGED";
}
