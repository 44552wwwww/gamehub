use crate::storage::crypto::account_ref;
use crate::storage::error::{StorageError, StorageResult};
use crate::storage::layout::{
    is_readable_snapshot_directory_name, ScopedSnapshotPaths, SnapshotLayout,
};
use crate::storage::provider::{IdentityEvidence, StorageIdentity};
use std::fmt;

pub const PROVIDER_ID: &str = "quark-webdav-loopback";
pub const ACCOUNTS_NAMESPACE: &str = "accounts";
pub const MAX_SAFE_SEGMENT_LEN: usize = 128;
/// 可读目录段（游戏名/时间戳 + 稳定 ID）的字节上限。
pub const MAX_READABLE_SEGMENT_BYTES: usize = 512;
pub const MAX_CLOUD_PATH_LEN: usize = 2048;
pub const MAX_ACCOUNT_ID_LEN: usize = 1024;

fn invalid_base_url() -> StorageError {
    StorageError::non_retryable(
        "INVALID_BASE_URL",
        "base URL 只能是 http://127.0.0.1:<port>[/<规范挂载路径>] 或 http://[::1]:<port>[/<规范挂载路径>]，不能带 userinfo、query、fragment、.. 或百分号编码",
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LoopbackHost {
    V4,
    V6,
}

/// 严格解析的 WebDAV 回环端点。只接受字面 IPv4 `127.0.0.1` 或 IPv6 `[::1]`，
/// 必须显式带端口，scheme 必须是 http。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LoopbackEndpoint {
    host: LoopbackHost,
    port: u16,
}

impl LoopbackEndpoint {
    pub fn parse(input: &str) -> StorageResult<Self> {
        let invalid = invalid_base_url;
        let (scheme, rest) = input.split_once("://").ok_or_else(invalid)?;
        if !scheme.eq_ignore_ascii_case("http") || scheme.is_empty() {
            return Err(invalid());
        }

        // 只容忍一个结尾斜杠并把它规范化掉；任何其他路径成分都拒绝。
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.is_empty()
            || authority.contains('/')
            || authority.contains('@')
            || authority.contains('?')
            || authority.contains('#')
            || authority.contains('\\')
            || authority
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(invalid());
        }

        let (host, port_text) = if let Some(port) = authority.strip_prefix("127.0.0.1:") {
            (LoopbackHost::V4, port)
        } else if let Some(port) = authority.strip_prefix("[::1]:") {
            (LoopbackHost::V6, port)
        } else {
            return Err(invalid());
        };

        // 端口必须是规范的十进制 u16，不允许前导零、符号、空值或 0。
        if port_text.is_empty()
            || port_text.starts_with('0')
            || !port_text.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(invalid());
        }
        let port = port_text.parse::<u16>().map_err(|_| invalid())?;
        if port == 0 {
            return Err(invalid());
        }
        Ok(Self { host, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn is_ipv6(&self) -> bool {
        self.host == LoopbackHost::V6
    }

    /// 不含结尾斜杠的规范 origin，例如 `http://127.0.0.1:5244`。
    pub fn as_origin(&self) -> String {
        self.to_string()
    }
}

/// 解析“origin + 可选规范挂载路径”的 base URL。
///
/// 这是 [`LoopbackEndpoint::parse`] 的增量版本：origin 仍只允许字面回环地址和
/// 显式端口；origin 之后允许一个不带前导/结尾斜杠的规范 [`CloudPath`]（例如
/// OpenList 的 `dav`）。路径为空（只有 origin 或 origin 后一个 `/`）时返回
/// `None`，与旧版 `QuarkWebDavConfig::new` 的默认空挂载完全一致。
///
/// 反斜杠、query、fragment、userinfo、空白/控制字符、百分号编码、空段、`.`/`..`
/// 和重复斜杠都会在构造配置时被拒绝。
pub fn parse_loopback_base_url(
    input: &str,
) -> StorageResult<(LoopbackEndpoint, Option<CloudPath>)> {
    let invalid = invalid_base_url;
    let (scheme, rest) = input.split_once("://").ok_or_else(invalid)?;
    if scheme.is_empty() || !scheme.eq_ignore_ascii_case("http") {
        return Err(invalid());
    }
    if rest.contains('?')
        || rest.contains('#')
        || rest.contains('\\')
        || rest
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid());
    }
    let (authority, remainder) = match rest.split_once('/') {
        Some((authority, remainder)) => (authority, Some(remainder)),
        None => (rest, None),
    };
    let endpoint = LoopbackEndpoint::parse(&format!("http://{authority}"))?;
    let mount = match remainder {
        None | Some("") => None,
        Some(remainder) => {
            let trimmed = remainder.strip_suffix('/').unwrap_or(remainder);
            if trimmed.is_empty() {
                return Err(invalid());
            }
            Some(
                CloudPath::parse_with(
                    trimmed,
                    "INVALID_BASE_URL",
                    "base URL 的挂载路径必须是规范的相对路径：不能以 / 开头或结尾、不能有空段、..、反斜杠或百分号编码",
                )
                .map_err(|_| invalid())?,
            )
        }
    };
    Ok((endpoint, mount))
}

