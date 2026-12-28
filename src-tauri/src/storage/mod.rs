//! GameHub 的网盘统一契约与回环 WebDAV 协议层。
//!
//! 协议层本身不发起网络请求：调用方必须显式注入 `Transport`。真实的
//! `LoopbackHttpTransport` 只向经 `storage::config` 验证的 `http://127.0.0.1`
//! 或 `http://[::1]` 端点发送请求，不跟随重定向、不用代理、不启用 TLS。
//! 这一层不读取浏览器/注册表/本机连接器配置，也不产生“已连接”状态；真实
//! T01/T07 验收仍须由主代理在获得回环端点、专用测试前缀和用户授权凭据后完成。

mod config;
mod credentials;
mod crypto;
mod dav_xml;
mod error;
mod layout;
mod provider;
mod readback;
mod transport;
mod webdav;

#[cfg(test)]
pub(crate) mod http_tests;
#[cfg(test)]
mod webdav_tests;

pub use config::{
    parse_loopback_base_url, parse_loopback_request_url, CloudPath, LoopbackEndpoint,
    QuarkWebDavConfig, SafeSegment, ScopedPath, WebDavScope, ACCOUNTS_NAMESPACE,
    MAX_ACCOUNT_ID_LEN, MAX_CLOUD_PATH_LEN, MAX_SAFE_SEGMENT_LEN, PROVIDER_ID,
};
pub use credentials::{
    protect_password, read_protected_password_file, read_protected_password_hex_file,
    unprotect_password_hex, validate_password, write_protected_password_file,
    write_protected_password_hex_file, DpapiCredentialSource, SecretString, MAX_DPAPI_FILE_BYTES,
    MAX_PASSWORD_CHARS, MAX_USERNAME_CHARS,
};
pub use crypto::Sha256Hex;
pub use error::{StorageError, StorageErrorKind, StorageResult};
pub(crate) use layout::cloud_archive_file;
pub use layout::{
    is_readable_snapshot_directory_name, publish_snapshot, publish_snapshot_streaming,
    sanitize_snapshot_game_name, snapshot_directory_matches_id, snapshot_wall_clock_timestamp,
    PublishedSnapshot, SafeId, ScopedSnapshotPaths, SnapshotLayout, CLOUD_LAYOUT_ROOT,
    CLOUD_LAYOUT_VERSION, DEFAULT_SNAPSHOT_GAME_NAME, MAX_SNAPSHOT_GAME_NAME_CHARS,
    READABLE_DIRECTORY_SEPARATOR, SNAPSHOT_ARCHIVE_FILE, SNAPSHOT_MANIFEST_FILE,
    SNAPSHOT_TIME_DIRECTORY_FORMAT,
};
pub use provider::{
    Capability, DownloadedObject, IdentityEvidence, ListChildrenRequest, ListCursor, ListPage,
    ObjectMeta, PutCondition, PutOutcome, RemoteEntry, RemoteKind, StorageCapabilities,
    StorageIdentity, StorageProvider, StreamingStorageProvider, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT,
};
pub use readback::{verify_reader, ExpectedObject, ReadbackVersion, VerifiedReadback};
pub(crate) use transport::on_cooldown;
pub use transport::{
    CredentialError, CredentialSource, HttpMethod, HttpRequest, HttpResponse, HttpResponseHead,
    LoopbackHttpTransport, RetryClock, SecretHeader, SystemClock, Transport, TransportFailure,
    TransportFailureKind, CONNECT_TIMEOUT, MAX_BUFFERED_STREAM_FALLBACK, READ_IDLE_TIMEOUT,
};
pub use webdav::{
    CollectionOutcome, HeadMetadata, WebDavProvider, MAX_AUTOMATIC_RETRY_DELAY, MAX_READ_RETRIES,
    READ_RETRY_BACKOFF,
};
