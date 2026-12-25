//! Durable task core for GameHub (T05).
//!
//! The module owns three local, file-backed concepts:
//!
//! * a short-lived, immutable [`JobPlan`] produced by preflight (`jobs/plans/{planId}.json`);
//! * an acceptance index (`jobs/index.json`) plus one task directory per accepted task
//!   (`jobs/{taskId}/accepted.json`, `task.json`, `steps.jsonl`);
//! * a conservative restart routine that never marks an unfinished task successful and
//!   never retries a side effect.
//!
//! All acceptance state (request index, plan consumption and the one-active-task-per-game
//! mutex) lives in the single atomically replaced index file, so those three things are
//! committed together under one mutex. Task state is authoritative in `task.json`; the
//! sibling `accepted.json` and `steps.jsonl` are rebuilt from it when needed.
//!
//! This module deliberately performs no I/O outside `dataDir/jobs` and executes no real
//! business action. Callers record a step intent with [`JobStore::begin_step`], perform the
//! side effect themselves, then call [`JobStore::complete_step`] or
//! [`JobStore::fail_step`]. A failed persistence write never advances the in-memory task,
//! so a task can never be reported as successful after its success was not committed.

use crate::error::{ApiError, AppResult};
use crate::models::{TaskChangedEvent, TaskProgress, TaskResult, TaskState, TaskView};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

/// Version stored in `jobs/index.json`.
pub const JOBS_SCHEMA_VERSION: &str = "1.0";

/// Default lifetime of a plan when `expiresAt` is not supplied.
pub const DEFAULT_PLAN_TTL_MINUTES: i64 = 5;

pub const ERR_INVALID_INPUT: &str = "INVALID_JOB_INPUT";
pub const ERR_PLAN_NOT_FOUND: &str = "PLAN_NOT_FOUND";
pub const ERR_PLAN_EXPIRED: &str = "PLAN_EXPIRED";
pub const ERR_CONFIRMATIONS_MISMATCH: &str = "CONFIRMATIONS_MISMATCH";
pub const ERR_REQUEST_CONFLICT: &str = "REQUEST_CONFLICT";
pub const ERR_TASK_BUSY: &str = "TASK_BUSY";
pub const ERR_REQUEST_NOT_FOUND: &str = "REQUEST_NOT_FOUND";
pub const ERR_TASK_NOT_FOUND: &str = "TASK_NOT_FOUND";
pub const ERR_TASK_STATE_CONFLICT: &str = "TASK_STATE_CONFLICT";
pub const ERR_STEP_CONFLICT: &str = "STEP_CONFLICT";
pub const ERR_STEP_NOT_FOUND: &str = "STEP_NOT_FOUND";
pub const ERR_TASK_NOT_COMPLETE: &str = "TASK_NOT_COMPLETE";
pub const ERR_JOBS_IO: &str = "JOBS_IO";
pub const ERR_STATE_CORRUPT: &str = "JOBS_STATE_CORRUPT";
pub const ERR_STATE_UNSUPPORTED: &str = "JOBS_STATE_UNSUPPORTED";

/// Recoverable reason: the process stopped before the task was started.
pub const RECOVERY_TASK_INTERRUPTED: &str = "TASK_INTERRUPTED";
/// Recoverable reason: a step intent was persisted but no result was recorded.
pub const RECOVERY_STEP_OUTCOME_UNKNOWN: &str = "STEP_OUTCOME_UNKNOWN";
/// Recoverable reason: the process stopped while rolling back.
pub const RECOVERY_ROLLBACK_INTERRUPTED: &str = "ROLLBACK_INTERRUPTED";

/// Business actions that are allowed to own a task. Other `GameAction` variants are
/// interactive UI actions and never enter the task core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobAction {
    Backup,
    CloudBackup,
    /// Legacy action retained so persisted plans/tasks deserialize. New planning,
    /// acceptance and execution are rejected by the action layer.
    Offload,
    Restore,
    #[serde(rename = "RESTORE_AND_LAUNCH")]
    RestoreAndLaunch,
    ClearLocal,
    #[serde(rename = "UNDO_CLEAR")]
    UndoClear,
    Uninstall,
    DeleteGame,
}

impl JobAction {
    pub const ALL: [JobAction; 9] = [
        JobAction::Backup,
        JobAction::CloudBackup,
        JobAction::Offload,
        JobAction::Restore,
        JobAction::RestoreAndLaunch,
        JobAction::ClearLocal,
        JobAction::UndoClear,
        JobAction::Uninstall,
        JobAction::DeleteGame,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobAction::Backup => "BACKUP",
            JobAction::CloudBackup => "CLOUD_BACKUP",
            JobAction::Offload => "OFFLOAD",
            JobAction::Restore => "RESTORE",
            JobAction::RestoreAndLaunch => "RESTORE_AND_LAUNCH",
            JobAction::ClearLocal => "CLEAR_LOCAL",
            JobAction::UndoClear => "UNDO_CLEAR",
            JobAction::Uninstall => "UNINSTALL",
            JobAction::DeleteGame => "DELETE_GAME",
        }
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "BACKUP" => Ok(JobAction::Backup),
            "CLOUD_BACKUP" => Ok(JobAction::CloudBackup),
            "OFFLOAD" => Ok(JobAction::Offload),
            "RESTORE" => Ok(JobAction::Restore),
            "RESTORE_AND_LAUNCH" => Ok(JobAction::RestoreAndLaunch),
            "CLEAR_LOCAL" => Ok(JobAction::ClearLocal),
            "UNDO_CLEAR" => Ok(JobAction::UndoClear),
            "UNINSTALL" => Ok(JobAction::Uninstall),
            "DELETE_GAME" => Ok(JobAction::DeleteGame),
            _ => Err(invalid_input(format!("不支持的 task action: {value}"))),
        }
    }
}

/// Input to [`JobStore::create_plan`]. Confirmation items and the allowed cleanup list are
/// facts produced by the caller's preflight; the core only freezes and later verifies them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CreatePlanInput {
    pub game_id: String,
    pub action: JobAction,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default = "empty_options")]
    pub options: Value,
    /// Confirmation items required by preflight, e.g. `REMOVE_LOCAL_AFTER_VERIFY`.
    #[serde(default)]
    pub required_confirmations: Vec<String>,
    /// Cleanup items/paths that preflight already approved. Acceptance can never add to it.
    #[serde(default)]
    pub allowed_cleanup: Vec<String>,
    /// Defaults to `now + 5 minutes`.
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    /// Optional opaque digest of the target facts observed by preflight (version, files,
    /// volume, process state ...). Persisted for audit; it is not part of the request key.
    #[serde(default)]
    pub target_fingerprint: Option<String>,
}

impl CreatePlanInput {
    pub fn new(game_id: impl Into<String>, action: JobAction) -> Self {
        Self {
            game_id: game_id.into(),
            action,
            binding_id: None,
            snapshot_id: None,
            options: empty_options(),
            required_confirmations: Vec::new(),
            allowed_cleanup: Vec::new(),
            expires_at: None,
            target_fingerprint: None,
        }
    }
}

fn empty_options() -> Value {
    Value::Object(Map::new())
}

/// Immutable plan. Once written, no field is ever mutated; consumption is recorded in the
/// index as a separate record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPlan {
    pub plan_id: String,
    pub game_id: String,
    pub action: JobAction,
    pub binding_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub options: Value,
    /// SHA-256 over canonical JSON of `options`.
    pub options_digest: String,
    /// SHA-256 over canonical JSON of the normalized request parameters
    /// (`gameId`, `action`, `bindingId`, `snapshotId`, `options`). This is the request
    /// identity used for `requestId` conflict detection.
    pub request_fingerprint: String,
    pub target_fingerprint: Option<String>,
    /// Sorted, de-duplicated confirmation codes. The submission must match exactly.
    pub required_confirmations: Vec<String>,
    /// Sorted, de-duplicated cleanup identifiers approved by preflight.
    pub allowed_cleanup: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Input shape for IPC-style callers of [`JobStore::accept_with`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcceptInput {
    pub plan_id: String,
    pub request_id: String,
    #[serde(default)]
    pub confirmations: Vec<String>,
}

/// Result of [`JobStore::accept`]. `created` is `true` only for the call that actually
/// accepted a new plan; a replayed request or a different key reusing a consumed plan gets
/// `created: false` and the existing task without any new side effect slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptResult {
    /// Current view of the original task (the same task is returned for every replay).
    pub task: TaskView,
    /// The request id that was passed to `accept` (may be an alias of `originalRequestId`).
    pub request_id: String,
    /// The request id that originally consumed the plan and owns the task.
    pub original_request_id: String,
    pub created: bool,
}

/// Persisted, queryable original request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestView {
    pub request_id: String,
    pub plan_id: String,
    pub task_id: String,
    /// Equals `requestId` for the original request; for a later request that merely reused
    /// an already accepted plan this points at the first request id.
    pub original_request_id: String,
    pub fingerprint: String,
    pub game_id: String,
    pub action: JobAction,
    pub binding_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub options: Value,
    pub accepted_at: DateTime<Utc>,
}

/// Step lifecycle. `Intent` is written before the caller performs the side effect and is
/// intentionally kept after an unclean restart; only the caller's verification may turn it
/// into `Completed` or `Failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StepStatus {
    Intent,
    Completed,
    Failed,
}

/// Business facts reported for one step. All counters default to zero so a step only
/// needs to fill what it actually did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepOutcome {
    #[serde(default)]
    pub retained_items: Vec<String>,
    #[serde(default)]
    pub failed_items: Vec<String>,
    #[serde(default)]
    pub removed_bytes: u64,
    #[serde(default)]
    pub restored_files: u64,
    #[serde(default)]
    pub launch_state: Option<String>,
    #[serde(default)]
    pub detail: Option<Value>,
}

impl Default for StepOutcome {
    fn default() -> Self {
        Self {
            retained_items: Vec::new(),
            failed_items: Vec::new(),
            removed_bytes: 0,
            restored_files: 0,
            launch_state: None,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub step_id: String,
    pub kind: String,
    pub status: StepStatus,
    /// Opaque, JSON-safe intent detail persisted before any side effect.
    pub intent: Option<Value>,
    pub outcome: Option<StepOutcome>,
    pub error: Option<ApiError>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Task `seq` of the change that recorded the intent.
    pub seq: u64,
    /// Task `seq` of the change that recorded the result.
    pub finished_seq: Option<u64>,
}

/// Frozen acceptance parameters, stored in `accepted.json` and inside `task.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedTask {
    pub task_id: String,
    pub request_id: String,
    pub plan_id: String,
    pub game_id: String,
    pub action: JobAction,
    pub binding_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub options: Value,
    pub options_digest: String,
    pub request_fingerprint: String,
    pub target_fingerprint: Option<String>,
    /// Normalized confirmation set that was validated against the plan at acceptance.
    pub confirmations: Vec<String>,
    pub required_confirmations: Vec<String>,
    pub allowed_cleanup: Vec<String>,
    pub accepted_at: DateTime<Utc>,
    pub plan_expires_at: DateTime<Utc>,
}

/// Detailed, read-only task view (task view + step log + diagnostic metadata).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLogView {
    pub task: TaskView,
    pub accepted: AcceptedTask,
    pub steps: Vec<StepRecord>,
    pub snapshot_state: Option<Value>,
    pub recoverable_error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// How a task reaches `FINISHED`. `Succeeded` requires every recorded step to be
/// `Completed` and no step to report failed items; `Partial`, `Failed` and `Cancelled`
/// finish with the completed steps so far and always carry an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskOutcome {
    Succeeded,
    Partial,
    Failed,
    Cancelled,
}

