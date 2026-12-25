use std::fmt;
use std::thread;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Propfind,
    Mkcol,
    Put,
    Get,
    Head,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Propfind => "PROPFIND",
            HttpMethod::Mkcol => "MKCOL",
            HttpMethod::Put => "PUT",
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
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
/// 本模块不提供默认真实网络实现；真实实现留给 T01/T07 在本机回环端点获授权后再接入。
pub trait Transport {
    fn send(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
    ) -> Result<HttpResponse, TransportFailure>;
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

#[cfg(test)]
mod tests {
    use super::*;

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
