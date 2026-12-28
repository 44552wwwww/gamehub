use std::fmt;
use std::io::{self, Read, Write};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use super::config::parse_loopback_request_url;

/// 建连超时：10 秒（规范“网络行为策略”）。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 连续无数据超时：60 秒。它是每一次读取的空闲时限，不是整请求总时限；
/// 只要持续有数据，大文件下载/上传可以超过 60 秒。
pub const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 只实现了缓冲 `send` 的旧 Transport 在流式方法上的兜底上限。超过这个大小的
/// 流式请求会被明确拒绝，而不是把整个对象读进内存。
pub const MAX_BUFFERED_STREAM_FALLBACK: u64 = 8 * 1024 * 1024;

const STREAM_CHUNK_SIZE: usize = 64 * 1024;
/// Suggested initial request spacing. Not a documented Quark limit — tune with tests.
const REQUEST_SPACING: Duration = Duration::from_millis(500);

static COOLDOWN_LISTENER: OnceLock<Box<dyn Fn(u64) + Send + Sync>> = OnceLock::new();
pub(crate) fn on_cooldown(listener: impl Fn(u64) + Send + Sync + 'static) {
    let _ = COOLDOWN_LISTENER.set(Box::new(listener));
}

struct RequestSchedule {
    next_allowed: Option<Instant>,
    cooldown_until: Option<Instant>,
    consecutive_limits: u32,
}

impl RequestSchedule {
    fn new() -> Self {
        Self {
            next_allowed: None,
            cooldown_until: None,
            consecutive_limits: 0,
        }
    }
}

fn request_schedule() -> &'static Mutex<RequestSchedule> {
    static SCHEDULE: OnceLock<Mutex<RequestSchedule>> = OnceLock::new();
    SCHEDULE.get_or_init(|| Mutex::new(RequestSchedule::new()))
}

/// Account-wide serial gate for OpenList/Quark. The guard is held for the entire request,
/// so two uploads/downloads/metadata calls cannot overlap. Sleeping drops the lock, then
/// rechecks so a concurrent rate-limit response can extend the common cooldown.
fn acquire_request_slot() -> MutexGuard<'static, RequestSchedule> {
    loop {
        let mut schedule = request_schedule()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let wait_until = match (schedule.cooldown_until, schedule.next_allowed) {
            (Some(cooldown), Some(next)) => Some(cooldown.max(next)),
            (Some(cooldown), None) => Some(cooldown),
            (None, Some(next)) => Some(next),
            (None, None) => None,
        };
        if let Some(until) = wait_until {
            if until > now {
                drop(schedule);
                std::thread::sleep((until - now).min(Duration::from_secs(5)));
                continue;
            }
        }
        schedule.next_allowed = Some(now + REQUEST_SPACING);
        return schedule;
    }
}

impl RequestSchedule {
    fn observe(&mut self, status: u16, headers: &[(String, String)], body: &[u8]) {
        let retry_after = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("retry-after"))
            .and_then(|(_, value)| {
                super::webdav::parse_retry_after(Some(value), SystemTime::now())
            });
        let limited = status == 429
            || (status >= 500 && {
                let text = String::from_utf8_lossy(&body[..body.len().min(8192)]).to_lowercase();
                text.contains("限流") || text.contains("rate limit")
            });
        if limited {
            self.consecutive_limits = self.consecutive_limits.saturating_add(1).min(4);
            let backoff = Duration::from_secs(60 * self.consecutive_limits as u64)
                .min(Duration::from_secs(300));
            let wait = retry_after
                .map(|value| {
                    value
                        .max(Duration::from_secs(5))
                        .min(Duration::from_secs(600))
                })
                .unwrap_or(backoff);
            let until = Instant::now() + wait;
            let end = self.cooldown_until.map_or(until, |old| old.max(until));
            self.cooldown_until = Some(end);
            if let Some(notify) = COOLDOWN_LISTENER.get() {
                notify(end.saturating_duration_since(Instant::now()).as_millis() as u64);
            }
        } else if status < 500 && status != 429 {
            // A real response means the account is not currently in a limit window.
            self.consecutive_limits = 0;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Propfind,
    Mkcol,
    Put,
    Get,
    Head,
    Delete,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Propfind => "PROPFIND",
            HttpMethod::Mkcol => "MKCOL",
            HttpMethod::Put => "PUT",
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
            HttpMethod::Delete => "DELETE",
        }
    }
}

