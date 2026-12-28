//! 应用内云存储基础层：绑定/DPAPI 凭证、连接状态、云端发现、下载校验与流式上传。
//!
//! 这一层不包含 OFFLOAD/恢复动作，也不决定删除本地文件；后续任务层只调用这里
//! 的只读发现/下载/上传基础函数。所有网络访问都只向配置的回环 WebDAV 端点，
//! 密码只在发送请求时由 DPAPI 凭据源解密为 Basic 头。

mod bindings;
mod operations;
#[cfg(test)]
mod tests;
mod types;

pub use bindings::{
    active_binding_is_verified, bindings_backup_path, bindings_path, cached_cloud_snapshots,
    cached_cloud_state, cloud_cache_root, cloud_index_path, credential_path, credentials_dir,
    load_bindings, record_cloud_snapshots, record_verified_cloud_snapshot, remove_binding_index,
    resolve_binding, save_bindings, storage_dir, storage_status_from_disk, validate_binding_record,
    StorageBindingRecord, StorageBindingsFile, BINDINGS_SCHEMA_VERSION, CLOUD_INDEX_SCHEMA_VERSION,
    MAX_LABEL_CHARS,
};
pub(crate) use operations::delete_verified_automatic;
pub use operations::{
    check_storage, connect_storage, delete_cloud_snapshot, disconnect_storage,
    download_cloud_snapshot_to_cache, ensure_interrupted_cloud_manifest, inspect_cloud_game,
    list_cloud_game_candidates, list_cloud_games, list_cloud_snapshots, read_cloud_manifest,
    require_operational_binding, seed_storage_binding_from_dpapi_file, storage_provider_display,
    upload_snapshot_package, verify_newly_uploaded_cloud_snapshot,
};
pub use types::{
    AdoptCloudGameInput, CheckStorageInput, CloudGameCandidate, CloudGameInfo,
    CloudPublishedSnapshot, CloudRootInfo, CloudRootSelectionInput, CloudSnapshotInfo,
    CloudSnapshotSource, CloudWarning, ConnectStorageInput, DeleteCloudSnapshotInput,
    DeleteCloudSnapshotResult, DisconnectStorageInput, DisconnectStorageResult,
    ListCloudGameCandidatesResult, ListCloudGamesInput, ListCloudGamesResult,
    ListCloudSnapshotsInput, ListCloudSnapshotsResult, SeedStorageBindingInput, StorageBindingView,
    VerifiedCloudSnapshot, BINDINGS_FILE_NAME, BINDING_PROVIDER_ID, CLOUD_INDEX_FILE_NAME,
    STORAGE_PROVIDER_DISPLAY,
};
