use crate::storage::config::ScopedPath;
use crate::storage::error::StorageResult;
use crate::storage::readback::{ExpectedObject, VerifiedReadback};
use std::fmt;
use std::io::{Read, Write};

pub const DEFAULT_LIST_LIMIT: u16 = 100;
pub const MAX_LIST_LIMIT: u16 = 500;

/// 能力只有四种状态。默认全部是 `Unknown`；只有 T01 留下真实、可复现证据后，
/// 调用方才可以把对应能力改为 `VerifiedSupported`/`VerifiedUnsupported`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    Unknown,
    Unverified,
    VerifiedSupported,
    VerifiedUnsupported,
}

impl Capability {
    /// 只有明确验证过的支持才算“已支持”；未知、未验证和已验证不支持都是 false。
    pub fn is_supported(self) -> bool {
        matches!(self, Capability::VerifiedSupported)
    }

    pub fn is_unknown(self) -> bool {
        matches!(self, Capability::Unknown)
    }
}

/// 默认不宣称任何上传、分片、续传或重新授权能力。构造 T01 证据前保持默认值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageCapabilities {
    pub upload: Capability,
    pub multipart_upload: Capability,
    pub resumable_upload: Capability,
    pub resumable_download: Capability,
    pub reauthorize: Capability,
}

impl Default for StorageCapabilities {
    fn default() -> Self {
        Self {
            upload: Capability::Unknown,
            multipart_upload: Capability::Unknown,
            resumable_upload: Capability::Unknown,
            resumable_download: Capability::Unknown,
            reauthorize: Capability::Unknown,
        }
    }
}

impl StorageCapabilities {
    pub fn all_unknown() -> Self {
        Self::default()
    }
}

/// 身份来自调用方提供的授权上下文。本协议层没有探测账号信息，也不把绑定声明
/// 当作服务端已核验的身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityEvidence {
    CallerDeclared,
    ServerVerified,
}

/// 脱敏后的网盘身份。原始账号标识只以 `account_ref`（SHA-256 前 128 位）
/// 和脱敏 label 的形式出现；`label` 由调用方传入时应已脱敏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageIdentity {
    provider: &'static str,
    account_ref: String,
    label: String,
    evidence: IdentityEvidence,
}

impl StorageIdentity {
    pub(crate) fn new(
        provider: &'static str,
        account_ref: String,
        label: String,
        evidence: IdentityEvidence,
    ) -> Self {
        Self {
            provider,
            account_ref,
            label,
            evidence,
        }
    }

    pub fn provider(&self) -> &str {
        self.provider
    }