/// 交给 `Transport` 的请求描述。这里**永远不含** Authorization、Cookie 或 token；
/// 传输实现必须在真正发送时通过 `CredentialSource` 回调取回并立即使用。
#[derive(Clone)]
pub struct HttpRequest {
    method: HttpMethod,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    /// 供传输适配器和测试构造请求；生产请求由 WebDAV 层构造并限制在回环端点。
    pub fn new(
        method: HttpMethod,
        url: impl Into<String>,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Self {
        Self {
            method,
            url: url.into(),
            headers,
            body,
        }
    }

    pub fn method(&self) -> HttpMethod {
        self.method
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method.as_str())
            .field("url", &self.url)
            .field("header_names", &header_names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// 已完整缓冲的响应。Debug 故意不显示响应体或任何响应头的值，避免把 401 正文、
/// `WWW-Authenticate` 或其他服务端信息带进日志；有意读取请用 `body()` / `header()`。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    pub fn into_parts(self) -> (u16, Vec<(String, String)>, Vec<u8>) {
        (self.status, self.headers, self.body)
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("header_names", &header_names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// 流式只读响应只返回状态与响应头；200 的响应体已经逐块写进调用方给出的
/// `Write`，不会在这里缓冲。其他状态（含 206）不写入 sink，由调用方按普通
/// 状态码处理。Debug 与 [`HttpResponse`] 一样不显示响应头的值。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

impl HttpResponseHead {
    pub fn new(status: u16, headers: Vec<(String, String)>) -> Self {
        Self { status, headers }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for HttpResponseHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("HttpResponseHead")
            .field("status", &self.status)
            .field("header_names", &header_names)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportFailureKind {
    /// 连接尚未建立，或确认请求字节尚未发出。
    Connect,
    /// 等待响应超时；写请求可能已生效。
    Timeout,
    /// 请求已发出，但完整响应丢失；写请求可能已生效。
    ResponseLost,
    /// 响应无法解析或传输层破坏了协议。
    Protocol,
    /// `CredentialSource` 没有给出授权头（主流程不会把缺失凭据当作瞬时失败）。
    CredentialsUnavailable,
    /// 流式响应写入调用方给出的目标（文件/写入器）失败；这是本地失败，不是网络失败。
    Destination,
    /// Transport 只实现了缓冲 `send`，流式对象超过可回退上限，未发送任何字节。
    StreamingUnsupported,
}

/// 传输失败不携带服务端文本，避免原始错误/响应体中的凭证进入日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportFailure {
    kind: TransportFailureKind,
}

impl TransportFailure {
    pub fn new(kind: TransportFailureKind) -> Self {
        Self { kind }
    }

    pub fn kind(self) -> TransportFailureKind {
        self.kind
    }
}

/// 传输层契约：
/// - 只向 `request.url()` 发送一次，不跟随 3xx，不经过代理，不自动重试；
/// - 仅通过 `credential_source.authorization()` 获取授权头并立即使用，不保存、不记录；
/// - 返回完整响应，或把超时/响应丢失按 `TransportFailureKind` 明确分类；
/// - 不得在响应体或错误中回显凭证。
///
/// 真实实现是 [`LoopbackHttpTransport`]：它在发送前再次用
/// `storage::config::parse_loopback_request_url` 验证 URL，只接受回环 `http://`
/// 端点（`storage::config` 不接受 https、localhost 或其他主机）。
///
/// 两个带默认实现的流式方法让旧的、只能缓冲的 fake 保持编译；默认实现只在小
/// 对象（[`MAX_BUFFERED_STREAM_FALLBACK`] 以内）上回退到 `send`，超出就返回
/// `StreamingUnsupported`，不会把 2 GiB 整块放进内存。
pub trait Transport {
    fn send(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
    ) -> Result<HttpResponse, TransportFailure>;

    /// 发送只读请求（GET），把 **200** 响应体逐块写入 `sink`，只返回状态与响应头。
    /// 其他状态（包括 206）不会写入 `sink`，由调用方按状态码决定错误。
    ///
    /// 默认实现：调用 `send` 后把缓冲的 200 响应体原样写入 `sink`；响应体超过
    /// [`MAX_BUFFERED_STREAM_FALLBACK`] 时返回 `StreamingUnsupported`。`sink` 写入
    /// 失败返回 `Destination`。传输实现不得在这里自动重试；重试属于只读操作层。
    fn send_read_streaming(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
        sink: &mut dyn Write,
    ) -> Result<HttpResponseHead, TransportFailure> {
        let response = self.send(request, credential_source)?;
        let status = response.status();
        let headers = response.headers().to_vec();
        if status == 200 {
            if response.body().len() as u64 > MAX_BUFFERED_STREAM_FALLBACK {
                return Err(TransportFailure::new(
                    TransportFailureKind::StreamingUnsupported,
                ));
            }
            sink.write_all(response.body())
                .and_then(|()| sink.flush())
                .map_err(|_| TransportFailure::new(TransportFailureKind::Destination))?;
        }
        Ok(HttpResponseHead::new(status, headers))
    }

    /// 发送写请求（PUT），请求体从 `reader` 读取恰好 `content_length` 字节，
    /// 不把整个请求体放进内存。响应仍是有界的完整缓冲响应。
    ///
    /// 默认实现：在 [`MAX_BUFFERED_STREAM_FALLBACK`] 以内把请求体读进内存后委托
    /// `send`；超过上限返回 `StreamingUnsupported` 且不发送任何字节。`request`
    /// 自带的 `body` 必须为空（流式请求体只来自 `reader`）。`reader` 提前结束或
    /// 本地读取失败返回 `Protocol`，此时尚未调用 `send`。
    fn send_write_streaming(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
        mut reader: Box<dyn Read + Send>,
        content_length: u64,
    ) -> Result<HttpResponse, TransportFailure> {
        if !request.body().is_empty() {
            return Err(TransportFailure::new(TransportFailureKind::Protocol));
        }
        if content_length > MAX_BUFFERED_STREAM_FALLBACK {
            return Err(TransportFailure::new(
                TransportFailureKind::StreamingUnsupported,
            ));
        }
        let mut body = Vec::with_capacity(content_length as usize);
        (&mut *reader)
            .take(content_length)
            .read_to_end(&mut body)
            .map_err(|_| TransportFailure::new(TransportFailureKind::Protocol))?;
        if body.len() as u64 != content_length {
            return Err(TransportFailure::new(TransportFailureKind::Protocol));
        }
        let buffered = HttpRequest::new(
            request.method(),
            request.url(),
            request.headers().to_vec(),
            body,
        );
        self.send(&buffered, credential_source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialError {
    code: &'static str,
}

impl CredentialError {
    pub fn new(code: &'static str) -> Self {
        Self { code }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "credential source error: {}", self.code)
    }
}

impl std::error::Error for CredentialError {}

/// 授权头值。没有 `Display`、没有 `Serialize`、没有 `Clone`；Debug 永远只显示
/// `<redacted>`。传输层用 `expose()` 取得值后应立即写入请求头，不能存进日志。
pub struct SecretHeader {
    value: String,
}

impl SecretHeader {
    pub fn new(value: impl Into<String>) -> Result<Self, CredentialError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 8192
            && value.trim() == value
            && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte));
        if !valid {
            return Err(CredentialError::new("INVALID_AUTHORIZATION_HEADER"));
        }
        Ok(Self { value })
    }

    /// 仅供传输层立即填写授权头。不要把返回值写入日志或序列化结构。
    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for SecretHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretHeader(<redacted>)")
    }
}

/// 调用方持有的授权回调。token 由调用方保存在自己的秘密存储中，本模块的配置、
/// 请求描述、错误和返回类型都不保存它。
pub trait CredentialSource {
    /// 在真正发送时调用。返回 `None` 表示当前没有可用凭据。
    fn authorization(&mut self) -> Option<SecretHeader>;

    /// 显式重新授权入口，由 `StorageProvider::reauthorize` 调用。
    fn reauthorize(&mut self) -> Result<(), CredentialError>;

    /// 收到 401 后通知调用方使旧凭据失效；默认不做事。
    fn invalidate(&mut self) {}
}

/// 可注入时钟：只读重试的退避等待走这里，测试用假时钟记录而不真正睡眠。
pub trait RetryClock {
    fn now(&self) -> SystemTime;

    fn sleep(&mut self, duration: Duration);
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl RetryClock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&mut self, duration: Duration) {
        if !duration.is_zero() {
            thread::sleep(duration);
        }
    }
}

const FORBIDDEN_REQUEST_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "trailer",
    "proxy-connection",
    "keep-alive",
];

/// 真实的本机回环 WebDAV HTTP 传输。
///
/// - 每次发送前都用 `storage::config::parse_loopback_request_url` 重新验证 URL：只
///   接受 `http://127.0.0.1:<port>/<规范路径>` 与 `http://[::1]:<port>/<规范路径>`，
///   不接受 userinfo、query、fragment、编码路径或任何非回环主机；
/// - 重定向策略为 `none`：3xx 原样交给协议层（映射为 `REDIRECT_REFUSED`），绝不
///   跟随到非回环或回环的其他位置；
/// - 禁用代理与 Referer；不使用系统环境变量配置的代理；
/// - 仅编译 HTTP/1.1（`default-features = false`，没有 TLS 后端），所以既不会
///   对 https 发请求，也没有“关闭证书校验”的路径；
/// - 授权头只在真正构造请求时从 `CredentialSource` 取回并立即写入请求，不进入
///   `HttpRequest`、错误文本或日志；请求方自带的 `Authorization`、`Cookie`、
///   `Host`、`Content-Length`、`Transfer-Encoding` 等头会被拒绝；
/// - `connect_timeout` 默认 10 秒，`read_timeout` 默认 60 秒（按每次读取重置），
///   不设整请求总时限；持续有数据的大文件不会被截断；
/// - 每次请求使用独立的 current-thread Tokio runtime 驱动并随即丢弃，连接
///   pool 上限为 0（不跨请求复用），避免把过期连接或任务带到下一个请求；
/// - 不发送 `Range` / `If-Range`，不实现上传或下载续传；`If-Match` 仅由协议层在
///   调用方明确要求 `MatchEtag` 时设置。任何 206 响应都会被协议层以
///   `PARTIAL_CONTENT_REFUSED` 拒绝，能力声明继续默认 `Unknown`。
pub struct LoopbackHttpTransport {
    client: reqwest::Client,
    /// Large streaming PUTs wait for OpenList to finish its Quark uploads before any
    /// response bytes arrive; the normal 60s response read timeout would cancel the
    /// upload (observed at part 76 of a 340 MB archive). Only bodies over 16 MiB use it.
    upload_client: reqwest::Client,
    /// Production instances share the account-wide serial gate. Tests that construct
    /// custom-timeout transports talk to local fakes without artificial spacing.
    paced: bool,
}

impl fmt::Debug for LoopbackHttpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopbackHttpTransport")
            .field("redirects", &"none")
            .field("proxy", &"disabled")
            .field("tls", &"disabled")
            .finish()
    }
}