// ---------------------------------------------------------------------------------------
// Persisted records
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanConsumption {
    request_id: String,
    task_id: String,
    consumed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobIndex {
    schema_version: String,
    #[serde(default)]
    requests: BTreeMap<String, RequestView>,
    /// planId -> who consumed it. This makes "plan consumed once" and "same plan from a
    /// different request returns the original task" durable across restarts.
    #[serde(default)]
    plan_consumptions: BTreeMap<String, PlanConsumption>,
}

impl JobIndex {
    fn empty() -> Self {
        Self {
            schema_version: JOBS_SCHEMA_VERSION.to_owned(),
            requests: BTreeMap::new(),
            plan_consumptions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskRecord {
    view: TaskView,
    accepted: AcceptedTask,
    #[serde(default)]
    steps: Vec<StepRecord>,
    #[serde(default)]
    snapshot_state: Option<Value>,
    #[serde(default)]
    recoverable_error_code: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(default)]
    finished_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteFault {
    Plan,
    Index,
    Task,
}

struct Inner {
    index: JobIndex,
    plans: BTreeMap<String, JobPlan>,
    tasks: BTreeMap<String, TaskRecord>,
    /// Events produced by the conservative recovery performed in `JobStore::open`.
    /// `recover_after_restart` drains them once so the caller can emit `taskChanged`.
    pending_recovery_events: Vec<TaskChangedEvent>,
    #[cfg(test)]
    next_write_fault: Option<WriteFault>,
}

/// Durable task core. It is `Send + Sync` and can be embedded in `AppService` as-is, or
/// wrapped in the existing service mutex; all methods take `&self` and serialize through
/// an internal mutex.
pub struct JobStore {
    data_dir: PathBuf,
    inner: Mutex<Inner>,
}

impl JobStore {
    /// Opens the store rooted at `dataDir`. Task files live in `dataDir/jobs`.
    ///
    /// Opening also runs [`JobStore::recover_after_restart`]'s conservative state pass
    /// (see that method) and queues the resulting events. The pass is idempotent: an
    /// already conservative task is not rewritten or bumped again.
    pub fn open(data_dir: impl AsRef<Path>) -> AppResult<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let index = load_index(&data_dir)?;
        let plans = load_plans(&data_dir);

        let referenced: BTreeSet<String> = index
            .requests
            .values()
            .map(|request| request.task_id.clone())
            .collect();
        validate_index(&index, &referenced)?;

        let jobs_dir = jobs_dir(&data_dir);
        quarantine_orphaned_task_dirs(&data_dir, &jobs_dir, &referenced);

        let mut tasks = BTreeMap::new();
        for task_id in &referenced {
            let record = load_task_record(&data_dir, task_id)?;
            if record.view.task_id != *task_id || record.accepted.task_id != *task_id {
                return Err(state_corrupt(format!(
                    "任务目录 {task_id} 与其记录中的 taskId 不一致"
                )));
            }
            tasks.insert(task_id.clone(), record);
        }

        let store = Self {
            data_dir,
            inner: Mutex::new(Inner {
                index,
                plans,
                tasks,
                pending_recovery_events: Vec::new(),
                #[cfg(test)]
                next_write_fault: None,
            }),
        };
        store.recover_loaded_tasks()?;

        // Logs are derived from the authoritative task.json; reconcile them best-effort.
        // Querying is still possible when a mirror file is missing or stale.
        if let Ok(inner) = store.inner.lock() {
            for record in inner.tasks.values() {
                let _ = reconcile_task_mirrors(&store.data_dir, record);
            }
        }
        Ok(store)
    }

    /// Opens and immediately hands back the events generated by restart recovery.
    pub fn open_recovered(data_dir: impl AsRef<Path>) -> AppResult<(Self, Vec<TaskChangedEvent>)> {
        let store = Self::open(data_dir)?;
        let events = store.recover_after_restart()?;
        Ok((store, events))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn lock(&self) -> AppResult<MutexGuard<'_, Inner>> {
        self.inner.lock().map_err(|_| {
            ApiError::new(
                "JOBS_LOCK_POISONED",
                "任务状态锁异常，请重新启动 GameHub",
                "RESTART_APP",
            )
        })
    }

    // -----------------------------------------------------------------------------------
    // Plan
    // -----------------------------------------------------------------------------------

    /// Freezes preflight facts into an immutable plan. Defaults to `now + 5 minutes`.
    ///
    /// The parameters are normalized before hashing: `gameId` is trimmed, optional ids
    /// are trimmed (blank becomes `None`), JSON object keys are sorted, confirmation
    /// codes are upper-cased and de-duplicated, and cleanup identifiers are sorted and
    /// de-duplicated. Callers can therefore submit confirmations in any order/case.
    pub fn create_plan(&self, input: CreatePlanInput, now: DateTime<Utc>) -> AppResult<JobPlan> {
        let game_id = required_text(&input.game_id, "gameId")?;
        let options = match &input.options {
            Value::Object(_) => canonicalize(&input.options),
            _ => return Err(invalid_input("options 必须是 JSON 对象")),
        };
        let binding_id = optional_id(input.binding_id);
        let snapshot_id = optional_id(input.snapshot_id);
        let target_fingerprint = optional_id(input.target_fingerprint);
        let required_confirmations = normalize_confirmations(&input.required_confirmations);
        let allowed_cleanup = normalize_cleanup(&input.allowed_cleanup);
        let expires_at = input
            .expires_at
            .unwrap_or_else(|| now + Duration::minutes(DEFAULT_PLAN_TTL_MINUTES));

        let options_json = canonical_json_text(&options)?;
        let options_digest = sha256_hex(options_json.as_bytes());
        let request_fingerprint =
            request_fingerprint(&game_id, input.action, &binding_id, &snapshot_id, &options)?;

        let plan = JobPlan {
            plan_id: format!("plan-{}", Uuid::new_v4()),
            game_id,
            action: input.action,
            binding_id,
            snapshot_id,
            options,
            options_digest,
            request_fingerprint,
            target_fingerprint,
            required_confirmations,
            allowed_cleanup,
            created_at: now,
            expires_at,
        };

        let mut inner = self.lock()?;
        #[cfg(test)]
        if inner.take_write_fault(WriteFault::Plan) {
            return Err(storage_error("plan", None));
        }
        persist_plan(&self.data_dir, &plan)?;
        inner.plans.insert(plan.plan_id.clone(), plan.clone());
        Ok(plan)
    }

    pub fn get_plan(&self, plan_id: &str) -> AppResult<JobPlan> {
        let inner = self.lock()?;
        inner
            .plans
            .get(plan_id)
            .cloned()
            .ok_or_else(|| plan_not_found(plan_id))
    }

    // -----------------------------------------------------------------------------------
    // Acceptance
    // -----------------------------------------------------------------------------------

    /// Accepts a plan under a request key without performing any side effect.
    ///
    /// Resolution order (under one mutex):
    /// 1. an existing `requestId` is an idempotent replay when the normalized parameters
    ///    match (even after the plan expired or was consumed), otherwise
    ///    `REQUEST_CONFLICT`;
    /// 2. a plan already consumed by another request returns that request's task and
    ///    records this request id as an alias, without consuming anything again;
    /// 3. a fresh plan must be unexpired and `confirmations` must be exactly the plan's
    ///    required set;
    /// 4. a different request for the same game while any task is not `FINISHED` gets
    ///    `TASK_BUSY` (the plan stays unconsumed so the same request can be retried).
    ///
    /// The request index entry, plan consumption and exclusivity observation are committed
    /// in one atomic replacement of `jobs/index.json`; the task directory is durably
    /// written before that index commit. A failed write leaves the plan unconsumed.
    pub fn accept<S: AsRef<str>>(
        &self,
        plan_id: &str,
        request_id: &str,
        confirmations: &[S],
        now: DateTime<Utc>,
    ) -> AppResult<AcceptResult> {
        if plan_id.trim().is_empty() {
            return Err(invalid_input("planId 不能为空"));
        }
        if request_id.trim().is_empty() {
            return Err(invalid_input("requestId 不能为空"));
        }
        let provided_confirmations = normalize_confirmations(
            &confirmations
                .iter()
                .map(|c| c.as_ref().to_owned())
                .collect::<Vec<_>>(),
        );

        let mut inner = self.lock()?;

        // 1. Same request key: the persisted request index is checked before plan expiry
        //    or consumption so an accepted task never turns into a new request.
        if let Some(existing) = inner.index.requests.get(request_id).cloned() {
            if existing.plan_id == plan_id {
                return self.replay_request(&inner, &existing, request_id);
            }
            let candidate = inner
                .plans
                .get(plan_id)
                .ok_or_else(|| plan_not_found(plan_id))?;
            if candidate.request_fingerprint == existing.fingerprint {
                return self.replay_request(&inner, &existing, request_id);
            }
            return Err(request_conflict(&existing));
        }

        // 2. Fresh request key: the plan must exist.
        let plan = inner
            .plans
            .get(plan_id)
            .cloned()
            .ok_or_else(|| plan_not_found(plan_id))?;

        // 3. A consumed plan is never consumed again. A different key gets the original
        //    task and is remembered as an alias so getRequest(newKey) stays answerable.
        if let Some(consumption) = inner.index.plan_consumptions.get(plan_id).cloned() {
            let task_view = inner
                .tasks
                .get(&consumption.task_id)
                .map(|record| record.view.clone())
                .ok_or_else(|| state_corrupt(format!("计划 {plan_id} 指向的任务不存在")))?;
            let alias = RequestView {
                request_id: request_id.to_owned(),
                plan_id: plan.plan_id.clone(),
                task_id: consumption.task_id.clone(),
                original_request_id: consumption.request_id.clone(),
                fingerprint: plan.request_fingerprint.clone(),
                game_id: plan.game_id.clone(),
                action: plan.action,
                binding_id: plan.binding_id.clone(),
                snapshot_id: plan.snapshot_id.clone(),
                options: plan.options.clone(),
                accepted_at: now,
            };
            let mut next_index = inner.index.clone();
            next_index.requests.insert(request_id.to_owned(), alias);
            self.persist_index_locked(&mut inner, &next_index)?;
            inner.index = next_index;
            return Ok(AcceptResult {
                task: task_view,
                request_id: request_id.to_owned(),
                original_request_id: consumption.request_id,
                created: false,
            });
        }

        // 4. Only a brand-new acceptance validates expiry and confirmations.
        if now >= plan.expires_at {
            return Err(plan_expired(&plan));
        }
        let required: BTreeSet<String> = plan.required_confirmations.iter().cloned().collect();
        let provided: BTreeSet<String> = provided_confirmations.into_iter().collect();
        let missing: Vec<&String> = required.difference(&provided).collect();
        let unexpected: Vec<&String> = provided.difference(&required).collect();
        if !missing.is_empty() || !unexpected.is_empty() {
            let mut parts = Vec::new();
            if !missing.is_empty() {
                parts.push(format!(
                    "缺少 {}",
                    missing
                        .iter()
                        .map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ));
            }
            if !unexpected.is_empty() {
                parts.push(format!(
                    "多余 {}",
                    unexpected
                        .iter()
                        .map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ));
            }
            return Err(ApiError::new(
                ERR_CONFIRMATIONS_MISMATCH,
                format!(
                    "确认项与计划不一致（{}）；请按当前预检重新确认",
                    parts.join("；")
                ),
                "RECONFIRM",
            ));
        }

        // 5. One active (not FINISHED) task per game, evaluated in the same serial section.
        if let Some(active) = inner.tasks.values().find(|record| {
            record.view.game_id == plan.game_id && record.view.state != TaskState::Finished
        }) {
            return Err(ApiError::new(
                ERR_TASK_BUSY,
                format!(
                    "该游戏已有未完成任务 {}，请等待其结束或查询原任务",
                    active.view.task_id
                ),
                "WAIT_OR_VIEW_TASK",
            )
            .with_task_id(Some(active.view.task_id.clone())));
        }

        // 6. Build the accepted records. The task dir is fully written before the index
        //    commit; if either write fails, the plan remains unconsumed.
        let task_id = format!("task-{}", Uuid::new_v4());
        let accepted = AcceptedTask {
            task_id: task_id.clone(),
            request_id: request_id.to_owned(),
            plan_id: plan.plan_id.clone(),
            game_id: plan.game_id.clone(),
            action: plan.action,
            binding_id: plan.binding_id.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            options: plan.options.clone(),
            options_digest: plan.options_digest.clone(),
            request_fingerprint: plan.request_fingerprint.clone(),
            target_fingerprint: plan.target_fingerprint.clone(),
            confirmations: required.iter().cloned().collect(),
            required_confirmations: plan.required_confirmations.clone(),
            allowed_cleanup: plan.allowed_cleanup.clone(),
            accepted_at: now,
            plan_expires_at: plan.expires_at,
        };
        let view = TaskView {
            task_id: task_id.clone(),
            request_id: request_id.to_owned(),
            game_id: plan.game_id.clone(),
            binding_id: plan.binding_id.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            action: plan.action.as_str().to_owned(),
            state: TaskState::Accepted,
            seq: 1,
            progress: None,
            error: None,
            result: None,
        };
        let record = TaskRecord {
            view,
            accepted,
            steps: Vec::new(),
            snapshot_state: None,
            recoverable_error_code: None,
            created_at: now,
            updated_at: now,
            finished_at: None,
        };
        let request_record = RequestView {
            request_id: request_id.to_owned(),
            plan_id: plan.plan_id.clone(),
            task_id: task_id.clone(),
            original_request_id: request_id.to_owned(),
            fingerprint: plan.request_fingerprint.clone(),
            game_id: plan.game_id.clone(),
            action: plan.action,
            binding_id: plan.binding_id.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            options: plan.options.clone(),
            accepted_at: now,
        };

        let mut next_index = inner.index.clone();
        next_index
            .requests
            .insert(request_id.to_owned(), request_record);
        next_index.plan_consumptions.insert(
            plan.plan_id.clone(),
            PlanConsumption {
                request_id: request_id.to_owned(),
                task_id: task_id.clone(),
                consumed_at: now,
            },
        );

        #[cfg(test)]
        if inner.take_write_fault(WriteFault::Task) {
            return Err(storage_error("accept/task", Some(&task_id)));
        }
        if write_new_task(&self.data_dir, &record).is_err() {
            let _ = fs::remove_dir_all(task_dir(&self.data_dir, &task_id));
            return Err(storage_error("accept/task", Some(&task_id)));
        }
        if let Err(error) = self.persist_index_locked(&mut inner, &next_index) {
            // No index commit means the acceptance never happened. Best-effort cleanup of
            // the uncommitted task directory; anything left over is quarantined on open.
            let _ = fs::remove_dir_all(task_dir(&self.data_dir, &task_id));
            return Err(error);
        }

        inner.index = next_index;
        inner.tasks.insert(task_id.clone(), record.clone());
        Ok(AcceptResult {
            task: record.view,
            request_id: request_id.to_owned(),
            original_request_id: request_id.to_owned(),
            created: true,
        })
    }

    /// IPC-shaped convenience wrapper around [`JobStore::accept`].
    pub fn accept_with(&self, input: AcceptInput, now: DateTime<Utc>) -> AppResult<AcceptResult> {
        self.accept(&input.plan_id, &input.request_id, &input.confirmations, now)
    }

    fn replay_request(
        &self,
        inner: &Inner,
        existing: &RequestView,
        submitted_request_id: &str,
    ) -> AppResult<AcceptResult> {
        let task_view = inner
            .tasks
            .get(&existing.task_id)
            .map(|record| record.view.clone())
            .ok_or_else(|| {
                state_corrupt(format!("请求 {} 指向的任务不存在", existing.request_id))
            })?;
        Ok(AcceptResult {
            task: task_view,
            request_id: submitted_request_id.to_owned(),
            original_request_id: existing.original_request_id.clone(),
            created: false,
        })
    }

    fn persist_index_locked(&self, _inner: &mut Inner, next: &JobIndex) -> AppResult<()> {
        #[cfg(test)]
        if _inner.take_write_fault(WriteFault::Index) {
            return Err(storage_error("index", None));
        }
        let bytes =
            serde_json::to_vec_pretty(next).map_err(|_| storage_error("index/serialize", None))?;
        atomic_write(&index_path(&self.data_dir), &bytes).map_err(|_| storage_error("index", None))
    }

    fn commit_task_update(&self, _inner: &mut Inner, record: &TaskRecord) -> AppResult<()> {
        #[cfg(test)]
        if _inner.take_write_fault(WriteFault::Task) {
            return Err(storage_error("task", Some(&record.view.task_id)));
        }
        write_task_record(&self.data_dir, record)
            .map_err(|_| storage_error("task", Some(&record.view.task_id)))
    }

    // -----------------------------------------------------------------------------------
    // Queries
    // -----------------------------------------------------------------------------------

    /// Returns the original request (or. for an alias request id, the alias record pointing
    /// at the original task/request).
    pub fn get_request(&self, request_id: &str) -> AppResult<RequestView> {
        let inner = self.lock()?;
        inner
            .index
            .requests
            .get(request_id)
            .cloned()
            .ok_or_else(|| {
                ApiError::new(
                    ERR_REQUEST_NOT_FOUND,
                    format!("未找到请求 {request_id} 的受理记录"),
                    "REFRESH",
                )
            })
    }

    pub fn get_task(&self, task_id: &str) -> AppResult<TaskView> {
        let inner = self.lock()?;
        inner
            .tasks
            .get(task_id)
            .map(|record| record.view.clone())
            .ok_or_else(|| task_not_found(task_id))
    }

    /// Detailed view including accepted parameters, the step log and snapshot state.
    pub fn get_task_log(&self, task_id: &str) -> AppResult<TaskLogView> {
        let inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .ok_or_else(|| task_not_found(task_id))?;
        Ok(TaskLogView {
            task: record.view.clone(),
            accepted: record.accepted.clone(),
            steps: record.steps.clone(),
            snapshot_state: record.snapshot_state.clone(),
            recoverable_error_code: record.recoverable_error_code.clone(),
            created_at: record.created_at,
            updated_at: record.updated_at,
            finished_at: record.finished_at,
        })
    }

    /// All tasks, ordered by acceptance time then task id. Aliased requests share one task.
    pub fn list_tasks(&self) -> AppResult<Vec<TaskView>> {
        let inner = self.lock()?;
        let mut records: Vec<&TaskRecord> = inner.tasks.values().collect();
        records.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.view.task_id.cmp(&right.view.task_id))
        });
        Ok(records.iter().map(|record| record.view.clone()).collect())
    }

    // -----------------------------------------------------------------------------------
    // Recovery
    // -----------------------------------------------------------------------------------

    /// Returns the events produced by the restart recovery performed when the store was
    /// opened, and clears the queue. Opening already moved every `ACCEPTED`/`RUNNING` task
    /// to `CHECKING` (and `ROLLING_BACK` to `WAITING_USER`); this method never triggers
    /// another side effect, never transitions a live task and is idempotent.
    pub fn recover_after_restart(&self) -> AppResult<Vec<TaskChangedEvent>> {
        let mut inner = self.lock()?;
        Ok(std::mem::take(&mut inner.pending_recovery_events))
    }

    fn recover_loaded_tasks(&self) -> AppResult<()> {
        let mut inner = self.lock()?;
        let task_ids: Vec<String> = inner.tasks.keys().cloned().collect();
        let now = Utc::now();
        for task_id in task_ids {
            let record = inner
                .tasks
                .get(&task_id)
                .cloned()
                .expect("task id from map");
            let Some((next, _code)) = apply_interrupt(&record, now, true) else {
                continue;
            };
            write_task_record(&self.data_dir, &next)
                .map_err(|_| storage_error("recover", Some(&task_id)))?;
            let event = event_from_record(&next);
            inner.tasks.insert(task_id, next);
            inner.pending_recovery_events.push(event);
        }
        Ok(())
    }

    /// Explicitly marks a non-terminal task as needing verification (or user attention for
    /// an interrupted rollback). It records an error with a recoverable code; it never
    /// executes or schedules any side effect. `FINISHED` tasks are rejected.
    pub fn mark_interrupted(
        &self,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        let (next, _code) = apply_interrupt(&record, now, false)
            .ok_or_else(|| state_conflict(task_id, "已完成的任务不能标记为中断"))?;
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    // -----------------------------------------------------------------------------------
    // State transitions / progress
    // -----------------------------------------------------------------------------------

    /// Explicitly moves a non-terminal task between conservative states. `FINISHED` is
    /// only reachable through [`JobStore::finish_task`]. Moving to `RUNNING` or `CHECKING`
    /// clears a previous recoverable error; moving to `WAITING_USER` synthesizes a generic
    /// error if none is present.
    pub fn transition_state(
        &self,
        task_id: &str,
        target: TaskState,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        let current = record.view.state;
        if target == TaskState::Finished {
            return Err(state_conflict(
                task_id,
                "FINISHED 只能通过 finish_task 进入，以便写入终态结果",
            ));
        }
        if current == target {
            return Err(state_conflict(
                task_id,
                &format!("任务已处于 {target:?}，无需重复切换"),
            ));
        }
        let allowed = matches!(
            (current, target),
            (
                TaskState::Accepted,
                TaskState::Running | TaskState::Checking | TaskState::WaitingUser
            ) | (
                TaskState::Running,
                TaskState::Checking | TaskState::WaitingUser | TaskState::RollingBack
            ) | (
                TaskState::Checking,
                TaskState::Running | TaskState::WaitingUser | TaskState::RollingBack
            ) | (
                TaskState::WaitingUser,
                TaskState::Running | TaskState::Checking | TaskState::RollingBack
            ) | (
                TaskState::RollingBack,
                TaskState::Checking | TaskState::WaitingUser
            )
        );
        if !allowed {
            return Err(state_conflict(
                task_id,
                &format!("不能从 {current:?} 切换到 {target:?}"),
            ));
        }

        let mut next = bumped(&record, now);
        next.view.state = target;
        match target {
            TaskState::Running | TaskState::Checking => {
                next.view.error = None;
                next.recoverable_error_code = None;
            }
            TaskState::WaitingUser => {
                if next.view.error.is_none() {
                    next.view.error = Some(
                        ApiError::new("WAITING_USER", "任务等待用户处理", "REVIEW_TASK")
                            .with_task_id(Some(task_id.to_owned())),
                    );
                }
                next.recoverable_error_code =
                    next.view.error.as_ref().map(|failure| failure.code.clone());
            }
            TaskState::RollingBack | TaskState::Accepted | TaskState::Finished => {}
        }
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    /// Records the caller's latest byte progress. Callers may throttle; every accepted
    /// call is serialized under the store mutex and gets the next strictly larger `seq`.
    /// Switching `phase` never resets `seq` (bytes may legitimately restart for a phase).
    pub fn update_progress(
        &self,
        task_id: &str,
        phase: &str,
        completed_bytes: u64,
        total_bytes: u64,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let phase = required_text(phase, "phase")?;
        if completed_bytes > total_bytes {
            return Err(invalid_input("completedBytes 不能大于 totalBytes"));
        }
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "已完成的任务不能更新进度"));
        }
        let mut next = bumped(&record, now);
        next.view.progress = Some(TaskProgress {
            phase,
            completed_bytes,
            total_bytes,
        });
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    /// Records an opaque snapshot of the facts the caller observed (e.g. files remaining
    /// on disk) so a later verification can compare against it.
    pub fn record_snapshot_state(
        &self,
        task_id: &str,
        snapshot_state: Value,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "已完成的任务不能更新快照状态"));
        }
        let mut next = bumped(&record, now);
        next.snapshot_state = Some(canonicalize(&snapshot_state));
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    // -----------------------------------------------------------------------------------
    // Step log
    // -----------------------------------------------------------------------------------

    /// Durably records an intent *before* the caller performs the side effect. Once this
    /// returns `Ok`, the intent survives a crash and restart recovery keeps it open.
    ///
    /// Allowed states: `ACCEPTED` (moves to `RUNNING`), `RUNNING`, `CHECKING`, `ROLLING_BACK`.
    /// A step id can only begin once; use a new step id for a retry.
    pub fn begin_step(
        &self,
        task_id: &str,
        step_id: &str,
        kind: &str,
        intent: Option<Value>,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let step_id = required_text(step_id, "stepId")?;
        let kind = required_text(kind, "kind")?;
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        match record.view.state {
            TaskState::Accepted
            | TaskState::Running
            | TaskState::Checking
            | TaskState::RollingBack => {}
            TaskState::WaitingUser => {
                return Err(state_conflict(task_id, "任务等待用户处理时不能开始新步骤"))
            }
            TaskState::Finished => {
                return Err(state_conflict(task_id, "已完成的任务不能开始新步骤"))
            }
        }
        if record.steps.iter().any(|step| step.step_id == step_id) {
            return Err(step_conflict(
                task_id,
                &format!("步骤 {step_id} 已经记录过意图，不能重复开始"),
            ));
        }

        let mut next = bumped(&record, now);
        if next.view.state == TaskState::Accepted {
            next.view.state = TaskState::Running;
            next.view.error = None;
            next.recoverable_error_code = None;
        }
        let seq = next.view.seq;
        next.steps.push(StepRecord {
            step_id: step_id.clone(),
            kind,
            status: StepStatus::Intent,
            intent: intent.map(|value| canonicalize(&value)),
            outcome: None,
            error: None,
            started_at: now,
            finished_at: None,
            seq,
            finished_seq: None,
        });
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    /// Records the verified result of a step that was begun earlier. The step must be in
    /// `Intent`; completing it twice, or completing an already failed step, is rejected.
    pub fn complete_step(
        &self,
        task_id: &str,
        step_id: &str,
        outcome: StepOutcome,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "已完成的任务不能补记步骤结果"));
        }
        let index = step_index(&record, task_id, step_id)?;
        if record.steps[index].status != StepStatus::Intent {
            return Err(step_conflict(
                task_id,
                &format!("步骤 {step_id} 不处于待核对状态，不能再次记录完成"),
            ));
        }
        let mut next = bumped(&record, now);
        let seq = next.view.seq;
        let step = &mut next.steps[index];
        step.status = StepStatus::Completed;
        step.outcome = Some(outcome);
        step.error = None;
        step.finished_at = Some(now);
        step.finished_seq = Some(seq);
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    /// Records a failed step with a business error. The task enters `WAITING_USER` with
    /// the same code as recoverable error; callers may then roll back or finish.
    pub fn fail_step(
        &self,
        task_id: &str,
        step_id: &str,
        error: ApiError,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        self.fail_step_with(task_id, step_id, StepOutcome::default(), error, now)
    }

    /// Like [`JobStore::fail_step`] but also records any partial business facts (for
    /// example items that were removed before the failure).
    pub fn fail_step_with(
        &self,
        task_id: &str,
        step_id: &str,
        outcome: StepOutcome,
        error: ApiError,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "已完成的任务不能补记步骤失败"));
        }
        let index = step_index(&record, task_id, step_id)?;
        if record.steps[index].status != StepStatus::Intent {
            return Err(step_conflict(
                task_id,
                &format!("步骤 {step_id} 不处于待核对状态，不能再次记录失败"),
            ));
        }
        let mut error = error;
        if error.task_id.is_none() {
            error.task_id = Some(task_id.to_owned());
        }
        let mut next = bumped(&record, now);
        let seq = next.view.seq;
        {
            let step = &mut next.steps[index];
            step.status = StepStatus::Failed;
            step.outcome = Some(outcome);
            step.error = Some(error.clone());
            step.finished_at = Some(now);
            step.finished_seq = Some(seq);
        }
        next.view.state = TaskState::WaitingUser;
        next.view.error = Some(error.clone());
        next.recoverable_error_code = Some(error.code);
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    /// Records a recoverable, non-step error and puts the task in `WAITING_USER`.
    pub fn mark_waiting_user(
        &self,
        task_id: &str,
        error: ApiError,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "已完成的任务不能进入等待用户状态"));
        }
        let mut error = error;
        if error.task_id.is_none() {
            error.task_id = Some(task_id.to_owned());
        }
        let mut next = bumped(&record, now);
        next.view.state = TaskState::WaitingUser;
        next.view.error = Some(error.clone());
        next.recoverable_error_code = Some(error.code);
        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    // -----------------------------------------------------------------------------------
    // Terminal result
    // -----------------------------------------------------------------------------------

    /// Finishes a non-terminal task and stores its terminal [`TaskResult`].
    ///
    /// `Succeeded` is rejected with `TASK_NOT_COMPLETE` unless every recorded step is
    /// `Completed` and no step outcome reports failed items. Any failure to persist the
    /// terminal record leaves the in-memory task in its previous non-terminal state.
    pub fn finish_task(
        &self,
        task_id: &str,
        outcome: TaskOutcome,
        now: DateTime<Utc>,
    ) -> AppResult<TaskChangedEvent> {
        let mut inner = self.lock()?;
        let record = inner
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| task_not_found(task_id))?;
        if record.view.state == TaskState::Finished {
            return Err(state_conflict(task_id, "任务已经完成，不能重复写入终态"));
        }
        let result = derive_result(&record.steps);
        if outcome == TaskOutcome::Succeeded {
            if let Some(step) = record
                .steps
                .iter()
                .find(|step| step.status != StepStatus::Completed)
            {
                return Err(ApiError::new(
                    ERR_TASK_NOT_COMPLETE,
                    format!("步骤 {} 尚未成功完成，不能把任务标记为成功", step.step_id),
                    "RETRY_OR_FAIL_STEP",
                )
                .with_task_id(Some(task_id.to_owned())));
            }
            if !result.failed_items.is_empty() {
                return Err(ApiError::new(
                    ERR_TASK_NOT_COMPLETE,
                    "步骤结果仍包含失败项，不能把任务标记为成功；请按部分完成或失败结束",
                    "REVIEW_RESULT",
                )
                .with_task_id(Some(task_id.to_owned())));
            }
        }

        let mut next = bumped(&record, now);
        next.view.state = TaskState::Finished;
        next.view.result = Some(result);
        next.finished_at = Some(now);
        match outcome {
            TaskOutcome::Succeeded => {
                next.view.error = None;
                next.recoverable_error_code = None;
            }
            TaskOutcome::Partial | TaskOutcome::Failed | TaskOutcome::Cancelled => {
                let fallback_code = match outcome {
                    TaskOutcome::Partial => "TASK_PARTIAL",
                    TaskOutcome::Failed => "TASK_FAILED",
                    TaskOutcome::Cancelled => "TASK_CANCELLED",
                    TaskOutcome::Succeeded => unreachable!(),
                };
                let fallback_message = match outcome {
                    TaskOutcome::Partial => "任务部分完成，请查看已完成步骤和失败项",
                    TaskOutcome::Failed => "任务失败，请查看步骤结果",
                    TaskOutcome::Cancelled => "任务已取消",
                    TaskOutcome::Succeeded => unreachable!(),
                };
                // 取消是一个明确的结果：不能把中断/等待用户时留下的旧错误（例如
                // TASK_INTERRUPTED）继续当作终态原因，否则界面会把“已取消”误读成可恢复错误。
                let mut error = if outcome == TaskOutcome::Cancelled {
                    ApiError::new(fallback_code, fallback_message, "REVIEW_RESULT")
                } else {
                    record.view.error.clone().unwrap_or_else(|| {
                        ApiError::new(fallback_code, fallback_message, "REVIEW_RESULT")
                    })
                };
                if error.task_id.is_none() {
                    error.task_id = Some(task_id.to_owned());
                }
                next.view.error = Some(error);
                // Terminal tasks are not "recoverable"; the error remains in `view.error`.
                next.recoverable_error_code = None;
            }
        }

        self.commit_task_update(&mut inner, &next)?;
        let event = event_from_record(&next);
        inner.tasks.insert(task_id.to_owned(), next);
        Ok(event)
    }

    #[cfg(test)]
    fn inject_write_fault(&self, fault: WriteFault) {
        let mut inner = self.lock().expect("lock for fault injection");
        inner.next_write_fault = Some(fault);
    }
}

