use serde::{Deserialize, Serialize};
use std::fmt;

/// 业务失败。`code` 与 `next` 是前端判断按钮的依据，`message` 只用于展示。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub next: String,
    pub task_id: Option<String>,
}

impl ApiError {
    pub fn new(code: &str, message: impl Into<String>, next: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            next: next.to_owned(),
            task_id: None,
        }
    }

    pub fn with_task_id(mut self, task_id: Option<String>) -> Self {
        self.task_id = task_id;
        self
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

pub type AppResult<T> = Result<T, ApiError>;

/// 统一响应：成功只有 `{ ok: true, data }`，失败只有 `{ ok: false, error }`。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum ApiResponse<T> {
    Success { ok: bool, data: T },
    Failure { ok: bool, error: ApiError },
}

impl<T> ApiResponse<T> {
    pub fn success(data: T) -> Self {
        Self::Success { ok: true, data }
    }

    pub fn failure(error: ApiError) -> Self {
        Self::Failure { ok: false, error }
    }

    pub fn from_result(result: AppResult<T>) -> Self {
        match result {
            Ok(data) => Self::success(data),
            Err(error) => Self::failure(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serializes_success_branch_without_error_field() {
        let response = ApiResponse::success(json!({ "value": 7 }));
        let value = serde_json::to_value(response).expect("serialize success");
        assert_eq!(value, json!({ "ok": true, "data": { "value": 7 } }));
        assert!(value.get("error").is_none());
    }

    #[test]
    fn serializes_failure_branch_with_all_error_fields() {
        let response: ApiResponse<()> = ApiResponse::failure(
            ApiError::new("ROOT_FORBIDDEN", "不能登记此目录", "CHOOSE_ANOTHER")
                .with_task_id(Some("task-9".to_owned())),
        );
        let value = serde_json::to_value(response).expect("serialize failure");
        assert_eq!(
            value,
            json!({
                "ok": false,
                "error": {
                    "code": "ROOT_FORBIDDEN",
                    "message": "不能登记此目录",
                    "next": "CHOOSE_ANOTHER",
                    "taskId": "task-9"
                }
            })
        );
        assert!(value.get("data").is_none());
    }

    #[test]
    fn maps_result_to_both_branches() {
        let ok: ApiResponse<u32> = ApiResponse::from_result(Ok(3));
        assert_eq!(
            serde_json::to_value(ok).unwrap(),
            json!({ "ok": true, "data": 3 })
        );

        let err: ApiResponse<u32> = ApiResponse::from_result(Err(ApiError::new("E", "m", "N")));
        let value = serde_json::to_value(err).unwrap();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["error"]["taskId"], json!(null));
    }
}