impl fmt::Display for LoopbackEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.host {
            LoopbackHost::V4 => write!(f, "http://127.0.0.1:{}", self.port),
            LoopbackHost::V6 => write!(f, "http://[::1]:{}", self.port),
        }
    }
}

fn invalid_request_url() -> StorageError {
    StorageError::non_retryable(
        "INVALID_REQUEST_URL",
        "请求 URL 只能是 http://127.0.0.1:<port>/<规范路径> 或 http://[::1]:<port>/<规范路径>，不能带 userinfo、query、fragment、反斜杠或百分号编码",
    )
}

/// 校验真正要发送的绝对请求 URL。
///
/// 先按 [`LoopbackEndpoint::parse`] 的同一套规则验证 origin（只能是字面 IPv4
/// `127.0.0.1` 或 IPv6 `[::1]`、显式端口、`http`），再要求路径是规范
/// [`CloudPath`]。userinfo、query、fragment、反斜杠、空白/控制字符、百分号编码、
/// 空段、`.`/`..` 和结尾斜杠都会在构造请求前被拒绝，因此传输层不需要自行解析
/// 或清理 URL。返回值是已验证的端点与路径，仅供需要重放同一校验结果的上层使用。
pub fn parse_loopback_request_url(url: &str) -> StorageResult<(LoopbackEndpoint, CloudPath)> {
    let invalid = invalid_request_url;
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
    if scheme.is_empty() || !scheme.eq_ignore_ascii_case("http") {
        return Err(invalid());
    }
    if rest.contains('?')
        || rest.contains('#')
        || rest.contains('\\')
        || rest
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid());
    }
    // Origin 与路径之间必须恰好是一个 `/`；路径不能为空，也不能以 `/` 开头。
    let (authority, raw_path) = rest.split_once('/').ok_or_else(invalid)?;
    if authority.is_empty() || raw_path.is_empty() {
        return Err(invalid());
    }
    let endpoint =
        LoopbackEndpoint::parse(&format!("http://{authority}")).map_err(|_| invalid())?;
    // 请求目标允许 UTF-8 百分号编码（可读中文/空格目录）。只接受规范形式：
    // 解码后用同一编码器重新编码必须逐字节等于原请求目标，因此 `%2e%2e`、
    // `%2f`、`%41` 等非规范或编码穿越形式仍被拒绝。
    let decoded = decode_request_path(raw_path).ok_or_else(invalid)?;
    let path = CloudPath::parse_readable_with(
        &decoded,
        "INVALID_REQUEST_URL",
        "请求路径必须是规范、相对、正斜杠分隔的回环 WebDAV 路径，不能含空段、..、反斜杠或控制字符",
    )?;
    // 请求 URL 只由本引擎生成的路径构成：每段还必须是通过严格形状校验的可读目录段
    // （或旧版 ASCII 安全段），因此 `.hidden`、首尾空白/点、Windows 非法字符仍被拒绝。
    if path
        .segments()
        .any(|segment| !is_readable_snapshot_directory_name(segment))
    {
        return Err(invalid());
    }
    if encode_cloud_path(path.as_str()) != raw_path {
        return Err(invalid());
    }
    Ok((endpoint, path))
}