#[cfg(test)]
impl Inner {
    fn take_write_fault(&mut self, kind: WriteFault) -> bool {
        if self.next_write_fault == Some(kind) {
            self.next_write_fault = None;
            true
        } else {
            false
        }
    }
}

impl TaskChangedEvent {
    /// Builds an event snapshot from a `TaskView`, for example the initial task returned
    /// by `AcceptResult::task` or a view read from `list_tasks`.
    pub fn from_task_view(view: &TaskView) -> Self {
        Self {
            task_id: view.task_id.clone(),
            request_id: view.request_id.clone(),
            game_id: view.game_id.clone(),
            binding_id: view.binding_id.clone(),
            snapshot_id: view.snapshot_id.clone(),
            action: view.action.clone(),
            state: view.state,
            seq: view.seq,
            progress: view.progress.clone(),
            error: view.error.clone(),
            result: view.result.clone(),
            recoverable_error_code: if view.state == TaskState::Finished {
                None
            } else {
                view.error.as_ref().map(|failure| failure.code.clone())
            },
        }
    }

    /// Converts an event produced by this module back into the matching `TaskView`
    /// snapshot (useful when a caller wants to merge the event into task state).
    pub fn task_view(&self) -> TaskView {
        TaskView {
            task_id: self.task_id.clone(),
            request_id: self.request_id.clone(),
            game_id: self.game_id.clone(),
            binding_id: self.binding_id.clone(),
            snapshot_id: self.snapshot_id.clone(),
            action: self.action.clone(),
            state: self.state,
            seq: self.seq,
            progress: self.progress.clone(),
            error: self.error.clone(),
            result: self.result.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------

fn invalid_input(message: impl Into<String>) -> ApiError {
    ApiError::new(ERR_INVALID_INPUT, message, "FIX_INPUT")
}

fn required_text(value: &str, field: &str) -> AppResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid_input(format!("{field} 不能为空")));
    }
    Ok(trimmed.to_owned())
}