    /// 稳定的非敏感账号引用，同时用于账号目录隔离。
    pub fn account_ref(&self) -> &str {
        &self.account_ref
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn evidence(&self) -> IdentityEvidence {
        self.evidence
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteKind {
    File,
    Collection,
}

/// `PROPFIND`/`HEAD` 能给出的元数据。`etag` 只作为版本/并发线索，不当作内容摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    pub kind: RemoteKind,
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// 可选的适配器扩展版本头，当前仅识别 `X-GameHub-Version`。
    pub version: Option<String>,
}

/// 列表游标是上一页最后一个条目的安全名称，不包含路径或凭证。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCursor(String);

impl ListCursor {
    pub(crate) fn new(last_name: &str) -> Self {
        Self(last_name.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListChildrenRequest {
    pub limit: u16,
    pub cursor: Option<ListCursor>,
}

impl Default for ListChildrenRequest {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIST_LIMIT,
            cursor: None,
        }
    }
}

impl ListChildrenRequest {
    pub fn first_page(limit: u16) -> Self {
        Self {
            limit,
            cursor: None,
        }
    }
}

/// 列表直接子项。`name` 已通过安全段校验；`path` 已绑定到当前账号根。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: ScopedPath,
    pub kind: RemoteKind,
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPage {
    pub entries: Vec<RemoteEntry>,
    pub next_cursor: Option<ListCursor>,
}

/// 写入前置条件。没有“无条件覆盖”：默认只允许创建新对象，或按 ETag 做 CAS。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PutCondition {
    #[default]
    CreateOnly,
    MatchEtag(String),
}

/// 写结果。`Acknowledged` 只表示服务端回了 2xx，不表示内容已被独立校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOutcome {
    Acknowledged {
        status: u16,
        etag: Option<String>,
    },
    /// 写响应丢失后立即只读核对原路径，完整内容与本次写入一致。
    ConfirmedAfterLostResponse {
        readback: VerifiedReadback,
    },
    /// 创建前置条件失败后，原路径已存在且完整回读与本次内容一致（幂等续跑）。
    AlreadyPresentVerified {
        readback: VerifiedReadback,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub struct DownloadedObject {
    body: Vec<u8>,
    etag: Option<String>,
    version: Option<String>,
}

impl DownloadedObject {
    pub(crate) fn new(body: Vec<u8>, etag: Option<String>, version: Option<String>) -> Self {
        Self {
            body,
            etag,
            version,
        }
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub fn into_parts(self) -> (Vec<u8>, Option<String>, Option<String>) {
        (self.body, self.etag, self.version)
    }
}

impl fmt::Debug for DownloadedObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadedObject")
            .field("body_len", &self.body.len())
            .field("etag", &self.etag)
            .field("version", &self.version)
            .finish()
    }
}

/// 所有真实/测试网盘适配器对任务层暴露的唯一契约。
///
/// **缓冲边界**：这些方法使用 `&[u8]` / `Vec<u8>`，会把对象整块放进内存，只适用于
/// 有界的小对象（元数据、清单、测试夹具）。不能用它们处理 2 GiB 快照；大对象必须
/// 走 [`StreamingStorageProvider`] 的 `put_streaming` / `readback_streaming`。
///
/// 实现必须：只操作绑定目录；`get`/`readback` 独立完整读取，不能以缓存或 ETag
/// 命中代替校验；`put` 不得自动重试写请求；`readback` 只有完整长度与 SHA-256
/// 都匹配时才返回成功。
pub trait StorageProvider {
    fn identity(&self) -> &StorageIdentity;

    fn capabilities(&self) -> &StorageCapabilities;

    /// 分页列出某目录的直接子项，按 `name` 的字节序排序。
    fn list_children(
        &mut self,
        directory: &ScopedPath,
        request: ListChildrenRequest,
    ) -> StorageResult<ListPage>;

    /// 固定路径写入（缓冲接口，整块数据已在内存；大对象用 `put_streaming`）。
    /// `CreateOnly` 使用 `If-None-Match: *`；不得无条件覆盖。
    fn put(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
        condition: PutCondition,
    ) -> StorageResult<PutOutcome>;

    /// 独立完整 GET（缓冲接口，整个对象进入内存；大对象用 `readback_streaming`）。
    /// 不得以任何缓存命中返回。
    fn get(&mut self, path: &ScopedPath) -> StorageResult<DownloadedObject>;

    /// `PROPFIND Depth: 0` 语义；不存在返回 `Ok(None)`。
    fn stat(&mut self, path: &ScopedPath) -> StorageResult<Option<ObjectMeta>>;

    /// 独立完整回读并校验长度 + SHA-256（如预期提供 ETag，还核对 ETag）。
    /// 这是缓冲接口；大对象必须用 `readback_streaming`。
    fn readback(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
    ) -> StorageResult<VerifiedReadback>;

    /// 明确的重新授权入口。实现不得自动在普通请求中触发交互式授权。
    fn reauthorize(&mut self) -> StorageResult<()>;
}

/// 可选的大对象流式扩展。单独成 trait，避免 `StorageProvider` 的既有 fake/实现
/// 被迫新增方法；`WebDavProvider` 对任何 `Transport` 都实现它（旧 Transport 的
/// 流式方法只在 8 MiB 兜底上限内工作，见 `Transport::send_write_streaming`）。
///
/// 这两个方法不得把整个对象放进内存。调用方必须把 `expected` 当作冻结输入：
/// `expected.length` 同时是 PUT 的 Content-Length 与读回的期望长度；`expected.sha256`
/// 用于写响应丢失后的原路径只读核对、以及流式回读的完整校验。
pub trait StreamingStorageProvider: StorageProvider {
    /// 从 `reader` 读取恰好 `expected.length` 字节并 PUT 到固定路径，不缓冲整文件。
    /// 2xx 只代表服务端确认；实现会核对实际读到的字节数与 SHA-256 是否等于
    /// `expected`，不一致返回 `IntegrityMismatch`，不得当作上传成功。
    fn put_streaming(
        &mut self,
        path: &ScopedPath,
        reader: Box<dyn Read + Send>,
        expected: &ExpectedObject,
        condition: PutCondition,
    ) -> StorageResult<PutOutcome>;

    /// 完整 GET 并逐块计算 SHA-256；`destination` 为 Some 时同时写入该目标。
    /// 只有完整长度、摘要和（若预期提供）ETag 都匹配才返回成功。
    /// 失败时 `destination` 可能已经写入了部分或全部字节，调用方必须丢弃/截断它。
    fn readback_streaming(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
        destination: Option<&mut dyn Write>,
    ) -> StorageResult<VerifiedReadback>;
}