fn is_safe_segment(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SAFE_SEGMENT_LEN {
        return false;
    }
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if !first.is_ascii_alphanumeric() || last == b'.' {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

/// 可读路径段：用于本引擎生成的“可读名__稳定ID”目录（可含中文、空格等）。
/// 只拒绝真正的路径危险：控制字符、路径分隔符、`.`/`..`、空值与超长。
/// 生成名称还要经过 `storage::layout` 的严格校验；这里只是线协议层的最后防线，
/// 让列表端点可以返回并跳过异常目录，而不是让一个异常目录破坏整个列表。
fn is_readable_segment(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_READABLE_SEGMENT_BYTES {
        return false;
    }
    if value == "." || value == ".." {
        return false;
    }
    !value
        .chars()
        .any(|character| character.is_control() || matches!(character, '/' | '\\'))
}

/// 规范路径段：ASCII 字母数字开头，之后只允许 `-_.~`；不含 `/`、`\`、`%`、
/// `.`、`..`、空白或非 ASCII 字符。因此 encoded traversal 根本无法进入类型系统。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SafeSegment {
    value: String,
}

impl SafeSegment {
    pub fn parse(value: &str) -> StorageResult<Self> {
        Self::parse_with(
            value,
            "INVALID_SAFE_SEGMENT",
            "路径段只能以 ASCII 字母数字开头，且只含字母数字和 - _ . ~，不能是 . 或 ..",
        )
    }

    pub(crate) fn parse_with(
        value: &str,
        code: &'static str,
        message: &'static str,
    ) -> StorageResult<Self> {
        if !is_safe_segment(value) {
            return Err(StorageError::non_retryable(code, message));
        }
        Ok(Self {
            value: value.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for SafeSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SafeSegment({:?})", self.value)
    }
}

impl fmt::Display for SafeSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

/// 规范、相对、正斜杠分隔的云端路径（无前导/结尾斜杠）。空路径不是合法值。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CloudPath {
    value: String,
}

impl CloudPath {
    pub fn parse(relative: &str) -> StorageResult<Self> {
        Self::parse_with(
            relative,
            "INVALID_CLOUD_PATH",
            "云端路径必须是规范的相对路径：不能为空、不能以 / 开头或结尾、不能有空段、..、反斜杠或百分号编码",
        )
    }

    pub(crate) fn parse_with(
        relative: &str,
        code: &'static str,
        message: &'static str,
    ) -> StorageResult<Self> {
        if relative.is_empty()
            || relative.len() > MAX_CLOUD_PATH_LEN
            || relative.starts_with('/')
            || relative.ends_with('/')
            || relative.contains('\\')
            || relative.contains('%')
        {
            return Err(StorageError::non_retryable(code, message));
        }
        if relative.split('/').any(|segment| !is_safe_segment(segment)) {
            return Err(StorageError::non_retryable(code, message));
        }
        Ok(Self {
            value: relative.to_owned(),
        })
    }

    /// 解析可能包含可读中文/空格目录段的相对路径。所有段都必须是可读路径段：
    /// 非空、不含控制字符或路径分隔符、不是 `.`/`..`、长度有界。`%` 等编码字符
    /// 在调用前必须已经解码；重新编码由请求构造层负责。
    pub fn parse_readable(relative: &str) -> StorageResult<Self> {
        Self::parse_readable_with(
            relative,
            "INVALID_CLOUD_PATH",
            "云端可读路径必须是规范的相对路径：不能为空、不能以 / 开头或结尾、不能有空段、..、反斜杠或控制字符",
        )
    }

    pub(crate) fn parse_readable_with(
        relative: &str,
        code: &'static str,
        message: &'static str,
    ) -> StorageResult<Self> {
        if relative.is_empty()
            || relative.len() > MAX_CLOUD_PATH_LEN
            || relative.starts_with('/')
            || relative.ends_with('/')
            || relative.contains('\\')
        {
            return Err(StorageError::non_retryable(code, message));
        }
        if relative
            .split('/')
            .any(|segment| !is_readable_segment(segment))
        {
            return Err(StorageError::non_retryable(code, message));
        }
        Ok(Self {
            value: relative.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.value.split('/')
    }

    pub fn segment_count(&self) -> usize {
        self.value.split('/').count()
    }

    pub fn file_name(&self) -> &str {
        self.value.rsplit('/').next().unwrap_or(&self.value)
    }

    pub fn parent(&self) -> Option<CloudPath> {
        self.value.rsplit_once('/').map(|(parent, _)| CloudPath {
            value: parent.to_owned(),
        })
    }

    /// 返回前 `count` 段组成的前缀路径；`count` 为 0 或超过段数时返回 None。
    pub fn ancestor(&self, count: usize) -> Option<CloudPath> {
        if count == 0 {
            return None;
        }
        let parts: Vec<&str> = self.value.split('/').take(count).collect();
        if parts.len() != count {
            return None;
        }
        Some(CloudPath {
            value: parts.join("/"),
        })
    }

    pub fn starts_with(&self, ancestor: &CloudPath) -> bool {
        self.value == ancestor.value
            || (self.value.len() > ancestor.value.len()
                && self.value.starts_with(&ancestor.value)
                && self.value.as_bytes()[ancestor.value.len()] == b'/')
    }

    pub fn join(&self, child: &CloudPath) -> CloudPath {
        CloudPath {
            value: format!("{}/{}", self.value, child.value),
        }
    }

    pub fn push_segment(&self, segment: &SafeSegment) -> CloudPath {
        CloudPath {
            value: format!("{}/{}", self.value, segment.value),
        }
    }
}

impl fmt::Debug for CloudPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CloudPath({:?})", self.value)
    }
}

impl fmt::Display for CloudPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

/// 已绑定到某账号根的路径。字段私有；只能由 `WebDavScope::resolve` 或
/// `WebDavScope::from_full`（crate 内部解析 PROPFIND href 后）构造。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopedPath {
    scope_root: CloudPath,
    full: CloudPath,
}

impl ScopedPath {
    pub fn full_path(&self) -> &CloudPath {
        &self.full
    }

    pub fn scope_root(&self) -> &CloudPath {
        &self.scope_root
    }

    pub fn file_name(&self) -> &str {
        self.full.file_name()
    }

    pub fn relative_path(&self) -> &str {
        let root_len = self.scope_root.as_str().len();
        self.full.as_str()[root_len..]
            .strip_prefix('/')
            .unwrap_or("")
    }

    pub(crate) fn belongs_to(&self, scope: &WebDavScope) -> bool {
        self.scope_root == scope.account_root
            && self.full.starts_with(&scope.account_root)
            && self.full.as_str().len() >= scope.account_root.as_str().len()
    }
}

/// 账号目录绑定：`{test_prefix}/accounts/{account_ref}`。
///
/// 测试前缀本身由用户预先创建并确认，模块不会触碰它；所有请求路径都等于
/// `scope.root().join(relative)`，且仍位于 `test_prefix` 之下。不同账号的
/// `account_ref` 不同，因此不会共享目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavScope {
    test_prefix: CloudPath,
    account_root: CloudPath,
}