impl LoopbackHttpTransport {
    /// 生产构造：建连 10 秒，读空闲 60 秒，无整请求总时限。
    pub fn new() -> Result<Self, TransportFailure> {
        let mut transport = Self::with_timeouts(CONNECT_TIMEOUT, READ_IDLE_TIMEOUT)?;
        transport.paced = true;
        Ok(transport)
    }

    /// 自定义超时的构造入口；主要用于本机回环测试（缩短 60 秒等待）。
    /// 生产调用方应使用 [`Self::new`]。零超时会被拒绝。
    pub fn with_timeouts(
        connect_timeout: Duration,
        read_idle_timeout: Duration,
    ) -> Result<Self, TransportFailure> {
        if connect_timeout.is_zero() || read_idle_timeout.is_zero() {
            return Err(TransportFailure::new(TransportFailureKind::Protocol));
        }
        let build = |read_timeout: Duration| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .referer(false)
                .connect_timeout(connect_timeout)
                .read_timeout(read_timeout)
                // No total request timeout: large transfers may legitimately run for a
                // long time as long as data keeps arriving within read_timeout.
                .http1_only()
                .pool_max_idle_per_host(0)
                .build()
                .map_err(|_| TransportFailure::new(TransportFailureKind::Protocol))
        };
        let client = build(read_idle_timeout)?;
        let upload_client = build(Duration::from_secs(30 * 60))?;
        Ok(Self {
            client,
            upload_client,
            paced: false,
        })
    }

    /// 验证 URL、请求头并取回授权头，构造尚未发送的 reqwest 请求。
    fn prepare(
        &self,
        client: &reqwest::Client,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
        streaming_body_length: Option<u64>,
    ) -> Result<reqwest::RequestBuilder, TransportFailure> {
        let protocol = || TransportFailure::new(TransportFailureKind::Protocol);
        parse_loopback_request_url(request.url()).map_err(|_| protocol())?;
        let method = reqwest::Method::from_bytes(request.method().as_str().as_bytes())
            .map_err(|_| protocol())?;
        let mut builder = client.request(method, request.url());
        for (name, value) in request.headers() {
            let lowered = name.to_ascii_lowercase();
            if FORBIDDEN_REQUEST_HEADERS.contains(&lowered.as_str()) {
                return Err(protocol());
            }
            let header_name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| protocol())?;
            let header_value =
                reqwest::header::HeaderValue::from_str(value).map_err(|_| protocol())?;
            builder = builder.header(header_name, header_value);
        }
        if let Some(length) = streaming_body_length {
            builder = builder.header(reqwest::header::CONTENT_LENGTH, length);
        }
        let secret = credential_source
            .authorization()
            .ok_or_else(|| TransportFailure::new(TransportFailureKind::CredentialsUnavailable))?;
        let authorization = reqwest::header::HeaderValue::from_str(secret.expose())
            .map_err(|_| TransportFailure::new(TransportFailureKind::CredentialsUnavailable))?;
        builder = builder.header(reqwest::header::AUTHORIZATION, authorization);
        Ok(builder)
    }
}

