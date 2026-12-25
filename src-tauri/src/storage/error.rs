use std::fmt;
use std::time::Duration;

/// 网盘层失败的一级分类。调用方只根据 `kind` 决定是否可重试、是否要授权、
/// 是否必须保留本地数据；`code` 与 `next` 是稳定的机器可读提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageErrorKind {
    /// 只读操作在一次尝试中遇到瞬时失败。只有只读请求可以自动重试。
    Retryable,
    /// 请求被明确拒绝或本地约束不满足，重试不会改变结果。
    NonRetryable,
    /// 写请求的响应丢失，无法证明写入未发生；不得自动重发或换名。
    UnknownOutcome,
    /// 凭据缺失、失效或被拒绝，需要用户重新授权。
    AuthRequired,
    /// 服务端拒绝访问，或目标路径越出绑定前缀。
    Forbidden,
    /// 完整回读的长度、SHA-256 或（已提供时）ETag 不匹配。
    IntegrityMismatch,
    /// 网盘空间或配额不足。
    QuotaExceeded,
    /// 被限流；应尊重 `retry_after`。
    RateLimited,
}

/// 统一的存储错误。所有面向人的文本都是静态文案，绝不包含服务端响应体、
/// 请求头或凭证；因此 Display/Debug 可以安全写入诊断日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError {
    kind: StorageErrorKind,
    code: &'static str,
    message: &'static str,
    next: &'static str,
    http_status: Option<u16>,
    retry_after: Option<Duration>,
}

impl StorageError {
    pub(crate) fn new(
        kind: StorageErrorKind,
        code: &'static str,
        message: &'static str,
        next: &'static str,
    ) -> Self {
        Self {
            kind,
            code,
            message,
            next,
            http_status: None,
            retry_after: None,
        }
    }

    pub(crate) fn non_retryable(code: &'static str, message: &'static str) -> Self {
        Self::new(StorageErrorKind::NonRetryable, code, message, "STOP")
    }

    pub(crate) fn retryable(code: &'static str, message: &'static str) -> Self {
        Self::new(
            StorageErrorKind::Retryable,
            code,
            message,
            "RETRY_READ_ONLY",
        )
    }

    pub(crate) fn unknown_outcome(code: &'static str, message: &'static str) -> Self {
        Self::new(
            StorageErrorKind::UnknownOutcome,
            code,
            message,
            "RECHECK_ORIGINAL_PATH",
        )
    }

    pub(crate) fn auth_required(code: &'static str, message: &'static str) -> Self {
        Self::new(StorageErrorKind::AuthRequired, code, message, "REAUTHORIZE")
    }

    pub(crate) fn forbidden(code: &'static str, message: &'static str) -> Self {
        Self::new(StorageErrorKind::Forbidden, code, message, "STOP")
    }

    pub(crate) fn integrity(code: &'static str, message: &'static str) -> Self {
        Self::new(
            StorageErrorKind::IntegrityMismatch,
            code,
            message,
            "DO_NOT_RELEASE_LOCAL_DATA",
        )
    }

    pub(crate) fn quota(code: &'static str, message: &'static str) -> Self {
        Self::new(
            StorageErrorKind::QuotaExceeded,
            code,
            message,
            "FREE_SPACE_OR_CHOOSE_ANOTHER_STORAGE",
        )
    }

    pub(crate) fn rate_limited(
        code: &'static str,
        message: &'static str,
        retry_after: Option<Duration>,
    ) -> Self {
        Self::new(
            StorageErrorKind::RateLimited,
            code,
            message,
            "WAIT_FOR_RETRY_AFTER",
        )
        .with_retry_after(retry_after)
    }

    pub(crate) fn with_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub(crate) fn with_retry_after(mut self, retry_after: Option<Duration>) -> Self {
        if retry_after.is_some() {
            self.retry_after = retry_after;
        }
        self
    }

    pub fn kind(&self) -> StorageErrorKind {
        self.kind
    }

    /// 稳定的机器可读错误码，例如 `AUTH_REQUIRED`、`READBACK_MISMATCH`。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 静态、安全的中文说明；不包含服务端正文。
    pub fn message(&self) -> &'static str {
        self.message
    }

    /// 给任务层/UI 的下一步提示，不参与安全判断。
    pub fn next(&self) -> &'static str {
        self.next
    }

    pub fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// 服务端限流提示或退避建议，仅作提示。
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// 仅 `Retryable` 为真。`RateLimited` 应单独按 `retry_after` 处理；
    /// 无论该值如何，本模块都不会自动重试写请求。
    pub fn is_retryable(&self) -> bool {
        self.kind == StorageErrorKind::Retryable
    }

    pub fn requires_reauthorization(&self) -> bool {
        self.kind == StorageErrorKind::AuthRequired
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "storage error [{}:{}]", self.kind_label(), self.code)?;
        if let Some(status) = self.http_status {
            write!(f, " HTTP {status}")?;
        }
        write!(f, ": {}", self.message)
    }
}

impl StorageError {
    fn kind_label(&self) -> &'static str {
        match self.kind {
            StorageErrorKind::Retryable => "retryable",
            StorageErrorKind::NonRetryable => "non_retryable",
            StorageErrorKind::UnknownOutcome => "unknown_outcome",
            StorageErrorKind::AuthRequired => "auth_required",
            StorageErrorKind::Forbidden => "forbidden",
            StorageErrorKind::IntegrityMismatch => "integrity_mismatch",
            StorageErrorKind::QuotaExceeded => "quota_exceeded",
            StorageErrorKind::RateLimited => "rate_limited",
        }
    }
}

impl std::error::Error for StorageError {}

pub type StorageResult<T> = Result<T, StorageError>;