impl WebDavScope {
    fn new(test_prefix: CloudPath, account_root: CloudPath) -> Self {
        Self {
            test_prefix,
            account_root,
        }
    }

    pub fn test_prefix(&self) -> &CloudPath {
        &self.test_prefix
    }

    /// 当前账号独占的目录根：`{test_prefix}/accounts/{account_ref}`。
    pub fn root(&self) -> &CloudPath {
        &self.account_root
    }

    /// 把一个规范相对路径 canonical join 到绑定根。任何绝对路径、空段、`..`、
    /// 反斜杠、百分号编码、查询/片段符号都会在这里被拒绝。
    pub fn resolve(&self, relative: &str) -> StorageResult<ScopedPath> {
        let relative = CloudPath::parse_with(
            relative,
            "INVALID_OPERATION_PATH",
            "操作路径必须是当前绑定目录下的规范相对路径；不允许绝对路径、空段、..、反斜杠或编码字符",
        )?;
        Ok(ScopedPath {
            scope_root: self.account_root.clone(),
            full: self.account_root.join(&relative),
        })
    }

    /// 与 [`Self::resolve`] 相同，但允许可读目录段（中文、空格等）。仅用于本引擎
    /// 校验过布局的路径；路径仍被限制在当前账号根内，不会产生越界。
    pub(crate) fn resolve_readable(&self, relative: &str) -> StorageResult<ScopedPath> {
        let relative = CloudPath::parse_readable_with(
            relative,
            "INVALID_OPERATION_PATH",
            "操作路径必须是当前绑定目录下的规范相对路径；不允许绝对路径、空段、..、反斜杠或控制字符",
        )?;
        Ok(ScopedPath {
            scope_root: self.account_root.clone(),
            full: self.account_root.join(&relative),
        })
    }

    pub(crate) fn scoped_from_full(&self, full: &CloudPath) -> Option<ScopedPath> {
        if full.starts_with(&self.account_root) {
            Some(ScopedPath {
                scope_root: self.account_root.clone(),
                full: full.clone(),
            })
        } else {
            None
        }
    }

    /// 固定快照布局解析成当前账号根下的两个具体对象路径。
    pub fn snapshot_paths(&self, layout: &SnapshotLayout) -> StorageResult<ScopedSnapshotPaths> {
        let archive = self.resolve_readable(layout.archive_relative().as_str())?;
        let manifest = self.resolve_readable(layout.manifest_relative().as_str())?;
        Ok(ScopedSnapshotPaths::new(archive, manifest))
    }
}