fn new_loopback_runtime() -> Result<tokio::runtime::Runtime, TransportFailure> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| TransportFailure::new(TransportFailureKind::Protocol))
}

fn collect_headers(
    headers: &reqwest::header::HeaderMap,
) -> Result<Vec<(String, String)>, TransportFailure> {
    let mut collected = Vec::with_capacity(headers.len());
    for (name, value) in headers.iter() {
        let value = value
            .to_str()
            .map_err(|_| TransportFailure::new(TransportFailureKind::Protocol))?;
        collected.push((name.as_str().to_owned(), value.to_owned()));
    }
    Ok(collected)
}

fn classify_send_error(error: &reqwest::Error) -> TransportFailure {
    use TransportFailureKind::*;
    if error.is_builder() || error.is_decode() {
        TransportFailure::new(Protocol)
    } else if error.is_connect() {
        TransportFailure::new(Connect)
    } else if error.is_timeout() {
        TransportFailure::new(Timeout)
    } else {
        // 请求可能已经发出：不能断言未生效，尤其写请求要交给上层只读核对原路径。
        TransportFailure::new(ResponseLost)
    }
}

fn classify_body_error(error: &reqwest::Error) -> TransportFailure {
    // reqwest reports every response-body failure (including timeouts and an early
    // connection close) as `Kind::Decode`, so `is_decode` cannot distinguish a
    // malformed response from a transient read failure. Timeouts stay `Timeout`;
    // anything else after the headers arrived is an incomplete response.
    if error.is_timeout() {
        TransportFailure::new(TransportFailureKind::Timeout)
    } else {
        TransportFailure::new(TransportFailureKind::ResponseLost)
    }
}