fn optional_id(value: Option<String>) -> Option<String> {
    value.and_then(|item| {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn normalize_confirmations(items: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in items {
        let normalized = item.trim().to_ascii_uppercase();
        if !normalized.is_empty() {
            set.insert(normalized);
        }
    }
    set.into_iter().collect()
}

fn normalize_cleanup(items: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_owned());
        }
    }
    set.into_iter().collect()
}

fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut output = Map::new();
            for key in keys {
                if let Some(item) = map.get(key) {
                    output.insert(key.clone(), canonicalize(item));
                }
            }
            Value::Object(output)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
        other => other.clone(),
    }
}

fn canonical_json_text(value: &Value) -> AppResult<String> {
    serde_json::to_string(&canonicalize(value))
        .map_err(|_| invalid_input("options 无法序列化为规范 JSON"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn request_fingerprint(
    game_id: &str,
    action: JobAction,
    binding_id: &Option<String>,
    snapshot_id: &Option<String>,
    options: &Value,
) -> AppResult<String> {
    let mut canonical = Map::new();
    canonical.insert(
        "action".to_owned(),
        Value::String(action.as_str().to_owned()),
    );
    canonical.insert(
        "bindingId".to_owned(),
        binding_id
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null),
    );
    canonical.insert("gameId".to_owned(), Value::String(game_id.to_owned()));
    canonical.insert("options".to_owned(), canonicalize(options));
    canonical.insert(
        "snapshotId".to_owned(),
        snapshot_id
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null),
    );
    let text = canonical_json_text(&Value::Object(canonical))?;
    Ok(sha256_hex(text.as_bytes()))
}

fn bumped(record: &TaskRecord, now: DateTime<Utc>) -> TaskRecord {
    let mut next = record.clone();
    next.view.seq = record.view.seq.saturating_add(1);
    next.updated_at = now;
    next
}

fn has_open_step(record: &TaskRecord) -> bool {
    record
        .steps
        .iter()
        .any(|step| step.status == StepStatus::Intent)
}

/// Returns the conservative replacement for an unfinished task, or `None` when recovery
/// must leave the task untouched (already conservative, or already terminal).
fn apply_interrupt(
    record: &TaskRecord,
    now: DateTime<Utc>,
    recovery: bool,
) -> Option<(TaskRecord, String)> {
    let current = record.view.state;
    if current == TaskState::Finished {
        return None;
    }
    if recovery && matches!(current, TaskState::Checking | TaskState::WaitingUser) {
        return None;
    }
    let (target, code) = match current {
        TaskState::RollingBack => (TaskState::WaitingUser, RECOVERY_ROLLBACK_INTERRUPTED),
        _ => {
            let code = if has_open_step(record) {
                RECOVERY_STEP_OUTCOME_UNKNOWN
            } else {
                RECOVERY_TASK_INTERRUPTED
            };
            (TaskState::Checking, code)
        }
    };
    let message = match code {
        RECOVERY_STEP_OUTCOME_UNKNOWN => {
            "任务在步骤意图写入后、结果落盘前中断；必须先核对实际结果，不会自动重试该步骤"
        }
        RECOVERY_ROLLBACK_INTERRUPTED => {
            "任务在回滚过程中中断；请核对当前文件状态后再决定是否继续，不会自动重试"
        }
        _ => "任务在上次运行中断时尚未完成；必须先核对实际结果，不会自动重试",
    };
    let mut next = bumped(record, now);
    next.view.state = target;
    next.view.error = Some(
        ApiError::new(code, message, "CHECK_TASK").with_task_id(Some(record.view.task_id.clone())),
    );
    next.recoverable_error_code = Some(code.to_owned());
    Some((next, code.to_owned()))
}

fn step_index(record: &TaskRecord, task_id: &str, step_id: &str) -> AppResult<usize> {
    record
        .steps
        .iter()
        .position(|step| step.step_id == step_id)
        .ok_or_else(|| {
            ApiError::new(
                ERR_STEP_NOT_FOUND,
                format!("任务 {task_id} 没有步骤 {step_id}"),
                "REFRESH",
            )
            .with_task_id(Some(task_id.to_owned()))
        })
}

/// Builds the terminal result from the recorded step outcomes. Counters are summed with
/// saturation; the last non-empty launch state wins; default values are empty/zero.
fn derive_result(steps: &[StepRecord]) -> TaskResult {
    let mut completed_steps = Vec::new();
    let mut retained_items = Vec::new();
    let mut failed_items = Vec::new();
    let mut removed_bytes = 0u64;
    let mut restored_files = 0u64;
    let mut launch_state = String::new();
    for step in steps {
        if step.status == StepStatus::Completed {
            completed_steps.push(step.step_id.clone());
        }
        if let Some(outcome) = &step.outcome {
            retained_items.extend(outcome.retained_items.iter().cloned());
            failed_items.extend(outcome.failed_items.iter().cloned());
            removed_bytes = removed_bytes.saturating_add(outcome.removed_bytes);
            restored_files = restored_files.saturating_add(outcome.restored_files);
            if let Some(state) = &outcome.launch_state {
                if !state.is_empty() {
                    launch_state = state.clone();
                }
            }
        }
    }
    TaskResult {
        completed_steps,
        retained_items,
        failed_items,
        removed_bytes,
        restored_files,
        launch_state,
    }
}

fn event_from_record(record: &TaskRecord) -> TaskChangedEvent {
    let view = &record.view;
    TaskChangedEvent {
        task_id: view.task_id.clone(),
        request_id: view.request_id.clone(),
        game_id: view.game_id.clone(),
        binding_id: view.binding_id.clone(),
        snapshot_id: view.snapshot_id.clone(),
        action: view.action.clone(),
        state: view.state,
        seq: view.seq,
        progress: view.progress.clone(),
        error: view.error.clone(),
        result: view.result.clone(),
        recoverable_error_code: record.recoverable_error_code.clone(),
    }
}

fn plan_not_found(plan_id: &str) -> ApiError {
    ApiError::new(
        ERR_PLAN_NOT_FOUND,
        format!("计划 {plan_id} 不存在，请重新预检"),
        "REPLAN",
    )
}

fn plan_expired(plan: &JobPlan) -> ApiError {
    ApiError::new(
        ERR_PLAN_EXPIRED,
        format!(
            "计划 {} 已过期（有效期至 {}），请重新预检；已受理任务不受影响",
            plan.plan_id,
            plan.expires_at
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        ),
        "REPLAN",
    )
}

fn request_conflict(existing: &RequestView) -> ApiError {
    ApiError::new(
        ERR_REQUEST_CONFLICT,
        format!(
            "requestId {} 已用于另一组参数（原计划 {}）；改参必须使用新的 requestId",
            existing.request_id, existing.plan_id
        ),
        "NEW_REQUEST_ID",
    )
    .with_task_id(Some(existing.task_id.clone()))
}

fn task_not_found(task_id: &str) -> ApiError {
    ApiError::new(
        ERR_TASK_NOT_FOUND,
        format!("未找到任务 {task_id}"),
        "REFRESH",
    )
}

fn state_conflict(task_id: &str, message: &str) -> ApiError {
    ApiError::new(ERR_TASK_STATE_CONFLICT, message, "REFRESH")
        .with_task_id(Some(task_id.to_owned()))
}

fn step_conflict(task_id: &str, message: &str) -> ApiError {
    ApiError::new(ERR_STEP_CONFLICT, message, "REFRESH").with_task_id(Some(task_id.to_owned()))
}

fn storage_error(operation: &str, task_id: Option<&str>) -> ApiError {
    ApiError::new(
        ERR_JOBS_IO,
        format!("任务日志写入失败（{operation}）；本次变更未生效，请检查磁盘后重试"),
        "RETRY_OR_CHECK_DISK",
    )
    .with_task_id(task_id.map(str::to_owned))
}

fn state_corrupt(message: impl Into<String>) -> ApiError {
    ApiError::new(
        ERR_STATE_CORRUPT,
        format!(
            "任务持久化数据损坏：{}。为避免重复副作用，GameHub 没有自动重建或重试",
            message.into()
        ),
        "RESTORE_JOBS_STATE",
    )
}

// ---------------------------------------------------------------------------------------
// Persistence helpers
// ---------------------------------------------------------------------------------------

fn jobs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("jobs")
}

fn index_path(data_dir: &Path) -> PathBuf {
    jobs_dir(data_dir).join("index.json")
}

fn plans_dir(data_dir: &Path) -> PathBuf {
    jobs_dir(data_dir).join("plans")
}

fn task_dir(data_dir: &Path, task_id: &str) -> PathBuf {
    jobs_dir(data_dir).join(task_id)
}

fn orphaned_dir(data_dir: &Path) -> PathBuf {
    jobs_dir(data_dir).join("orphaned")
}