/// 把已校验的云端相对路径编码成 HTTP 请求目标：只保留 RFC 3986 unreserved
/// 字符和 `/`，其余（中文 UTF-8 字节、空格等）编码为大写 `%XX`。旧 ASCII
/// 安全路径保持逐字节不变。
pub(crate) fn encode_cloud_path(relative: &str) -> String {
    let mut encoded = String::with_capacity(relative.len());
    for byte in relative.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(*byte as char);
        } else {
            encoded.push('%');
            encoded.push(
                char::from_digit((byte >> 4) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            encoded.push(
                char::from_digit((byte & 0x0f) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
        }
    }
    encoded
}

pub(crate) fn decode_request_path(value: &str) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            output.push(hex(bytes[index + 1])? * 16 + hex(bytes[index + 2])?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

/// 回环 WebDAV 配置：端点、测试前缀、账号绑定。**没有凭证字段**；凭据只在
/// 调用方实现的 `CredentialSource` 中，发送时通过授权回调使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarkWebDavConfig {
    endpoint: LoopbackEndpoint,
    mount_path: Option<CloudPath>,
    test_prefix: CloudPath,
    account_root: CloudPath,
    identity: StorageIdentity,
    scope: WebDavScope,
}

impl QuarkWebDavConfig {
    /// 旧构造器：base URL 只能是 origin（空挂载）。保留所有既有行为与校验。
    pub fn new(base_url: &str, test_prefix: &str, account_id: &str) -> StorageResult<Self> {
        let endpoint = LoopbackEndpoint::parse(base_url)?;
        Self::build(endpoint, None, test_prefix, account_id)
    }

    /// 支持可选挂载路径的构造器，例如 `http://127.0.0.1:5244/dav`。
    ///
    /// 请求 URL 会是 `{origin}/{mountPath}/{scope_root}/...`；未提供挂载路径时与
    /// [`Self::new`] 完全相同（`{origin}/{scope_root}/...`）。挂载路径只影响
    /// 绝对请求 URL 与 WebDAV href 的规范化，不改变账号目录隔离模型。
    pub fn with_base_url(
        base_url: &str,
        test_prefix: &str,
        account_id: &str,
    ) -> StorageResult<Self> {
        let (endpoint, mount_path) = parse_loopback_base_url(base_url)?;
        Self::build(endpoint, mount_path, test_prefix, account_id)
    }

    fn build(
        endpoint: LoopbackEndpoint,
        mount_path: Option<CloudPath>,
        test_prefix: &str,
        account_id: &str,
    ) -> StorageResult<Self> {
        let test_prefix = CloudPath::parse_with(
            test_prefix,
            "INVALID_TEST_PREFIX",
            "测试前缀必须是规范的相对路径，不能为空、以 / 开头或结尾、包含空段、..、反斜杠或百分号编码",
        )?;
        if account_id.is_empty() || account_id.len() > MAX_ACCOUNT_ID_LEN {
            return Err(StorageError::non_retryable(
                "INVALID_ACCOUNT_ID",
                "账号标识不能为空且长度必须在允许范围内",
            ));
        }

        let reference = account_ref(account_id);
        let account_root_text =
            format!("{}/{ACCOUNTS_NAMESPACE}/{reference}", test_prefix.as_str());
        let account_root = CloudPath::parse_with(
            &account_root_text,
            "INVALID_TEST_PREFIX",
            "测试前缀过长，无法容纳账号隔离目录",
        )?;
        let label = format!("webdav-{}", &reference[..8]);
        let identity = StorageIdentity::new(
            PROVIDER_ID,
            reference,
            label,
            IdentityEvidence::CallerDeclared,
        );
        let scope = WebDavScope::new(test_prefix.clone(), account_root.clone());
        Ok(Self {
            endpoint,
            mount_path,
            test_prefix,
            account_root,
            identity,
            scope,
        })
    }

    /// 覆盖已脱敏的展示标签。不要传原始账号、邮箱、token 或密码。
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        let label: String = label.into().chars().take(64).collect();
        let reference = self.identity.account_ref().to_owned();
        self.identity = StorageIdentity::new(
            PROVIDER_ID,
            reference,
            label,
            IdentityEvidence::CallerDeclared,
        );
        self
    }

    pub fn endpoint(&self) -> &LoopbackEndpoint {
        &self.endpoint
    }

    pub fn base_url(&self) -> String {
        match &self.mount_path {
            Some(mount) => format!("{}/{}", self.endpoint.as_origin(), mount.as_str()),
            None => self.endpoint.as_origin(),
        }
    }

    /// 可选挂载路径（如 OpenList 的 `dav`）；旧构造器始终为空。
    pub fn mount_path(&self) -> Option<&CloudPath> {
        self.mount_path.as_ref()
    }

    pub fn test_prefix(&self) -> &CloudPath {
        &self.test_prefix
    }

    pub fn account_root(&self) -> &CloudPath {
        &self.account_root
    }

    pub fn identity(&self) -> &StorageIdentity {
        &self.identity
    }

    pub fn scope(&self) -> &WebDavScope {
        &self.scope
    }

    /// 安全的配置展示：仅端点、测试前缀和脱敏身份；不含任何凭证。
    pub fn display(&self) -> String {
        format!(
            "{} | testPrefix={} | account={}",
            self.base_url(),
            self.test_prefix,
            self.identity.label()
        )
    }
}

impl fmt::Display for QuarkWebDavConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_only_accepts_exact_loopback_http_with_explicit_port() {
        assert_eq!(
            LoopbackEndpoint::parse("http://127.0.0.1:5244")
                .unwrap()
                .as_origin(),
            "http://127.0.0.1:5244"
        );
        assert_eq!(
            LoopbackEndpoint::parse("http://[::1]:8080/")
                .unwrap()
                .as_origin(),
            "http://[::1]:8080"
        );
        assert!(LoopbackEndpoint::parse("HTTP://127.0.0.1:80").is_ok());
        assert!(LoopbackEndpoint::parse("http://127.0.0.1:65535").is_ok());

        for bad in [
            "https://127.0.0.1:5244",
            "ftp://127.0.0.1:5244",
            "http://localhost:5244",
            "http://127.0.0.2:5244",
            "http://0.0.0.0:5244",
            "http://127.1:5244",
            "http://2130706433:5244",
            "http://127.0.0.1",
            "http://127.0.0.1:",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:080",
            "http://127.0.0.1:+80",
            "http://127.0.0.1:80/path",
            "http://127.0.0.1:80//",
            "http://127.0.0.1:80?x=1",
            "http://127.0.0.1:80#frag",
            "http://user:pass@127.0.0.1:80",
            "http://127.0.0.1:80@evil.test",
            "http://[::1]:80/x",
            "http://[0:0:0:0:0:0:0:1]:80",
            "http://127.0.0.1:80\\evil",
            " http://127.0.0.1:80",
            "http://127.0.0.1:80 ",
            "127.0.0.1:80",
        ] {
            assert_eq!(
                LoopbackEndpoint::parse(bad).unwrap_err().code(),
                "INVALID_BASE_URL",
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn test_prefix_is_a_canonical_relative_path() {
        assert_eq!(
            CloudPath::parse("GameHubTests/t01-run_1").unwrap().as_str(),
            "GameHubTests/t01-run_1"
        );
        assert!(CloudPath::parse("GameHub/v1").is_ok());
        assert!(CloudPath::parse("a~1/b.c-d_e").is_ok());

        for bad in [
            "",
            "/GameHub",
            "GameHub/",
            "GameHub//x",
            "GameHub/../x",
            "GameHub/./x",
            "../x",
            "GameHub\\x",
            "GameHub/%2e%2e/x",
            "GameHub/..%2fescape",
            "GameHub/x%41",
            "GameHub/a b",
            "GameHub/é",
            "GameHub/a?b",
            "GameHub/a#b",
            "GameHub/.hidden",
            "GameHub/a.",
            "GameHub/a:b",
            "GameHub/",
        ] {
            assert!(
                CloudPath::parse(bad).is_err(),
                "must reject non-canonical path {bad:?}"
            );
        }
    }

    #[test]
    fn config_rejects_bad_prefix_and_bad_endpoint() {
        assert_eq!(
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "../escape", "acct-1")
                .unwrap_err()
                .code(),
            "INVALID_TEST_PREFIX"
        );
        assert_eq!(
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHub/%2e%2e/x", "acct-1")
                .unwrap_err()
                .code(),
            "INVALID_TEST_PREFIX"
        );
        assert_eq!(
            QuarkWebDavConfig::new("https://127.0.0.1:5244", "GameHubTests", "acct-1")
                .unwrap_err()
                .code(),
            "INVALID_BASE_URL"
        );
        assert_eq!(
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests", "")
                .unwrap_err()
                .code(),
            "INVALID_ACCOUNT_ID"
        );
    }

    #[test]
    fn base_url_may_carry_a_canonical_mount_path_while_old_constructor_does_not() {
        let (endpoint, mount) = parse_loopback_base_url("http://127.0.0.1:5244/dav").unwrap();
        assert_eq!(endpoint.as_origin(), "http://127.0.0.1:5244");
        assert_eq!(mount.unwrap().as_str(), "dav");

        for (input, expected) in [
            ("http://127.0.0.1:5244", None),
            ("http://127.0.0.1:5244/", None),
            ("http://127.0.0.1:5244/dav/", Some("dav")),
            ("http://[::1]:8080/openlist/dav", Some("openlist/dav")),
            ("HTTP://127.0.0.1:80/a~1/b.c-d_e", Some("a~1/b.c-d_e")),
        ] {
            let (_, actual) = parse_loopback_base_url(input).unwrap();
            assert_eq!(actual.as_ref().map(CloudPath::as_str), expected, "{input}");
        }

        for bad in [
            "http://127.0.0.1:5244//",
            "http://127.0.0.1:5244/dav//",
            "http://127.0.0.1:5244/dav/../x",
            "http://127.0.0.1:5244/dav/./x",
            "http://127.0.0.1:5244/dav/..",
            "http://127.0.0.1:5244/dav/x/../../y",
            "http://127.0.0.1:5244/%2e%2e/dav",
            "http://127.0.0.1:5244/dav%2fx",
            "http://127.0.0.1:5244/dav?x=1",
            "http://127.0.0.1:5244/dav#frag",
            "http://127.0.0.1:5244/dav\\\\evil",
            "http://127.0.0.1:5244/dav x",
            "http://127.0.0.1:5244/dav\nx",
            "http://127.0.0.1:5244/.hidden",
            "http://127.0.0.1:5244/dav.",
            "https://127.0.0.1:5244/dav",
            "http://localhost:5244/dav",
            "http://user:pass@127.0.0.1:5244/dav",
            "http://127.0.0.1:5244@evil.test/dav",
            "http://127.0.0.1:5244:99/dav",
            "http://127.0.0.1/dav",
        ] {
            assert_eq!(
                parse_loopback_base_url(bad).unwrap_err().code(),
                "INVALID_BASE_URL",
                "must reject mounted base URL {bad:?}"
            );
        }

        let mounted =
            QuarkWebDavConfig::with_base_url("http://127.0.0.1:5244/dav/", "runs", "gamehub-t01")
                .unwrap();
        assert_eq!(mounted.base_url(), "http://127.0.0.1:5244/dav");
        assert_eq!(mounted.endpoint().as_origin(), "http://127.0.0.1:5244");
        assert_eq!(mounted.mount_path().unwrap().as_str(), "dav");
        assert_eq!(mounted.test_prefix().as_str(), "runs");

        let old = QuarkWebDavConfig::new("http://127.0.0.1:5244", "runs", "gamehub-t01").unwrap();
        assert_eq!(old.base_url(), "http://127.0.0.1:5244");
        assert_eq!(old.mount_path(), None);
        // 挂载路径不改变账号隔离模型。
        assert_eq!(old.account_root(), mounted.account_root());
        // 旧构造器仍然拒绝任何路径。
        assert!(
            QuarkWebDavConfig::new("http://127.0.0.1:5244/dav", "runs", "gamehub-t01").is_err()
        );
        assert!(mounted
            .display()
            .contains("http://127.0.0.1:5244/dav | testPrefix=runs"));
        assert!(!format!("{mounted:?}").contains("gamehub-t01"));
    }

    #[test]
    fn account_identity_is_redacted_and_directory_isolated() {
        let first = QuarkWebDavConfig::new(
            "http://127.0.0.1:5244",
            "GameHubTests/t01",
            "alice@example.test",
        )
        .unwrap();
        let first_again = QuarkWebDavConfig::new(
            "http://127.0.0.1:5244",
            "GameHubTests/t01",
            "alice@example.test",
        )
        .unwrap();
        let second = QuarkWebDavConfig::new(
            "http://127.0.0.1:5244",
            "GameHubTests/t01",
            "bob@example.test",
        )
        .unwrap();

        assert_eq!(first.account_root(), first_again.account_root());
        assert_ne!(first.account_root(), second.account_root());
        assert!(first.account_root().starts_with(first.test_prefix()));
        assert_ne!(
            first.identity().account_ref(),
            second.identity().account_ref()
        );
        assert_eq!(first.identity().account_ref().len(), 32);
        assert_eq!(
            first.identity().evidence(),
            IdentityEvidence::CallerDeclared
        );

        let debug = format!("{first:?}");
        let display = first.display();
        for text in [debug, display, first.to_string()] {
            assert!(!text.contains("alice@example.test"));
            assert!(!text.contains("token"));
        }
    }

    #[test]
    fn request_url_must_be_loopback_http_with_a_canonical_path() {
        let (endpoint, path) =
            parse_loopback_request_url("http://127.0.0.1:5244/GameHubTests/accounts/abc/save.zip")
                .unwrap();
        assert_eq!(endpoint.port(), 5244);
        assert!(!endpoint.is_ipv6());
        assert_eq!(path.as_str(), "GameHubTests/accounts/abc/save.zip");

        let (endpoint, path) =
            parse_loopback_request_url("HTTP://[::1]:8080/GameHub/a~1/b.c-d_e").unwrap();
        assert_eq!(endpoint.port(), 8080);
        assert!(endpoint.is_ipv6());
        assert_eq!(path.as_str(), "GameHub/a~1/b.c-d_e");

        for bad in [
            "",
            "http://127.0.0.1:5244",
            "http://127.0.0.1:5244/",
            "http://127.0.0.1:5244/a/",
            "http://127.0.0.1:5244/a//b",
            "http://127.0.0.1:5244/a?x=1",
            "http://127.0.0.1:5244/a#frag",
            "http://127.0.0.1:5244/a%2e%2e/b",
            "http://127.0.0.1:5244/%2e%2e/b",
            "http://127.0.0.1:5244/../b",
            "http://127.0.0.1:5244/./b",
            "http://127.0.0.1:5244/.hidden",
            "http://127.0.0.1:5244/a\\b",
            "http://127.0.0.1:5244/a b",
            "http://user:pass@127.0.0.1:5244/a",
            "http://127.0.0.1:5244@evil.test/a",
            "http://localhost:5244/a",
            "http://127.0.0.2:5244/a",
            "http://0.0.0.0:5244/a",
            "http://127.1:5244/a",
            "http://127.0.0.1:0/a",
            "http://127.0.0.1:080/a",
            "http://127.0.0.1/a",
            "https://127.0.0.1:5244/a",
            "ftp://127.0.0.1:5244/a",
            "http://[::1]/a",
            "http://[0:0:0:0:0:0:0:1]:5244/a",
            "http://127.0.0.1:5244/a\nb",
            "//127.0.0.1:5244/a",
            "http://127.0.0.1:5244//a",
        ] {
            assert_eq!(
                parse_loopback_request_url(bad).unwrap_err().code(),
                "INVALID_REQUEST_URL",
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn scope_canonical_join_is_confined_to_the_bound_account_root() {
        let config =
            QuarkWebDavConfig::new("http://[::1]:5244", "GameHubTests/t01", "account-1").unwrap();
        let scope = config.scope();
        let path = scope
            .resolve("GameHub/v1/games/game-1/snapshots/snap-1/save.zip")
            .unwrap();
        assert_eq!(
            path.full_path().as_str(),
            format!(
                "{}/GameHub/v1/games/game-1/snapshots/snap-1/save.zip",
                scope.root().as_str()
            )
        );
        // 根路径与任意后代都必须仍在测试前缀内。
        assert!(path.full_path().starts_with(scope.root()));
        assert!(path.full_path().starts_with(scope.test_prefix()));
        assert_eq!(path.scope_root(), scope.root());

        for bad in [
            "",
            "/GameHub/v1",
            "GameHub//v1",
            "GameHub/../escape",
            "../escape",
            "GameHub\\v1",
            "GameHub/%2e%2e/escape",
            "GameHub/..%2fescape",
            "GameHub/v1/",
            "GameHub/v1?x=1",
            "GameHub/v1#frag",
            "GameHub/.hidden",
        ] {
            assert_eq!(
                scope.resolve(bad).unwrap_err().code(),
                "INVALID_OPERATION_PATH",
                "must reject scoped path {bad:?}"
            );
        }
    }

    #[test]
    fn readable_cloud_paths_round_trip_through_percent_encoded_request_urls() {
        // Chinese/spaces are preserved as readable path segments and percent-encoded on
        // the wire; ASCII safe paths remain byte-identical.
        let relative =
            "GameHubTests/accounts/abc/GameHub/v1/games/王国之泪 重制版__game-1/snapshots/2026-12-25_21-30-00__snap-1/save.zip";
        let encoded = encode_cloud_path(relative);
        assert!(encoded.contains("%E7%8E%8B%E5%9B%BD%E4%B9%8B%E6%B3%AA"));
        assert!(encoded.contains("%20"));
        assert_eq!(
            encode_cloud_path("GameHub/v1/games/game-1/snapshots/snap-1/save.zip"),
            "GameHub/v1/games/game-1/snapshots/snap-1/save.zip"
        );
        let (_, parsed) =
            parse_loopback_request_url(&format!("http://127.0.0.1:5244/{encoded}")).unwrap();
        assert_eq!(parsed.as_str(), relative);
        assert_eq!(
            CloudPath::parse_readable(relative).unwrap().as_str(),
            relative
        );
        // Original strict parser stays ASCII-safe-only and keeps rejecting the readable form.
        assert!(CloudPath::parse(relative).is_err());

        // Raw (unencoded) Unicode and non-canonical percent encodings are rejected.
        for bad in [
            format!("http://127.0.0.1:5244/{relative}"),
            "http://127.0.0.1:5244/GameHub/%41".to_owned(),
            "http://127.0.0.1:5244/GameHub/a%2fb".to_owned(),
        ] {
            assert_eq!(
                parse_loopback_request_url(&bad).unwrap_err().code(),
                "INVALID_REQUEST_URL",
                "must reject {bad:?}"
            );
        }
        // Readable resolution keeps the account confinement of the existing resolver.
        let config =
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-1")
                .unwrap();
        let readable = config
            .scope()
            .resolve_readable("GameHub/v1/games/王国之泪__game-1/save.zip")
            .unwrap();
        assert!(readable.full_path().starts_with(config.scope().root()));
        assert_eq!(
            readable.relative_path(),
            "GameHub/v1/games/王国之泪__game-1/save.zip"
        );
        assert!(config
            .scope()
            .resolve_readable("GameHub/v1/../../escape")
            .is_err());
    }
}