impl Transport for LoopbackHttpTransport {
    fn send(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
    ) -> Result<HttpResponse, TransportFailure> {
        let mut slot = self.paced.then(acquire_request_slot);
        let builder = self.prepare(&self.client, request, credential_source, None)?;
        let builder = if request.body().is_empty() {
            builder
        } else {
            builder.body(request.body().to_vec())
        };
        let runtime = new_loopback_runtime()?;
        let result = runtime.block_on(async {
            let response = builder
                .send()
                .await
                .map_err(|error| classify_send_error(&error))?;
            let status = response.status().as_u16();
            let headers = collect_headers(response.headers())?;
            let body = response
                .bytes()
                .await
                .map_err(|error| classify_body_error(&error))?;
            Ok(HttpResponse::new(status, headers, body.to_vec()))
        });
        drop(runtime);
        if let Ok(response) = &result {
            if let Some(slot) = slot.as_mut() {
                slot.observe(response.status(), response.headers(), response.body());
            }
        }
        drop(slot);
        result
    }

    fn send_read_streaming(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
        sink: &mut dyn Write,
    ) -> Result<HttpResponseHead, TransportFailure> {
        if !request.body().is_empty() {
            return Err(TransportFailure::new(TransportFailureKind::Protocol));
        }
        let mut slot = self.paced.then(acquire_request_slot);
        let builder = self.prepare(&self.client, request, credential_source, None)?;
        let runtime = new_loopback_runtime()?;
        let result = runtime.block_on(async {
            let mut response = builder
                .send()
                .await
                .map_err(|error| classify_send_error(&error))?;
            let status = response.status().as_u16();
            let headers = collect_headers(response.headers())?;
            if status == 200 {
                loop {
                    match response.chunk().await {
                        Ok(Some(chunk)) => sink.write_all(&chunk).map_err(|_| {
                            TransportFailure::new(TransportFailureKind::Destination)
                        })?,
                        Ok(None) => break,
                        Err(error) => return Err(classify_body_error(&error)),
                    }
                }
                sink.flush()
                    .map_err(|_| TransportFailure::new(TransportFailureKind::Destination))?;
            }
            Ok(HttpResponseHead::new(status, headers))
        });
        drop(runtime);
        if let Ok(response) = &result {
            if let Some(slot) = slot.as_mut() {
                slot.observe(response.status(), response.headers(), &[]);
            }
        }
        drop(slot);
        result
    }

