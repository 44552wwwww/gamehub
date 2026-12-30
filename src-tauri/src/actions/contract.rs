//! 契约类型（Rust 侧；TS 镜像见 src/ipc/contracts.ts）
//!
use super::*;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActionInput {
    pub game_id: String,
    /// 动作字符串（如 `RESTORE_AND_LAUNCH`）；大小写不敏感。
    pub action: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub options: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartActionInput {
    pub plan_id: String,
    pub request_id: String,
    #[serde(default)]
    pub confirmations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StartActionResult {
    pub task: TaskView,
    pub request_id: String,
    pub original_request_id: String,
    pub created: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskIdInput {
    pub task_id: String,
}

/// `planAction` 的返回值：不可变计划 + 预检事实（差异预览 / 选中的本地快照 / 撤销项）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActionView {
    #[serde(flatten)]
    pub plan: JobPlan,
    pub message: String,
    pub restore_preview: Option<RestorePlan>,
    pub snapshot: Option<SnapshotInfo>,
    pub recovery: Option<RecoveryItem>,
    /// DELETE_GAME 的只读候选清单；其他动作恒为 null。
    pub delete_preview: Option<DeletePreview>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub snapshot_id: String,
    pub game_id: String,
    pub game_name: String,
    pub created_at: String,
    pub parent_id: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    /// 固定为 `LOCAL`：这是应用数据目录里的受管本地快照，不是云端快照。
    pub source: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSnapshotsInput {
    pub game_id: String,
    /// 预留给以后网盘绑定；当前网盘未接入，此字段被忽略，只列出本地受管快照。
    #[serde(default)]
    pub binding_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSnapshotsResult {
    pub snapshots: Vec<SnapshotInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecoveryStatus {
    Available,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryItem {
    /// 可撤销恢复令牌（`ghrec-<uuid>`），也就是 `UNDO_CLEAR` 的 `options.recoveryId`。
    pub recovery_id: String,
    pub game_id: String,
    pub task_id: Option<String>,
    pub created_at: String,
    pub total_bytes: u64,
    pub file_count: usize,
    pub status: RecoveryStatus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecoveryItemsInput {
    pub game_id: String,
    #[serde(default)]
    pub include_undone: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecoveryItemsResult {
    pub items: Vec<RecoveryItem>,
}
