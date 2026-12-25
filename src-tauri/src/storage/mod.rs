//! GameHub 的网盘统一契约与纯逻辑回环 WebDAV 协议层。
//!
//! 这一层不发起真实网络请求、不读取浏览器/注册表/本机连接器配置，也不产生
//! “已连接”状态。真实 T01 验证必须由主代理在获得回环端点、专用测试前缀和
//! 用户授权的凭据后另行完成；这里只提供可注入 `Transport` 的可测试协议逻辑。

mod config;
mod crypto;
mod dav_xml;
mod error;
mod layout;
mod provider;
mod readback;
mod transport;
mod webdav;

#[cfg(test)]
mod webdav_tests;

pub use config::{
    CloudPath, LoopbackEndpoint, QuarkWebDavConfig, SafeSegment, ScopedPath, WebDavScope,
    ACCOUNTS_NAMESPACE, MAX_ACCOUNT_ID_LEN, MAX_CLOUD_PATH_LEN, MAX_SAFE_SEGMENT_LEN, PROVIDER_ID,
};
pub use crypto::Sha256Hex;
pub use error::{StorageError, StorageErrorKind, StorageResult};
pub use layout::{
    publish_snapshot, PublishedSnapshot, SafeId, ScopedSnapshotPaths, SnapshotLayout,
    CLOUD_LAYOUT_ROOT, CLOUD_LAYOUT_VERSION, SNAPSHOT_ARCHIVE_FILE, SNAPSHOT_MANIFEST_FILE,
};
pub use provider::{
    Capability, DownloadedObject, IdentityEvidence, ListChildrenRequest, ListCursor, ListPage,
    ObjectMeta, PutCondition, PutOutcome, RemoteEntry, RemoteKind, StorageCapabilities,
    StorageIdentity, StorageProvider, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT,
};
pub use readback::{verify_reader, ExpectedObject, ReadbackVersion, VerifiedReadback};
pub use transport::{
    CredentialError, CredentialSource, HttpMethod, HttpRequest, HttpResponse, RetryClock,
    SecretHeader, SystemClock, Transport, TransportFailure, TransportFailureKind,
};
pub use webdav::{
    CollectionOutcome, HeadMetadata, WebDavProvider, MAX_AUTOMATIC_RETRY_DELAY, MAX_READ_RETRIES,
    READ_RETRY_BACKOFF,
};