    fn send_write_streaming(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
        mut reader: Box<dyn Read + Send>,
        content_length: u64,
    ) -> Result<HttpResponse, TransportFailure> {
        if !request.body().is_empty() {
            return Err(TransportFailure::new(TransportFailureKind::Protocol));
        }
        let mut slot = self.paced.then(acquire_request_slot);
        let client = if content_length > 16 * 1024 * 1024 {
            &self.upload_client
        } else {
            &self.client
        };
        let builder = self.prepare(client, request, credential_source, Some(content_length))?;
        let runtime = new_loopback_runtime()?;
        let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, io::Error>>(8);
        let producer = thread::spawn(move || {
            let mut remaining = content_length;
            let mut buffer = vec![0u8; STREAM_CHUNK_SIZE];
            while remaining > 0 {
                let want = remaining.min(buffer.len() as u64) as usize;
                match reader.read(&mut buffer[..want]) {
                    Ok(0) => {
                        let _ = sender.blocking_send(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "streaming body ended before the declared content length",
                        )));
                        return;
                    }
                    Ok(read) => {
                        remaining -= read as u64;
                        if sender.blocking_send(Ok(buffer[..read].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.blocking_send(Err(error));
                        return;
                    }
                }
            }
        });
        let body = reqwest::Body::wrap_stream(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
        ));
        let result = runtime.block_on(async {
            let response = builder
                .body(body)
                .send()
                .await
                .map_err(|error| classify_send_error(&error))?;
            let status = response.status().as_u16();
            let headers = collect_headers(response.headers())?;
            let response_body = response
                .bytes()
                .await
                .map_err(|error| classify_body_error(&error))?;
            Ok(HttpResponse::new(status, headers, response_body.to_vec()))
        });
        // Drop the runtime first so the request-stream task and channel receiver are
        // cancelled even when the server answered before consuming the whole body;
        // the producer then observes the closed channel and exits.
        drop(runtime);
        let _ = producer.join();
        if let Ok(response) = &result {
            if let Some(slot) = slot.as_mut() {
                slot.observe(response.status(), response.headers(), response.body());
            }
        }
        drop(slot);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_schedule_respects_dates_seconds_and_progressive_backoff() {
        let mut schedule = RequestSchedule::new();
        for header in [
            "95".to_string(),
            (chrono::Utc::now() + chrono::Duration::seconds(95)).to_rfc2822(),
        ] {
            schedule.observe(429, &[("Retry-After".into(), header)], b"");
            let wait = schedule
                .cooldown_until
                .unwrap()
                .saturating_duration_since(Instant::now());
            assert!((92..=95).contains(&wait.as_secs()), "{wait:?}");
        }
        schedule.observe(500, &[], "限流".as_bytes());
        assert!(schedule.cooldown_until.unwrap() > Instant::now() + Duration::from_secs(175));
    }