/// Writes through a uniquely named same-directory temp file, fsyncs it, then atomically
/// replaces the destination. On Windows the rename replaces an existing destination file.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("entry");
    let temp_path = parent.join(format!(".{file_name}.tmp-{}", Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn persist_plan(data_dir: &Path, plan: &JobPlan) -> AppResult<()> {
    let bytes = serde_json::to_vec_pretty(plan).map_err(|_| storage_error("plan", None))?;
    let path = plans_dir(data_dir).join(format!("{}.json", plan.plan_id));
    atomic_write(&path, &bytes).map_err(|_| storage_error("plan", None))
}

fn render_steps_jsonl(steps: &[StepRecord]) -> AppResult<Vec<u8>> {
    let mut output = Vec::new();
    for step in steps {
        let line = serde_json::to_string(step).map_err(|_| storage_error("steps", None))?;
        output.extend_from_slice(line.as_bytes());
        output.push(b'\n');
    }
    Ok(output)
}

fn accepted_json(record: &TaskRecord) -> AppResult<Vec<u8>> {
    serde_json::to_vec_pretty(&record.accepted).map_err(|_| storage_error("accepted", None))
}

fn task_json(record: &TaskRecord) -> AppResult<Vec<u8>> {
    serde_json::to_vec_pretty(record).map_err(|_| storage_error("task", None))
}

/// Writes both derived files for a brand new task. `task.json` is the commit point; the
/// caller writes the index only after this returns `Ok`.
fn write_new_task(data_dir: &Path, record: &TaskRecord) -> AppResult<()> {
    let dir = task_dir(data_dir, &record.view.task_id);
    fs::create_dir_all(&dir).map_err(|_| storage_error("task-dir", Some(&record.view.task_id)))?;
    atomic_write(&dir.join("accepted.json"), &accepted_json(record)?)
        .map_err(|_| storage_error("accepted", Some(&record.view.task_id)))?;
    atomic_write(
        &dir.join("steps.jsonl"),
        &render_steps_jsonl(&record.steps)?,
    )
    .map_err(|_| storage_error("steps", Some(&record.view.task_id)))?;
    atomic_write(&dir.join("task.json"), &task_json(record)?)
        .map_err(|_| storage_error("task", Some(&record.view.task_id)))
}

/// Updates an existing task. `steps.jsonl` is refreshed first; `task.json` is the commit
/// point. If `task.json` cannot be replaced the in-memory state is not advanced, and the
/// next open rebuilds `steps.jsonl` from the authoritative `task.json`.
fn write_task_record(data_dir: &Path, record: &TaskRecord) -> AppResult<()> {
    let dir = task_dir(data_dir, &record.view.task_id);
    atomic_write(
        &dir.join("steps.jsonl"),
        &render_steps_jsonl(&record.steps)?,
    )
    .map_err(|_| storage_error("steps", Some(&record.view.task_id)))?;
    atomic_write(&dir.join("task.json"), &task_json(record)?)
        .map_err(|_| storage_error("task", Some(&record.view.task_id)))
}

/// Rebuilds `accepted.json` / `steps.jsonl` when they are missing or differ from the
/// authoritative task record. Used best-effort on open and after a failed mirror write.
fn reconcile_task_mirrors(data_dir: &Path, record: &TaskRecord) -> std::io::Result<()> {
    let dir = task_dir(data_dir, &record.view.task_id);
    let accepted = serde_json::to_vec_pretty(&record.accepted)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let steps = {
        let mut output = Vec::new();
        for step in &record.steps {
            let line = serde_json::to_string(step)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            output.extend_from_slice(line.as_bytes());
            output.push(b'\n');
        }
        output
    };
    let accepted_path = dir.join("accepted.json");
    if fs::read(&accepted_path).ok().as_deref() != Some(accepted.as_slice()) {
        atomic_write(&accepted_path, &accepted)?;
    }
    let steps_path = dir.join("steps.jsonl");
    if fs::read(&steps_path).ok().as_deref() != Some(steps.as_slice()) {
        atomic_write(&steps_path, &steps)?;
    }
    Ok(())
}

fn is_safe_generated_id(value: &str, prefix: &str) -> bool {
    !value.is_empty()
        && value.starts_with(prefix)
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn load_index(data_dir: &Path) -> AppResult<JobIndex> {
    let path = index_path(data_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(JobIndex::empty()),
        Err(_) => return Err(state_corrupt("index.json 无法读取")),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| state_corrupt("index.json 不是有效 JSON"))?;
    let version = value
        .get("schemaVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| state_corrupt("index.json 缺少 schemaVersion"))?;
    if version != JOBS_SCHEMA_VERSION {
        return Err(ApiError::new(
            ERR_STATE_UNSUPPORTED,
            format!("任务索引版本 {version} 不受支持；当前 GameHub 只识别 {JOBS_SCHEMA_VERSION}"),
            "UPDATE_APP",
        ));
    }
    serde_json::from_value::<JobIndex>(value).map_err(|_| state_corrupt("index.json 结构无效"))
}

fn validate_index(index: &JobIndex, referenced: &BTreeSet<String>) -> AppResult<()> {
    for task_id in referenced {
        if !is_safe_generated_id(task_id, "task-") {
            return Err(state_corrupt(format!("任务索引包含非法 taskId: {task_id}")));
        }
    }
    for (plan_id, consumption) in &index.plan_consumptions {
        let owner = index.requests.get(&consumption.request_id).ok_or_else(|| {
            state_corrupt(format!(
                "计划 {plan_id} 的受理请求 {} 缺失",
                consumption.request_id
            ))
        })?;
        if owner.task_id != consumption.task_id || owner.plan_id != *plan_id {
            return Err(state_corrupt(format!(
                "计划 {plan_id} 的消耗记录与请求 {} 不一致",
                consumption.request_id
            )));
        }
    }
    Ok(())
}

fn load_plans(data_dir: &Path) -> BTreeMap<String, JobPlan> {
    let mut plans = BTreeMap::new();
    let Ok(entries) = fs::read_dir(plans_dir(data_dir)) else {
        return plans;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(plan) = serde_json::from_slice::<JobPlan>(&bytes) else {
            // Plans are short-lived preflight artifacts. A malformed/orphaned plan file
            // cannot authorize anything and is ignored instead of blocking task queries.
            continue;
        };
        if plan.plan_id == stem && is_safe_generated_id(&plan.plan_id, "plan-") {
            plans.insert(plan.plan_id.clone(), plan);
        }
    }
    plans
}

fn load_task_record(data_dir: &Path, task_id: &str) -> AppResult<TaskRecord> {
    let dir = task_dir(data_dir, task_id);
    let task_path = dir.join("task.json");
    match fs::read(&task_path) {
        Ok(bytes) => serde_json::from_slice::<TaskRecord>(&bytes)
            .map_err(|_| state_corrupt(format!("任务 {task_id} 的 task.json 结构无效"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // task.json is the commit point of task acceptance, so a missing file for an
            // indexed task is abnormal. If accepted.json survived, rebuild only the
            // initial ACCEPTED view: restart recovery will then move it to CHECKING.
            let accepted_bytes = fs::read(dir.join("accepted.json")).map_err(|_| {
                state_corrupt(format!(
                    "任务 {task_id} 的 task.json 与 accepted.json 均缺失"
                ))
            })?;
            let accepted: AcceptedTask = serde_json::from_slice(&accepted_bytes)
                .map_err(|_| state_corrupt(format!("任务 {task_id} 的 accepted.json 结构无效")))?;
            let view = TaskView {
                task_id: accepted.task_id.clone(),
                request_id: accepted.request_id.clone(),
                game_id: accepted.game_id.clone(),
                binding_id: accepted.binding_id.clone(),
                snapshot_id: accepted.snapshot_id.clone(),
                action: accepted.action.as_str().to_owned(),
                state: TaskState::Accepted,
                seq: 1,
                progress: None,
                error: None,
                result: None,
            };
            Ok(TaskRecord {
                view,
                created_at: accepted.accepted_at,
                updated_at: accepted.accepted_at,
                accepted,
                steps: Vec::new(),
                snapshot_state: None,
                recoverable_error_code: None,
                finished_at: None,
            })
        }
        Err(_) => Err(state_corrupt(format!(
            "任务 {task_id} 的 task.json 无法读取"
        ))),
    }
}

/// Moves unreferenced `jobs/task-*` directories (left by a crash between writing the task
/// files and committing the index) out of the active task namespace. They never became an
/// accepted task, so they are not returned by any query.
fn quarantine_orphaned_task_dirs(data_dir: &Path, jobs_dir: &Path, referenced: &BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(jobs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("task-") || referenced.contains(&name) {
            continue;
        }
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let target_root = orphaned_dir(data_dir);
        if fs::create_dir_all(&target_root).is_err() {
            continue;
        }
        let mut target = target_root.join(&name);
        if target.exists() {
            target = target_root.join(format!("{name}-{}", Uuid::new_v4()));
        }
        let _ = fs::rename(entry.path(), target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;
    use std::sync::Arc;

    const NO_CONFIRMATIONS: &[&str] = &[];

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap()
    }

    fn open(dir: &tempfile::TempDir) -> JobStore {
        JobStore::open(dir.path()).expect("open jobs store")
    }

    fn plan_for(
        store: &JobStore,
        game_id: &str,
        action: JobAction,
        options: Value,
        confirms: &[&str],
        now: DateTime<Utc>,
    ) -> JobPlan {
        let mut input = CreatePlanInput::new(game_id, action);
        input.options = options;
        input.binding_id = Some("binding-a".to_owned());
        input.snapshot_id = Some("snapshot-a".to_owned());
        input.required_confirmations = confirms.iter().map(|item| (*item).to_owned()).collect();
        input.allowed_cleanup = vec!["cleanup:a".to_owned()];
        input.target_fingerprint = Some("precheck-1".to_owned());
        store.create_plan(input, now).unwrap()
    }

    fn accepts(
        store: &JobStore,
        plan: &JobPlan,
        request_id: &str,
        confirms: &[&str],
        now: DateTime<Utc>,
    ) -> AcceptResult {
        store
            .accept(&plan.plan_id, request_id, confirms, now)
            .unwrap()
    }

    fn count_task_dirs(dir: &tempfile::TempDir) -> usize {
        let Ok(entries) = fs::read_dir(dir.path().join("jobs")) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("task-")
                    && entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            })
            .count()
    }

    #[test]
    fn plan_is_immutable_normalized_and_uses_camel_case_contract() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();

        let mut first = CreatePlanInput::new("  game-a  ", JobAction::Offload);
        first.binding_id = Some(" binding-a ".to_owned());
        first.options = json!({"b": 2, "a": {"y": true, "x": [1, 2]}});
        first.required_confirmations = vec![
            "remove_local_after_verify".to_owned(),
            " clear_local ".to_owned(),
            "CLEAR_LOCAL".to_owned(),
        ];
        first.allowed_cleanup = vec![
            "z-path".to_owned(),
            "a-path".to_owned(),
            "z-path".to_owned(),
        ];
        let plan = store.create_plan(first, now).unwrap();

        assert_eq!(plan.game_id, "game-a");
        assert_eq!(plan.binding_id.as_deref(), Some("binding-a"));
        assert_eq!(
            plan.required_confirmations,
            vec!["CLEAR_LOCAL", "REMOVE_LOCAL_AFTER_VERIFY"]
        );
        assert_eq!(plan.allowed_cleanup, vec!["a-path", "z-path"]);
        assert_eq!(plan.created_at, now);
        assert_eq!(plan.expires_at, now + Duration::minutes(5));
        assert_eq!(plan.options_digest.len(), 64);
        assert_eq!(plan.request_fingerprint.len(), 64);
        assert_eq!(store.get_plan(&plan.plan_id).unwrap(), plan);

        // Same normalized parameters -> same digests, but always a new immutable plan id.
        let mut second = CreatePlanInput::new("game-a", JobAction::Offload);
        second.binding_id = Some("binding-a".to_owned());
        second.options = json!({"a": {"x": [1, 2], "y": true}, "b": 2});
        second.required_confirmations = vec!["clear_local".to_owned()];
        second.allowed_cleanup = vec!["z-path".to_owned(), "a-path".to_owned()];
        let plan2 = store.create_plan(second, now).unwrap();
        assert_eq!(plan.options_digest, plan2.options_digest);
        assert_eq!(plan.request_fingerprint, plan2.request_fingerprint);
        assert_ne!(plan.plan_id, plan2.plan_id);

        // Options changes alter both digests and therefore the request identity.
        let mut third = CreatePlanInput::new("game-a", JobAction::Offload);
        third.binding_id = Some("binding-a".to_owned());
        third.options = json!({"a": {"x": [1, 2], "y": false}, "b": 2});
        let plan3 = store.create_plan(third, now).unwrap();
        assert_ne!(plan.options_digest, plan3.options_digest);
        assert_ne!(plan.request_fingerprint, plan3.request_fingerprint);

        let value = serde_json::to_value(&plan).unwrap();
        for key in [
            "planId",
            "gameId",
            "action",
            "bindingId",
            "snapshotId",
            "options",
            "requestFingerprint",
            "optionsDigest",
            "requiredConfirmations",
            "allowedCleanup",
            "createdAt",
            "expiresAt",
            "targetFingerprint",
        ] {
            assert!(value.get(key).is_some(), "missing plan key {key}");
        }
        assert_eq!(value["action"], json!("OFFLOAD"));

        // `options` must be a JSON object (defaults to {}).
        let mut bad = CreatePlanInput::new("game-b", JobAction::Backup);
        bad.options = json!([1, 2]);
        assert_eq!(
            store.create_plan(bad, now).unwrap_err().code,
            ERR_INVALID_INPUT
        );

        // IPC-shaped camelCase input deserializes; omitted options become {}.
        let parsed: CreatePlanInput = serde_json::from_value(json!({
            "gameId": "game-z",
            "action": "RESTORE_AND_LAUNCH",
            "bindingId": "binding-a",
            "snapshotId": "snapshot-a",
            "requiredConfirmations": ["REPLACE_LOCAL"],
            "allowedCleanup": ["p"],
            "expiresAt": "2026-12-25T10:05:00Z",
        }))
        .unwrap();
        assert_eq!(parsed.action, JobAction::RestoreAndLaunch);
        assert_eq!(parsed.options, json!({}));
        let plan4 = store.create_plan(parsed, now).unwrap();
        assert_eq!(plan4.expires_at, t0() + Duration::minutes(5));
    }

    #[test]
    fn same_request_same_params_is_idempotent_and_never_creates_a_second_task() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"deleteLocal": true}),
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );

        let first = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["remove_local_after_verify"],
                now,
            )
            .unwrap();
        assert!(first.created);
        assert_eq!(first.task.state, TaskState::Accepted);
        assert_eq!(first.task.seq, 1);
        assert_eq!(first.task.action, "OFFLOAD");
        assert_eq!(first.task.binding_id.as_deref(), Some("binding-a"));
        assert_eq!(first.request_id, "request-1");
        assert_eq!(first.original_request_id, "request-1");
        let task_id = first.task.task_id.clone();

        // Record a step so the replay can be proven to have no repeated side effect slot.
        store
            .begin_step(
                &task_id,
                "upload",
                "UPLOAD",
                Some(json!({"bytes": 10})),
                now,
            )
            .unwrap();
        let before = store.get_task_log(&task_id).unwrap();
        let replay = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY"],
                now,
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task_id);
        assert_eq!(replay.task.seq, before.task.seq);
        assert_eq!(store.get_task_log(&task_id).unwrap(), before);

        // The accepted task stays answerable after the plan has expired.
        let replay_after_expiry = store
            .accept(
                &plan.plan_id,
                "request-1",
                NO_CONFIRMATIONS,
                now + Duration::minutes(30),
            )
            .unwrap();
        assert!(!replay_after_expiry.created);
        assert_eq!(replay_after_expiry.task.task_id, task_id);
        assert_eq!(store.list_tasks().unwrap().len(), 1);
        assert_eq!(count_task_dirs(&dir), 1);

        let request = store.get_request("request-1").unwrap();
        assert_eq!(request.task_id, task_id);
        assert_eq!(request.plan_id, plan.plan_id);
        assert_eq!(request.fingerprint, plan.request_fingerprint);
    }

    #[test]
    fn same_request_with_changed_params_is_rejected_without_touching_the_original_task() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan_a = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"keepLocal": true}),
            NO_CONFIRMATIONS,
            now,
        );
        let first = accepts(&store, &plan_a, "request-1", NO_CONFIRMATIONS, now);
        let before = store.get_task_log(&first.task.task_id).unwrap();

        // Different options.
        let plan_b = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"keepLocal": false}),
            NO_CONFIRMATIONS,
            now,
        );
        let error = store
            .accept(&plan_b.plan_id, "request-1", NO_CONFIRMATIONS, now)
            .unwrap_err();
        assert_eq!(error.code, ERR_REQUEST_CONFLICT);
        assert_eq!(error.task_id.as_deref(), Some(first.task.task_id.as_str()));
        assert_eq!(store.get_task_log(&first.task.task_id).unwrap(), before);

        // Different action.
        let plan_c = plan_for(
            &store,
            "game-a",
            JobAction::Backup,
            json!({"keepLocal": true}),
            NO_CONFIRMATIONS,
            now,
        );
        assert_eq!(
            store
                .accept(&plan_c.plan_id, "request-1", NO_CONFIRMATIONS, now)
                .unwrap_err()
                .code,
            ERR_REQUEST_CONFLICT
        );

        // Different snapshot id.
        let mut other_snapshot = CreatePlanInput::new("game-a", JobAction::Offload);
        other_snapshot.snapshot_id = Some("snapshot-b".to_owned());
        other_snapshot.options = json!({"keepLocal": true});
        let plan_d = store.create_plan(other_snapshot, now).unwrap();
        assert_eq!(
            store
                .accept(&plan_d.plan_id, "request-1", NO_CONFIRMATIONS, now)
                .unwrap_err()
                .code,
            ERR_REQUEST_CONFLICT
        );

        // Same key + same normalized parameters with a fresh plan returns the original task.
        let plan_e = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"keepLocal": true}),
            NO_CONFIRMATIONS,
            now,
        );
        assert_eq!(plan_e.request_fingerprint, plan_a.request_fingerprint);
        let replay = store
            .accept(&plan_e.plan_id, "request-1", NO_CONFIRMATIONS, now)
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, first.task.task_id);
        assert_eq!(store.list_tasks().unwrap().len(), 1);
    }

    #[test]
    fn different_request_reusing_consumed_plan_returns_original_task_and_is_aliased() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"k": 1}),
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );
        let original = accepts(
            &store,
            &plan,
            "request-1",
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );

        // The plan is already consumed and expired, yet replay returns the original task.
        let later = now + Duration::minutes(10);
        let reuse = store
            .accept(&plan.plan_id, "request-2", NO_CONFIRMATIONS, later)
            .unwrap();
        assert!(!reuse.created);
        assert_eq!(reuse.task.task_id, original.task.task_id);
        assert_eq!(reuse.task.seq, original.task.seq);
        assert_eq!(reuse.request_id, "request-2");
        assert_eq!(reuse.original_request_id, "request-1");

        // The alias is queryable and adds no task and no side-effect slot.
        let alias = store.get_request("request-2").unwrap();
        assert_eq!(alias.task_id, original.task.task_id);
        assert_eq!(alias.original_request_id, "request-1");
        assert_eq!(alias.plan_id, plan.plan_id);
        assert_eq!(alias.fingerprint, plan.request_fingerprint);
        assert_eq!(store.list_tasks().unwrap().len(), 1);
        assert_eq!(count_task_dirs(&dir), 1);

        // Repeating the alias stays on the same task.
        let again = store
            .accept(&plan.plan_id, "request-2", NO_CONFIRMATIONS, later)
            .unwrap();
        assert!(!again.created);
        assert_eq!(again.task.task_id, original.task.task_id);
        assert_eq!(again.original_request_id, "request-1");

        // A third key reusing the same consumed plan also gets the original task.
        let third = store
            .accept(&plan.plan_id, "request-3", NO_CONFIRMATIONS, later)
            .unwrap();
        assert!(!third.created);
        assert_eq!(third.task.task_id, original.task.task_id);
        assert_eq!(
            store.get_request("request-3").unwrap().original_request_id,
            "request-1"
        );
        assert_eq!(store.list_tasks().unwrap().len(), 1);
    }

    #[test]
    fn confirmations_must_match_the_plan_requirement_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            &["REMOVE_LOCAL_AFTER_VERIFY", "CLEAR_LOCAL"],
            now,
        );

        let missing = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY"],
                now,
            )
            .unwrap_err();
        assert_eq!(missing.code, ERR_CONFIRMATIONS_MISMATCH);
        assert!(missing.message.contains("缺少"));
        assert!(missing.message.contains("CLEAR_LOCAL"));

        let extra = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY", "CLEAR_LOCAL", "UNINSTALL"],
                now,
            )
            .unwrap_err();
        assert_eq!(extra.code, ERR_CONFIRMATIONS_MISMATCH);
        assert!(extra.message.contains("多余"));
        assert!(extra.message.contains("UNINSTALL"));

        let empty = store
            .accept(&plan.plan_id, "request-1", NO_CONFIRMATIONS, now)
            .unwrap_err();
        assert_eq!(empty.code, ERR_CONFIRMATIONS_MISMATCH);

        // None of the rejected submissions created or consumed anything.
        assert_eq!(store.list_tasks().unwrap().len(), 0);
        assert_eq!(
            store.get_request("request-1").unwrap_err().code,
            ERR_REQUEST_NOT_FOUND
        );

        // Order, case and duplicates do not matter; the set must be exact.
        let ok = store
            .accept(
                &plan.plan_id,
                "request-1",
                &[" clear_local ", "REMOVE_LOCAL_AFTER_VERIFY", "CLEAR_LOCAL"],
                now,
            )
            .unwrap();
        assert!(ok.created);
        let log = store.get_task_log(&ok.task.task_id).unwrap();
        assert_eq!(
            log.accepted.confirmations,
            vec!["CLEAR_LOCAL", "REMOVE_LOCAL_AFTER_VERIFY"]
        );
        assert_eq!(
            log.accepted.required_confirmations,
            plan.required_confirmations
        );
        assert_eq!(log.accepted.allowed_cleanup, plan.allowed_cleanup);

        // A plan that requires no confirmation rejects any unexpected one.
        let free = plan_for(
            &store,
            "game-b",
            JobAction::Backup,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        assert_eq!(
            store
                .accept(&free.plan_id, "request-2", &["CLEAR_LOCAL"], now)
                .unwrap_err()
                .code,
            ERR_CONFIRMATIONS_MISMATCH
        );
        assert!(
            store
                .accept(&free.plan_id, "request-2", NO_CONFIRMATIONS, now)
                .unwrap()
                .created
        );
    }

    #[test]
    fn expired_plans_are_rejected_for_new_acceptance_but_accepted_tasks_keep_their_identity() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"k": 1}),
            NO_CONFIRMATIONS,
            now,
        );
        let expires_at = plan.expires_at;
        assert_eq!(expires_at, now + Duration::minutes(5));

        // Boundary: `now == expiresAt` is already expired.
        let expired = store
            .accept(&plan.plan_id, "request-1", NO_CONFIRMATIONS, expires_at)
            .unwrap_err();
        assert_eq!(expired.code, ERR_PLAN_EXPIRED);
        assert_eq!(expired.next, "REPLAN");
        assert_eq!(store.list_tasks().unwrap().len(), 0);

        // One second earlier the same plan is still accepted.
        let accepted = store
            .accept(
                &plan.plan_id,
                "request-1",
                NO_CONFIRMATIONS,
                expires_at - Duration::seconds(1),
            )
            .unwrap();
        assert!(accepted.created);

        // The same request after expiry returns the original task, never a new request.
        let later = expires_at + Duration::minutes(5);
        let replay = store
            .accept(&plan.plan_id, "request-1", NO_CONFIRMATIONS, later)
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, accepted.task.task_id);

        // A brand-new request using a brand-new (unconsumed) expired plan is rejected.
        let plan2 = plan_for(
            &store,
            "game-b",
            JobAction::Backup,
            json!({}),
            &["REPLACE_LOCAL"],
            now,
        );
        let rejected = store
            .accept(&plan2.plan_id, "request-2", &["REPLACE_LOCAL"], later)
            .unwrap_err();
        assert_eq!(rejected.code, ERR_PLAN_EXPIRED);
        assert_eq!(
            store.get_request("request-2").unwrap_err().code,
            ERR_REQUEST_NOT_FOUND
        );

        // Explicit expiry is preserved.
        let mut explicit = CreatePlanInput::new("game-c", JobAction::Backup);
        explicit.expires_at = Some(now + Duration::hours(1));
        let explicit = store.create_plan(explicit, now).unwrap();
        assert_eq!(explicit.expires_at, now + Duration::hours(1));
    }

    #[test]
    fn another_request_is_busy_while_a_task_is_active_and_its_plan_is_not_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan1 = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"variant": 1}),
            NO_CONFIRMATIONS,
            now,
        );
        let first = accepts(&store, &plan1, "request-1", NO_CONFIRMATIONS, now);

        let plan2 = plan_for(
            &store,
            "game-a",
            JobAction::Backup,
            json!({"variant": 2}),
            &["REPLACE_LOCAL"],
            now,
        );
        let busy = store
            .accept(&plan2.plan_id, "request-2", &["REPLACE_LOCAL"], now)
            .unwrap_err();
        assert_eq!(busy.code, ERR_TASK_BUSY);
        assert_eq!(busy.task_id.as_deref(), Some(first.task.task_id.as_str()));
        assert_eq!(
            store.get_request("request-2").unwrap_err().code,
            ERR_REQUEST_NOT_FOUND
        );
        assert_eq!(store.list_tasks().unwrap().len(), 1);

        // Retry the same requestId+plan after the first task ends: the plan was not consumed.
        store
            .finish_task(
                &first.task.task_id,
                TaskOutcome::Succeeded,
                now + Duration::seconds(1),
            )
            .unwrap();
        let second = store
            .accept(
                &plan2.plan_id,
                "request-2",
                &["REPLACE_LOCAL"],
                now + Duration::seconds(2),
            )
            .unwrap();
        assert!(second.created);
        assert_ne!(second.task.task_id, first.task.task_id);
        assert_eq!(second.task.game_id, "game-a");
        assert_eq!(store.list_tasks().unwrap().len(), 2);
    }

    #[test]
    fn success_finish_requires_every_step_completed_and_failed_items_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
        let task_id = accepted.task.task_id.clone();

        store
            .begin_step(
                &task_id,
                "upload",
                "UPLOAD",
                Some(json!({"plannedBytes": 10})),
                now,
            )
            .unwrap();
        let refused = store
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_NOT_COMPLETE);
        let task = store.get_task(&task_id).unwrap();
        assert_eq!(task.state, TaskState::Running);
        assert!(task.result.is_none());

        // A completed step that reports failed items is not a success either.
        store
            .complete_step(
                &task_id,
                "upload",
                StepOutcome {
                    failed_items: vec!["part-1".to_owned()],
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        let refused = store
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_NOT_COMPLETE);
        assert_eq!(store.get_task(&task_id).unwrap().state, TaskState::Running);

        // Partial is allowed and stores the terminal result.
        let event = store
            .finish_task(&task_id, TaskOutcome::Partial, now)
            .unwrap();
        assert_eq!(event.state, TaskState::Finished);
        assert_eq!(event.error.as_ref().unwrap().code, "TASK_PARTIAL");
        assert_eq!(event.recoverable_error_code, None);
        let result = event.result.clone().unwrap();
        assert_eq!(result.completed_steps, vec!["upload"]);
        assert_eq!(result.failed_items, vec!["part-1"]);
    }

    #[test]
    fn finished_task_and_original_request_are_still_queryable_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let plan_id;
        let task_id;
        let request_before;
        let log_before;
        let result_before;
        {
            let store = open(&dir);
            let mut input = CreatePlanInput::new("game-a", JobAction::UndoClear);
            input.binding_id = Some("binding-a".to_owned());
            input.snapshot_id = Some("snapshot-a".to_owned());
            input.options = json!({"recoveryId": "recovery-1"});
            input.required_confirmations = vec!["CLEAR_LOCAL".to_owned()];
            input.allowed_cleanup = vec!["local/cache".to_owned()];
            let plan = store.create_plan(input, now).unwrap();
            plan_id = plan.plan_id.clone();
            let accepted = store
                .accept(&plan.plan_id, "request-1", &["CLEAR_LOCAL"], now)
                .unwrap();
            task_id = accepted.task.task_id.clone();
            store
                .begin_step(
                    &task_id,
                    "restore",
                    "RESTORE",
                    Some(json!({"files": 3})),
                    now,
                )
                .unwrap();
            store
                .complete_step(
                    &task_id,
                    "restore",
                    StepOutcome {
                        restored_files: 3,
                        launch_state: Some("READY".to_owned()),
                        ..StepOutcome::default()
                    },
                    now,
                )
                .unwrap();
            store
                .finish_task(&task_id, TaskOutcome::Succeeded, now)
                .unwrap();
            request_before = store.get_request("request-1").unwrap();
            log_before = store.get_task_log(&task_id).unwrap();
            result_before = log_before.task.result.clone().unwrap();
        }
        assert_eq!(log_before.task.state, TaskState::Finished);
        assert_eq!(result_before.completed_steps, vec!["restore"]);
        assert_eq!(result_before.restored_files, 3);
        assert_eq!(result_before.launch_state, "READY");

        let reopened = open(&dir);
        assert!(reopened.recover_after_restart().unwrap().is_empty());
        assert_eq!(reopened.get_request("request-1").unwrap(), request_before);
        assert_eq!(reopened.get_task(&task_id).unwrap(), log_before.task);
        assert_eq!(reopened.get_task_log(&task_id).unwrap(), log_before);
        assert_eq!(
            reopened.list_tasks().unwrap(),
            vec![log_before.task.clone()]
        );

        // The original task is not new work even long after plan expiry.
        let replay = reopened
            .accept(
                &plan_id,
                "request-1",
                NO_CONFIRMATIONS,
                now + Duration::hours(1),
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task_id);
        assert_eq!(replay.task.state, TaskState::Finished);
        assert_eq!(count_task_dirs(&dir), 1);

        let dir_path = task_dir(dir.path(), &task_id);
        assert!(dir_path.join("accepted.json").exists());
        assert!(dir_path.join("task.json").exists());
        let steps_text = fs::read_to_string(dir_path.join("steps.jsonl")).unwrap();
        assert_eq!(steps_text.lines().count(), 1);
        assert!(steps_text.contains("\"status\":\"COMPLETED\""));
        let accepted_value: Value =
            serde_json::from_slice(&fs::read(dir_path.join("accepted.json")).unwrap()).unwrap();
        assert_eq!(accepted_value["requestId"], json!("request-1"));
        assert_eq!(accepted_value["allowedCleanup"], json!(["local/cache"]));
        let task_value: Value =
            serde_json::from_slice(&fs::read(dir_path.join("task.json")).unwrap()).unwrap();
        assert_eq!(task_value["view"]["state"], json!("FINISHED"));
        assert_eq!(task_value["view"]["result"]["restoredFiles"], json!(3));
    }

    #[test]
    fn restart_after_step_intent_is_conservative_and_never_marks_success_or_retries() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let task_id;
        let steps_before;
        {
            let store = open(&dir);
            let plan = plan_for(
                &store,
                "game-a",
                JobAction::Offload,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
            task_id = accepted.task.task_id.clone();
            let event = store
                .begin_step(
                    &task_id,
                    "upload",
                    "UPLOAD",
                    Some(json!({"bytes": 512})),
                    now,
                )
                .unwrap();
            assert_eq!(event.state, TaskState::Running);
            assert_eq!(event.seq, 2);
            steps_before = store.get_task_log(&task_id).unwrap().steps;
            assert_eq!(steps_before.len(), 1);
            assert_eq!(steps_before[0].status, StepStatus::Intent);
            // Simulate the process dying here: drop without complete/fail, then reopen.
        }

        let reopened = open(&dir);
        let recovered_events = reopened.recover_after_restart().unwrap();
        assert_eq!(recovered_events.len(), 1);
        let event = &recovered_events[0];
        assert_eq!(event.task_id, task_id);
        assert_eq!(event.state, TaskState::Checking);
        assert_eq!(event.seq, 3);
        assert_eq!(
            event.recoverable_error_code.as_deref(),
            Some(RECOVERY_STEP_OUTCOME_UNKNOWN)
        );
        assert!(event.result.is_none());
        assert_eq!(
            event.error.as_ref().unwrap().code,
            RECOVERY_STEP_OUTCOME_UNKNOWN
        );
        let log = reopened.get_task_log(&task_id).unwrap();
        assert_eq!(log.task.state, TaskState::Checking);
        assert_eq!(log.task.result, None);
        assert_eq!(log.task.seq, 3);
        assert_eq!(
            log.steps, steps_before,
            "the open intent must remain exactly as recorded"
        );
        assert!(reopened.recover_after_restart().unwrap().is_empty());

        // Another restart neither bumps the seq nor retries the open step.
        drop(reopened);
        let reopened_again = open(&dir);
        assert!(reopened_again.recover_after_restart().unwrap().is_empty());
        let log_again = reopened_again.get_task_log(&task_id).unwrap();
        assert_eq!(log_again.task.seq, 3);
        assert_eq!(log_again.task.state, TaskState::Checking);
        assert_eq!(log_again.steps, steps_before);

        // Only an explicit caller verification may record the real result.
        let completed = reopened_again
            .complete_step(
                &task_id,
                "upload",
                StepOutcome {
                    removed_bytes: 0,
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(completed.state, TaskState::Checking);
        let finished = reopened_again
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap();
        assert_eq!(finished.state, TaskState::Finished);
        assert_eq!(finished.result.unwrap().completed_steps, vec!["upload"]);
    }

    #[test]
    fn restart_with_completed_step_but_no_terminal_record_enters_checking() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let task_id;
        {
            let store = open(&dir);
            let plan = plan_for(
                &store,
                "game-a",
                JobAction::Backup,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
            task_id = accepted.task.task_id.clone();
            store
                .begin_step(&task_id, "pack", "PACK", None, now)
                .unwrap();
            store
                .complete_step(
                    &task_id,
                    "pack",
                    StepOutcome {
                        retained_items: vec!["snapshot:s1".to_owned()],
                        ..StepOutcome::default()
                    },
                    now,
                )
                .unwrap();
            let before = store.get_task(&task_id).unwrap();
            assert_eq!(before.state, TaskState::Running);
            assert_eq!(before.seq, 3);
            assert!(before.result.is_none());
        }
        let reopened = open(&dir);
        let events = reopened.recover_after_restart().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].state, TaskState::Checking);
        assert_eq!(events[0].seq, 4);
        assert_eq!(
            events[0].recoverable_error_code.as_deref(),
            Some(RECOVERY_TASK_INTERRUPTED)
        );
        let log = reopened.get_task_log(&task_id).unwrap();
        assert!(log.task.result.is_none());
        assert_eq!(log.steps[0].status, StepStatus::Completed);
        assert_eq!(
            log.recoverable_error_code.as_deref(),
            Some(RECOVERY_TASK_INTERRUPTED)
        );

        // A task that was still ACCEPTED at shutdown becomes CHECKING too, and replaying
        // the original request returns that same task instead of creating a new one.
        let dir2 = tempfile::tempdir().unwrap();
        let (task2, plan2);
        {
            let store = open(&dir2);
            plan2 = plan_for(
                &store,
                "game-b",
                JobAction::Backup,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            let first = accepts(&store, &plan2, "request-2", NO_CONFIRMATIONS, now);
            task2 = first.task.task_id.clone();
        }
        let reopened2 = open(&dir2);
        assert_eq!(
            reopened2.get_task(&task2).unwrap().state,
            TaskState::Checking
        );
        let events2 = reopened2.recover_after_restart().unwrap();
        assert_eq!(events2.len(), 1);
        assert_eq!(
            events2[0].recoverable_error_code.as_deref(),
            Some(RECOVERY_TASK_INTERRUPTED)
        );
        let replay = reopened2
            .accept(
                &plan2.plan_id,
                "request-2",
                NO_CONFIRMATIONS,
                now + Duration::hours(1),
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task2);
    }

    #[test]
    fn restart_during_rollback_waits_for_user_and_keeps_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let task_id;
        {
            let store = open(&dir);
            let plan = plan_for(
                &store,
                "game-a",
                JobAction::Offload,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
            task_id = accepted.task.task_id.clone();
            store
                .begin_step(&task_id, "upload", "UPLOAD", None, now)
                .unwrap();
            let rollback = store
                .transition_state(&task_id, TaskState::RollingBack, now)
                .unwrap();
            assert_eq!(rollback.state, TaskState::RollingBack);
            assert_eq!(rollback.seq, 3);
        }
        let reopened = open(&dir);
        let events = reopened.recover_after_restart().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].state, TaskState::WaitingUser);
        assert_eq!(events[0].seq, 4);
        assert_eq!(
            events[0].recoverable_error_code.as_deref(),
            Some(RECOVERY_ROLLBACK_INTERRUPTED)
        );
        assert!(events[0].result.is_none());
        let log = reopened.get_task_log(&task_id).unwrap();
        assert_eq!(log.task.state, TaskState::WaitingUser);
        assert_eq!(log.steps[0].status, StepStatus::Intent);

        // A second restart leaves the waiting task exactly where it is.
        drop(reopened);
        let reopened_again = open(&dir);
        assert!(reopened_again.recover_after_restart().unwrap().is_empty());
        let again = reopened_again.get_task(&task_id).unwrap();
        assert_eq!(again.state, TaskState::WaitingUser);
        assert_eq!(again.seq, 4);
    }

    #[test]
    fn failed_accept_writes_leave_the_plan_unconsumed_and_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"k": 1}),
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );

        // A task-file write failure creates nothing.
        store.inject_write_fault(WriteFault::Task);
        let err = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY"],
                now,
            )
            .unwrap_err();
        assert_eq!(err.code, ERR_JOBS_IO);
        assert_eq!(store.list_tasks().unwrap().len(), 0);
        assert_eq!(
            store.get_request("request-1").unwrap_err().code,
            ERR_REQUEST_NOT_FOUND
        );
        assert_eq!(count_task_dirs(&dir), 0);

        // An index write failure after task files were written cleans the uncommitted dir.
        store.inject_write_fault(WriteFault::Index);
        let err = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY"],
                now,
            )
            .unwrap_err();
        assert_eq!(err.code, ERR_JOBS_IO);
        assert_eq!(store.list_tasks().unwrap().len(), 0);
        assert_eq!(
            store.get_request("request-1").unwrap_err().code,
            ERR_REQUEST_NOT_FOUND
        );
        assert_eq!(
            count_task_dirs(&dir),
            0,
            "uncommitted task directory must be cleaned up"
        );

        // The failed attempts consumed neither the plan nor the request key.
        let accepted = store
            .accept(
                &plan.plan_id,
                "request-1",
                &["REMOVE_LOCAL_AFTER_VERIFY"],
                now,
            )
            .unwrap();
        assert!(accepted.created);
        assert_eq!(store.list_tasks().unwrap().len(), 1);
        assert_eq!(count_task_dirs(&dir), 1);

        // A plan write failure also leaves no in-memory plan behind.
        store.inject_write_fault(WriteFault::Plan);
        let err = store
            .create_plan(CreatePlanInput::new("game-b", JobAction::Backup), now)
            .unwrap_err();
        assert_eq!(err.code, ERR_JOBS_IO);
    }

    #[test]
    fn failed_log_writes_cannot_advance_the_task_or_mark_success() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
        let task_id = accepted.task.task_id.clone();
        store
            .begin_step(
                &task_id,
                "upload",
                "UPLOAD",
                Some(json!({"bytes": 512})),
                now,
            )
            .unwrap();
        let before_step = store.get_task_log(&task_id).unwrap();

        // Failure while recording the step result leaves memory and disk unchanged.
        store.inject_write_fault(WriteFault::Task);
        let err = store
            .complete_step(
                &task_id,
                "upload",
                StepOutcome {
                    removed_bytes: 10,
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap_err();
        assert_eq!(err.code, ERR_JOBS_IO);
        assert_eq!(store.get_task_log(&task_id).unwrap(), before_step);

        // After the consumed fault the same call succeeds.
        let completed = store
            .complete_step(
                &task_id,
                "upload",
                StepOutcome {
                    removed_bytes: 10,
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(completed.seq, 3);
        assert_eq!(completed.state, TaskState::Running);

        // Failure while committing terminal success leaves the task non-terminal.
        let before_finish = store.get_task_log(&task_id).unwrap();
        store.inject_write_fault(WriteFault::Task);
        let err = store
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap_err();
        assert_eq!(err.code, ERR_JOBS_IO);
        assert_eq!(store.get_task_log(&task_id).unwrap(), before_finish);
        let still = store.get_task(&task_id).unwrap();
        assert_eq!(still.state, TaskState::Running);
        assert!(still.result.is_none());

        // A restart after the failed success write must not see success either.
        drop(store);
        let reopened = open(&dir);
        let recovered = reopened.get_task(&task_id).unwrap();
        assert_eq!(recovered.state, TaskState::Checking);
        assert!(recovered.result.is_none());
        assert_eq!(recovered.seq, 4);
        let finished = reopened
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap();
        assert_eq!(finished.state, TaskState::Finished);
        assert_eq!(finished.result.unwrap().removed_bytes, 10);
    }

    #[test]
    fn seq_is_strictly_increasing_across_phases_and_events_use_camel_case_contract() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({"k": 1}),
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );
        let accepted = accepts(
            &store,
            &plan,
            "request-1",
            &["REMOVE_LOCAL_AFTER_VERIFY"],
            now,
        );
        let task_id = accepted.task.task_id.clone();
        assert_eq!(accepted.task.seq, 1);

        // Invalid progress is rejected without allocating a seq.
        let err = store
            .update_progress(&task_id, "PREPARING", 101, 100, now)
            .unwrap_err();
        assert_eq!(err.code, ERR_INVALID_INPUT);
        assert_eq!(store.get_task(&task_id).unwrap().seq, 1);

        let mut events: Vec<TaskChangedEvent> = Vec::new();
        events.push(
            store
                .update_progress(&task_id, "PREPARING", 0, 100, now)
                .unwrap(),
        );
        events.push(
            store
                .update_progress(&task_id, "PREPARING", 25, 100, now)
                .unwrap(),
        );
        events.push(
            store
                .transition_state(&task_id, TaskState::Checking, now)
                .unwrap(),
        );
        events.push(
            store
                .update_progress(&task_id, "VERIFYING", 0, 100, now)
                .unwrap(),
        );
        events.push(
            store
                .transition_state(&task_id, TaskState::Running, now)
                .unwrap(),
        );
        events.push(
            store
                .begin_step(
                    &task_id,
                    "upload",
                    "UPLOAD",
                    Some(json!({"bytes": 512})),
                    now,
                )
                .unwrap(),
        );
        events.push(
            store
                .update_progress(&task_id, "UPLOADING", 0, 512, now)
                .unwrap(),
        );
        events.push(
            store
                .update_progress(&task_id, "UPLOADING", 512, 512, now)
                .unwrap(),
        );
        events.push(
            store
                .complete_step(
                    &task_id,
                    "upload",
                    StepOutcome {
                        removed_bytes: 256,
                        retained_items: vec!["keep".to_owned()],
                        ..StepOutcome::default()
                    },
                    now,
                )
                .unwrap(),
        );
        events.push(
            store
                .finish_task(&task_id, TaskOutcome::Succeeded, now)
                .unwrap(),
        );

        assert_eq!(events.len(), 10);
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event.seq, index as u64 + 2, "seq gap at event {index}");
            assert_eq!(event.task_id, task_id);
            assert_eq!(event.request_id, "request-1");
            assert_eq!(event.game_id, "game-a");
            assert_eq!(event.binding_id.as_deref(), Some("binding-a"));
            assert_eq!(event.snapshot_id.as_deref(), Some("snapshot-a"));
            assert_eq!(event.action, "OFFLOAD");
        }
        assert_eq!(events[2].state, TaskState::Checking);
        assert_eq!(events[3].state, TaskState::Checking);
        let verifying = events[3].progress.as_ref().unwrap();
        assert_eq!(verifying.phase, "VERIFYING");
        assert_eq!(verifying.completed_bytes, 0, "bytes restart per phase");
        assert_eq!(verifying.total_bytes, 100);
        assert_eq!(events[4].state, TaskState::Running);
        assert_eq!(events[8].state, TaskState::Running);

        let finished = events.last().unwrap();
        assert_eq!(finished.state, TaskState::Finished);
        assert_eq!(finished.task_view(), store.get_task(&task_id).unwrap());
        let value = serde_json::to_value(finished).unwrap();
        for key in [
            "taskId",
            "requestId",
            "gameId",
            "bindingId",
            "snapshotId",
            "action",
            "state",
            "seq",
            "progress",
            "error",
            "result",
            "recoverableErrorCode",
        ] {
            assert!(value.get(key).is_some(), "missing event key {key}");
        }
        assert_eq!(value["state"], json!("FINISHED"));
        assert_eq!(value["seq"], json!(11));
        assert_eq!(value["progress"]["phase"], json!("UPLOADING"));
        assert_eq!(value["progress"]["completedBytes"], json!(512));
        assert_eq!(value["progress"]["totalBytes"], json!(512));
        assert_eq!(value["result"]["completedSteps"], json!(["upload"]));
        assert_eq!(value["result"]["retainedItems"], json!(["keep"]));
        assert_eq!(value["result"]["failedItems"], json!([]));
        assert_eq!(value["result"]["removedBytes"], json!(256));
        assert_eq!(value["result"]["restoredFiles"], json!(0));
        assert_eq!(value["result"]["launchState"], json!(""));
        assert_eq!(value["recoverableErrorCode"], json!(null));

        // Terminal tasks reject further progress and never allocate another seq.
        assert!(store.update_progress(&task_id, "LATE", 0, 1, now).is_err());
        assert_eq!(store.get_task(&task_id).unwrap().seq, 11);
    }

    #[test]
    fn terminal_result_aggregates_all_step_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::RestoreAndLaunch,
            json!({"launch": true}),
            &["REPLACE_LOCAL"],
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", &["REPLACE_LOCAL"], now);
        let task_id = accepted.task.task_id.clone();

        store
            .begin_step(
                &task_id,
                "restore",
                "RESTORE",
                Some(json!({"files": 3})),
                now,
            )
            .unwrap();
        store
            .complete_step(
                &task_id,
                "restore",
                StepOutcome {
                    restored_files: 3,
                    retained_items: vec!["save:slot-1".to_owned()],
                    launch_state: Some("WAITING_LAUNCH".to_owned()),
                    detail: Some(json!({"verified": true})),
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        store
            .begin_step(
                &task_id,
                "cleanup",
                "CLEAN_LOCAL",
                Some(json!({"items": 2})),
                now,
            )
            .unwrap();
        store
            .complete_step(
                &task_id,
                "cleanup",
                StepOutcome {
                    removed_bytes: 2048,
                    retained_items: vec!["cache:keep".to_owned()],
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        store
            .begin_step(&task_id, "launch", "LAUNCH", None, now)
            .unwrap();
        store
            .complete_step(
                &task_id,
                "launch",
                StepOutcome {
                    launch_state: Some("STARTED".to_owned()),
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();

        let finished = store
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap();
        assert_eq!(finished.state, TaskState::Finished);
        assert!(finished.error.is_none());
        assert_eq!(
            finished.result,
            Some(TaskResult {
                completed_steps: vec![
                    "restore".to_owned(),
                    "cleanup".to_owned(),
                    "launch".to_owned()
                ],
                retained_items: vec!["save:slot-1".to_owned(), "cache:keep".to_owned()],
                failed_items: vec![],
                removed_bytes: 2048,
                restored_files: 3,
                launch_state: "STARTED".to_owned(),
            })
        );
        let log = store.get_task_log(&task_id).unwrap();
        assert_eq!(log.task.result, finished.result);
        assert_eq!(log.steps.len(), 3);
        assert!(log
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed && step.finished_seq.is_some()));
    }

    #[test]
    fn partial_finish_records_failed_items_and_a_failed_step_stays_visible() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
        let task_id = accepted.task.task_id.clone();

        store
            .begin_step(&task_id, "upload", "UPLOAD", None, now)
            .unwrap();
        store
            .complete_step(
                &task_id,
                "upload",
                StepOutcome {
                    retained_items: vec!["cloud:pack".to_owned()],
                    removed_bytes: 10,
                    ..StepOutcome::default()
                },
                now,
            )
            .unwrap();
        store
            .begin_step(&task_id, "remove", "REMOVE_LOCAL", None, now)
            .unwrap();

        let event = store
            .fail_step_with(
                &task_id,
                "remove",
                StepOutcome {
                    retained_items: vec!["save:locked".to_owned()],
                    failed_items: vec!["save:locked".to_owned()],
                    removed_bytes: 5,
                    ..StepOutcome::default()
                },
                ApiError::new("FILE_LOCKED", "文件被占用", "CLOSE_GAME"),
                now,
            )
            .unwrap();
        assert_eq!(event.state, TaskState::WaitingUser);
        assert_eq!(event.error.as_ref().unwrap().code, "FILE_LOCKED");
        assert_eq!(
            event.error.as_ref().unwrap().task_id.as_deref(),
            Some(task_id.as_str())
        );
        assert_eq!(event.recoverable_error_code.as_deref(), Some("FILE_LOCKED"));
        assert!(event.result.is_none());

        // A failed step can never be finished as success.
        let refused = store
            .finish_task(&task_id, TaskOutcome::Succeeded, now)
            .unwrap_err();
        assert_eq!(refused.code, ERR_TASK_NOT_COMPLETE);
        assert_eq!(
            store.get_task(&task_id).unwrap().state,
            TaskState::WaitingUser
        );

        let finished = store
            .finish_task(&task_id, TaskOutcome::Partial, now)
            .unwrap();
        assert_eq!(finished.state, TaskState::Finished);
        let error = finished.error.as_ref().unwrap();
        assert_eq!(error.code, "FILE_LOCKED");
        assert_eq!(error.task_id.as_deref(), Some(task_id.as_str()));
        assert_eq!(finished.recoverable_error_code, None);
        assert_eq!(
            finished.result,
            Some(TaskResult {
                completed_steps: vec!["upload".to_owned()],
                retained_items: vec!["cloud:pack".to_owned(), "save:locked".to_owned()],
                failed_items: vec!["save:locked".to_owned()],
                removed_bytes: 15,
                restored_files: 0,
                launch_state: String::new(),
            })
        );
        let log = store.get_task_log(&task_id).unwrap();
        assert_eq!(log.steps.len(), 2);
        assert_eq!(log.steps[1].status, StepStatus::Failed);
        assert_eq!(log.steps[1].error.as_ref().unwrap().code, "FILE_LOCKED");
        assert_eq!(log.steps[0].status, StepStatus::Completed);
    }

    #[test]
    fn double_step_results_and_unknown_steps_are_rejected_without_seq_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
        let task_id = accepted.task.task_id.clone();
        store
            .begin_step(&task_id, "upload", "UPLOAD", None, now)
            .unwrap();
        let seq_before = store.get_task(&task_id).unwrap().seq;

        assert_eq!(
            store
                .begin_step(&task_id, "upload", "UPLOAD", None, now)
                .unwrap_err()
                .code,
            ERR_STEP_CONFLICT
        );
        assert_eq!(
            store
                .complete_step(&task_id, "missing", StepOutcome::default(), now)
                .unwrap_err()
                .code,
            ERR_STEP_NOT_FOUND
        );
        assert_eq!(
            store
                .complete_step(&task_id, "upload", StepOutcome::default(), now)
                .unwrap()
                .seq,
            seq_before + 1
        );
        assert_eq!(
            store
                .complete_step(&task_id, "upload", StepOutcome::default(), now)
                .unwrap_err()
                .code,
            ERR_STEP_CONFLICT
        );
        assert_eq!(
            store
                .fail_step(&task_id, "upload", ApiError::new("E", "m", "N"), now)
                .unwrap_err()
                .code,
            ERR_STEP_CONFLICT
        );
        assert_eq!(store.get_task(&task_id).unwrap().seq, seq_before + 1);
    }

    #[test]
    fn snapshot_state_and_the_explicit_interrupt_entry_are_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let task_id;
        {
            let store = open(&dir);
            let plan = plan_for(
                &store,
                "game-a",
                JobAction::Restore,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
            task_id = accepted.task.task_id.clone();
            let event = store
                .record_snapshot_state(
                    &task_id,
                    json!({"localFiles": 2, "cloudFiles": 2, "volumeFreeBytes": 1024}),
                    now,
                )
                .unwrap();
            assert_eq!(event.seq, 2);
            let log = store.get_task_log(&task_id).unwrap();
            assert_eq!(
                log.snapshot_state,
                Some(json!({"localFiles": 2, "cloudFiles": 2, "volumeFreeBytes": 1024}))
            );

            let interrupted = store.mark_interrupted(&task_id, now).unwrap();
            assert_eq!(interrupted.state, TaskState::Checking);
            assert_eq!(interrupted.seq, 3);
            assert_eq!(
                interrupted.recoverable_error_code.as_deref(),
                Some(RECOVERY_TASK_INTERRUPTED)
            );
            assert!(interrupted.result.is_none());

            // Beginning a step while CHECKING records the intent but stays in CHECKING;
            // the caller explicitly transitions to RUNNING when verification is done.
            let began = store
                .begin_step(
                    &task_id,
                    "verify",
                    "VERIFY",
                    Some(json!({"planned": ["a", "b"]})),
                    now,
                )
                .unwrap();
            assert_eq!(began.state, TaskState::Checking);
            assert_eq!(began.seq, 4);
            let again = store.mark_interrupted(&task_id, now).unwrap();
            assert_eq!(again.seq, 5);
            assert_eq!(
                again.recoverable_error_code.as_deref(),
                Some(RECOVERY_STEP_OUTCOME_UNKNOWN)
            );
        }

        // CHECKING is already conservative: opening does not bump or rewrite it.
        let reopened = open(&dir);
        assert!(reopened.recover_after_restart().unwrap().is_empty());
        let log = reopened.get_task_log(&task_id).unwrap();
        assert_eq!(log.task.state, TaskState::Checking);
        assert_eq!(log.task.seq, 5);
        assert_eq!(log.task.result, None);
        assert_eq!(log.steps.len(), 1);
        assert_eq!(log.steps[0].status, StepStatus::Intent);
        assert_eq!(
            log.snapshot_state,
            Some(json!({"localFiles": 2, "cloudFiles": 2, "volumeFreeBytes": 1024}))
        );
    }

    #[test]
    fn concurrent_progress_updates_are_serialized_with_unique_monotonic_seq() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(open(&dir));
        let now = t0();
        let plan = plan_for(
            &store,
            "game-a",
            JobAction::Offload,
            json!({}),
            NO_CONFIRMATIONS,
            now,
        );
        let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
        let task_id = accepted.task.task_id.clone();
        store
            .begin_step(&task_id, "upload", "UPLOAD", None, now)
            .unwrap();

        let mut handles = Vec::new();
        for worker in 0..4u64 {
            let store = Arc::clone(&store);
            let task_id = task_id.clone();
            handles.push(std::thread::spawn(move || {
                let mut events = Vec::new();
                for tick in 0..25u64 {
                    let value = worker * 25 + tick + 1;
                    events.push(
                        store
                            .update_progress(&task_id, "UPLOADING", value, 100, now)
                            .expect("progress update"),
                    );
                }
                events
            }));
        }
        let mut events = Vec::new();
        for handle in handles {
            events.extend(handle.join().expect("worker join"));
        }
        events.sort_by_key(|event| event.seq);
        assert_eq!(events.len(), 100);
        let seqs: Vec<u64> = events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, (3..=102).collect::<Vec<u64>>());
        let log = store.get_task_log(&task_id).unwrap();
        assert_eq!(log.task.state, TaskState::Running);
        assert_eq!(log.task.seq, 102);
        assert_eq!(log.steps.len(), 1);
        let last_progress = events.last().unwrap().progress.as_ref().unwrap();
        assert_eq!(
            log.task.progress.as_ref().unwrap().completed_bytes,
            last_progress.completed_bytes
        );
    }

    #[test]
    fn orphans_from_an_uncommitted_accept_are_quarantined_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let now = t0();
        let task_id;
        let plan_id;
        {
            let store = open(&dir);
            let plan = plan_for(
                &store,
                "game-a",
                JobAction::Backup,
                json!({}),
                NO_CONFIRMATIONS,
                now,
            );
            plan_id = plan.plan_id.clone();
            let accepted = accepts(&store, &plan, "request-1", NO_CONFIRMATIONS, now);
            task_id = accepted.task.task_id.clone();
        }
        // State a crash leaves after writing task files but before the index commit: a
        // complete task-* directory that no index entry references.
        let jobs = dir.path().join("jobs");
        let orphan = jobs.join("task-orphan-1");
        fs::create_dir_all(&orphan).unwrap();
        for name in ["accepted.json", "task.json", "steps.jsonl"] {
            fs::copy(jobs.join(&task_id).join(name), orphan.join(name)).unwrap();
        }

        let reopened = open(&dir);
        let tasks = reopened.list_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task_id, task_id);
        assert_eq!(tasks[0].state, TaskState::Checking);
        assert!(!jobs.join("task-orphan-1").exists());
        assert!(jobs
            .join("orphaned")
            .join("task-orphan-1")
            .join("task.json")
            .exists());
        assert_eq!(
            reopened.get_task("task-orphan-1").unwrap_err().code,
            ERR_TASK_NOT_FOUND
        );
        // The orphan never became an accepted task and did not consume the plan.
        let replay = reopened
            .accept(
                &plan_id,
                "request-1",
                NO_CONFIRMATIONS,
                now + Duration::minutes(1),
            )
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.task.task_id, task_id);
    }

    #[test]
    fn ipc_inputs_send_sync_and_event_conversion_follow_the_contract() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<JobStore>();

        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let now = t0();
        let plan = store
            .create_plan(CreatePlanInput::new("game-a", JobAction::ClearLocal), now)
            .unwrap();
        let input: AcceptInput = serde_json::from_value(json!({
            "planId": plan.plan_id,
            "requestId": "request-1",
            "confirmations": NO_CONFIRMATIONS,
        }))
        .unwrap();
        assert_eq!(input.confirmations, Vec::<String>::new());
        let accepted = store.accept_with(input, now).unwrap();
        assert!(accepted.created);

        let value = serde_json::to_value(&accepted).unwrap();
        for key in ["task", "requestId", "originalRequestId", "created"] {
            assert!(value.get(key).is_some(), "missing accept key {key}");
        }
        assert_eq!(value["task"]["taskId"], json!(accepted.task.task_id));
        assert_eq!(value["task"]["state"], json!("ACCEPTED"));

        // The initial task can directly become a taskChanged payload.
        let event = TaskChangedEvent::from_task_view(&accepted.task);
        assert_eq!(event.seq, 1);
        assert_eq!(event.state, TaskState::Accepted);
        assert_eq!(event.task_view(), accepted.task);
        assert_eq!(SerdeRoundtrip::accept(&accepted), accepted);

        let request = store.get_request("request-1").unwrap();
        let value = serde_json::to_value(&request).unwrap();
        for key in [
            "requestId",
            "planId",
            "taskId",
            "originalRequestId",
            "fingerprint",
            "gameId",
            "action",
            "bindingId",
            "snapshotId",
            "options",
            "acceptedAt",
        ] {
            assert!(value.get(key).is_some(), "missing request key {key}");
        }
        assert_eq!(value["action"], json!("CLEAR_LOCAL"));
    }

    /// Tiny serde round-trip helper kept local to the contract test.
    struct SerdeRoundtrip;

    impl SerdeRoundtrip {
        fn accept(value: &AcceptResult) -> AcceptResult {
            let bytes = serde_json::to_vec(value).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
    }
}