    #[test]
    fn secret_header_debug_never_contains_the_secret() {
        let secret = SecretHeader::new("Bearer super-secret-token").unwrap();
        let text = format!("{secret:?}");
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("super-secret-token"));
        assert!(!text.contains("Bearer"));
        assert_eq!(secret.expose(), "Bearer super-secret-token");
    }

    #[test]
    fn secret_header_rejects_header_injection_and_whitespace() {
        assert!(SecretHeader::new("").is_err());
        assert!(SecretHeader::new("Bearer abc\r\nX-Evil: 1").is_err());
        assert!(SecretHeader::new(" Bearer abc").is_err());
        assert!(SecretHeader::new("Bearer abc ").is_err());
        assert!(SecretHeader::new("Bearer\nabc").is_err());
        assert!(SecretHeader::new("Bearer abc").is_ok());
    }

    #[test]
    fn http_debug_redacts_response_body_and_header_values() {
        let response = HttpResponse::new(
            401,
            vec![(
                "WWW-Authenticate".to_owned(),
                "Basic realm=token-123".to_owned(),
            )],
            b"token-123 is not allowed".to_vec(),
        );
        let text = format!("{response:?}");
        assert!(!text.contains("token-123"));
        assert!(text.contains("WWW-Authenticate"));

        let request = HttpRequest::new(
            HttpMethod::Get,
            "http://127.0.0.1:8080/a",
            vec![("Depth".to_owned(), "0".to_owned())],
            b"secret-body".to_vec(),
        );
        let text = format!("{request:?}");
        assert!(!text.contains("secret-body"));
        assert!(text.contains("GET"));
    }
}
