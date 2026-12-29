use std::io::{self, Cursor, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};

use super::config::{
    encode_cloud_path, CloudPath, LoopbackEndpoint, QuarkWebDavConfig, ScopedPath, WebDavScope,
};
use super::crypto::{Sha256, Sha256Hex};
use super::dav_xml::parse_multistatus;
use super::error::{StorageError, StorageErrorKind, StorageResult};
use super::provider::{
    DownloadedObject, ListChildrenRequest, ListCursor, ListPage, ObjectMeta, PutCondition,
    PutOutcome, RemoteEntry, RemoteKind, StorageCapabilities, StorageIdentity, StorageProvider,
    StreamingStorageProvider, MAX_LIST_LIMIT,
};
use super::readback::{
    verify_reader, ExpectedObject, ReadbackSink, ReadbackVersion, VerifiedReadback,
};
use super::transport::{
    CredentialSource, HttpMethod, HttpRequest, HttpResponse, RetryClock, SystemClock, Transport,
    TransportFailureKind,
};

/// 只读请求在第一次尝试之外最多再自动重试 2 次（总共最多 3 次尝试）。
pub const MAX_READ_RETRIES: u32 = 2;
/// 规范默认退避：第一次重试 1 s，第二次 3 s；服务端 `Retry-After` 更大时遵守提示。
pub const READ_RETRY_BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// 超过这个上限的限流等待不自动睡眠，直接把带 `retry_after` 的错误交回调用方。
pub const MAX_AUTOMATIC_RETRY_DELAY: Duration = Duration::from_secs(30);

const PROPFIND_BODY: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
    "<d:propfind xmlns:d=\"DAV:\"><d:prop>",
    "<d:resourcetype/><d:getcontentlength/><d:getetag/><d:getlastmodified/>",
    "</d:prop></d:propfind>"
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadMetadata {
    pub length: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionOutcome {
    Created,
    AlreadyExisted,
    /// MKCOL 的响应丢失，随后只读查询原路径确认目录已存在。
    ConfirmedAfterLostResponse,
}

/// 基于可注入 `Transport` 的回环 WebDAV 提供方。
///
/// 本类型不隐式创建网络客户端、缓存或“已连接”状态：调用方必须显式注入
/// `LoopbackHttpTransport`（真实、仅回环）或测试替身。所有请求 URL 都从
/// `scope.root()` 下的规范路径生成；凭据只经 `CredentialSource` 回调在发送时取得。
/// 能力声明默认仍为 `Unknown`，构造真实提供方不会自动宣称 T01/T07 能力。
pub struct WebDavProvider<T, C, K = SystemClock> {
    config: QuarkWebDavConfig,
    transport: T,
    credentials: C,
    clock: K,
    capabilities: StorageCapabilities,
}

impl<T: Transport, C: CredentialSource> WebDavProvider<T, C, SystemClock> {
    /// 使用真实时钟的构造入口。测试应使用 `with_clock` 注入假时钟，避免真实等待。
    pub fn new(config: QuarkWebDavConfig, transport: T, credentials: C) -> Self {
        Self::with_clock(config, transport, credentials, SystemClock)
    }
}

impl<T: Transport, C: CredentialSource, K: RetryClock> WebDavProvider<T, C, K> {
    /// 所有能力默认 `Unknown`；T01 留下实测证据后才可通过 `with_capabilities` 声明。
    pub fn with_clock(config: QuarkWebDavConfig, transport: T, credentials: C, clock: K) -> Self {
        Self {
            config,
            transport,
            credentials,
            clock,
            capabilities: StorageCapabilities::default(),
        }
    }

    pub fn with_capabilities(mut self, capabilities: StorageCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn config(&self) -> &QuarkWebDavConfig {
        &self.config
    }

    pub fn scope(&self) -> &WebDavScope {
        self.config.scope()
    }

    pub fn endpoint(&self) -> &LoopbackEndpoint {
        self.config.endpoint()
    }

    fn check_scoped(&self, path: &ScopedPath) -> StorageResult<()> {
        if path.belongs_to(self.config.scope()) {
            Ok(())
        } else {
            Err(StorageError::forbidden(
                "PATH_OUT_OF_SCOPE",
                "路径不在当前绑定的账号目录内，拒绝跨账号或越界访问",
            ))
        }
    }

    fn url_for(&self, path: &CloudPath) -> String {
        // 可读目录段（中文、空格等）必须按 UTF-8 百分号编码进入 HTTP 请求目标；
        // 旧 ASCII 安全路径编码后逐字节不变。
        let encoded = encode_cloud_path(path.as_str());
        match self.config.mount_path() {
            Some(mount) => format!(
                "{}/{}/{}",
                self.config.endpoint().as_origin(),
                mount.as_str(),
                encoded
            ),
            None => format!("{}/{}", self.config.endpoint().as_origin(), encoded),
        }
    }

    fn build_propfind_request(&self, path: &CloudPath, depth: u8) -> HttpRequest {
        HttpRequest::new(
            HttpMethod::Propfind,
            self.url_for(path),
            vec![
                ("Depth".to_owned(), depth.to_string()),
                (
                    "Content-Type".to_owned(),
                    "application/xml; charset=utf-8".to_owned(),
                ),
            ],
            PROPFIND_BODY.as_bytes().to_vec(),
        )
    }

    fn build_mkcol_request(&self, path: &CloudPath) -> HttpRequest {
        HttpRequest::new(
            HttpMethod::Mkcol,
            self.url_for(path),
            Vec::new(),
            Vec::new(),
        )
    }

    fn build_get_request(&self, path: &CloudPath) -> HttpRequest {
        HttpRequest::new(
            HttpMethod::Get,
            self.url_for(path),
            vec![("Accept-Encoding".to_owned(), "identity".to_owned())],
            Vec::new(),
        )
    }

    fn build_head_request(&self, path: &CloudPath) -> HttpRequest {
        HttpRequest::new(
            HttpMethod::Head,
            self.url_for(path),
            vec![("Accept-Encoding".to_owned(), "identity".to_owned())],
            Vec::new(),
        )
    }

    fn build_delete_request(&self, path: &CloudPath) -> HttpRequest {
        HttpRequest::new(
            HttpMethod::Delete,
            self.url_for(path),
            Vec::new(),
            Vec::new(),
        )
    }

    fn put_headers(condition: &PutCondition) -> StorageResult<Vec<(String, String)>> {
        let mut headers = vec![(
            "Content-Type".to_owned(),
            "application/octet-stream".to_owned(),
        )];
        match condition {
            PutCondition::CreateOnly => {
                headers.push(("If-None-Match".to_owned(), "*".to_owned()));
            }
            PutCondition::MatchEtag(etag) => {
                if !valid_etag_header_value(etag) || etag == "*" {
                    return Err(StorageError::non_retryable(
                        "INVALID_ETAG",
                        "ETag 必须是可由 HTTP 头发送的具体实体标签，不能是通配符或含换行",
                    ));
                }
                headers.push(("If-Match".to_owned(), etag.clone()));
            }
        }
        Ok(headers)
    }

    fn build_put_request(
        &self,
        path: &CloudPath,
        data: &[u8],
        condition: &PutCondition,
    ) -> StorageResult<HttpRequest> {
        Ok(HttpRequest::new(
            HttpMethod::Put,
            self.url_for(path),
            Self::put_headers(condition)?,
            data.to_vec(),
        ))
    }

    /// 流式 PUT 的请求描述：body 留空，Content-Length 由 Transport 根据
    /// `ExpectedObject.length` 设置（协议层不把长度塞进 HttpRequest 头，避免与
    /// 缓冲 `send` 重复设置）。
    fn build_put_stream_request(
        &self,
        path: &CloudPath,
        condition: &PutCondition,
    ) -> StorageResult<HttpRequest> {
        Ok(HttpRequest::new(
            HttpMethod::Put,
            self.url_for(path),
            Self::put_headers(condition)?,
            Vec::new(),
        ))
    }

    /// 独立 HEAD 探测。不是完整回读，不能据此判定校验通过；只读重试规则与 GET 相同。
    pub fn head(&mut self, path: &ScopedPath) -> StorageResult<Option<HeadMetadata>> {
        self.check_scoped(path)?;
        let request = self.build_head_request(path.full_path());
        let response = self.send_read(&request)?;
        let status = response.status();
        if (200..=299).contains(&status) {
            let length = match response.header("content-length") {
                Some(value) => Some(value.trim().parse::<u64>().map_err(|_| {
                    StorageError::integrity(
                        "INVALID_CONTENT_LENGTH",
                        "HEAD 响应的 Content-Length 无法解析",
                    )
                    .with_status(status)
                })?),
                None => None,
            };
            Ok(Some(HeadMetadata {
                length,
                etag: response.header("etag").map(str::to_owned),
                last_modified: response.header("last-modified").map(str::to_owned),
                version: response.header("x-gamehub-version").map(str::to_owned),
            }))
        } else if status == 404 {
            Ok(None)
        } else {
            Err(error_for_status(status, None))
        }
    }

    /// 只读连接探针：对绑定的 `testPrefix` 根执行一次 `PROPFIND Depth: 0`。
    ///
    /// 不创建目录、不 PUT、不 MKCOL，也不以任何本地缓存冒充远端可用。成功只说明
    /// 凭据可以访问目录；协议层没有核验账号身份，[`StorageIdentity`] 仍是调用方
    /// 声明的 `CallerDeclared`。
    pub fn probe_test_prefix(&mut self) -> StorageResult<()> {
        let prefix = self.config.test_prefix().clone();
        match self.propfind_resource(&prefix)? {
            Some(meta) if meta.kind == RemoteKind::Collection => Ok(()),
            Some(_) => Err(StorageError::non_retryable(
                "TEST_PREFIX_NOT_A_COLLECTION",
                "已配置的测试前缀不是目录；只读检查不会修改远端",
            )),
            None => Err(StorageError::non_retryable(
                "TEST_PREFIX_NOT_FOUND",
                "已配置的测试前缀在远端不存在；只读检查不会创建目录",
            )
            .with_status(404)),
        }
    }

    /// 确保该目录存在：只 MKCOL 缺失的目录，绝不删除。目录必须位于当前账号根下。
    pub fn ensure_directory(&mut self, path: &ScopedPath) -> StorageResult<CollectionOutcome> {
        self.check_scoped(path)?;
        let target = path.full_path().clone();
        self.ensure_collection_path(&target)
    }

    /// Rate-limit-conscious upload helper. A new snapshot always uses a fresh
    /// timestamp+snapshotId directory, so try the final MKCOL directly instead of spending
    /// three PROPFINDs finding the deepest existing parent. If a parent is missing (first
    /// upload for a game), fall back to the regular ancestor-aware ensure path.
    pub fn ensure_directory_for_upload(
        &mut self,
        path: &ScopedPath,
    ) -> StorageResult<CollectionOutcome> {
        self.check_scoped(path)?;
        let target = path.full_path().clone();
        let prefix = self.config.test_prefix();
        let target_segments = target.segment_count();
        if target_segments <= prefix.segment_count() || !target.starts_with(prefix) {
            return Err(StorageError::forbidden(
                "PATH_OUT_OF_SCOPE",
                "目录创建目标不在绑定的测试前缀内",
            ));
        }
        match self.mkcol(&target) {
            Ok(CollectionOutcome::Created) => {
                self.wait_for_collection_visible(&target)?;
                Ok(CollectionOutcome::Created)
            }
            Ok(outcome) => Ok(outcome),
            Err(error) if matches!(error.code(), "MKCOL_PARENT_MISSING" | "CONFLICT") => {
                self.ensure_collection_path(&target)
            }
            Err(error) => Err(error),
        }
    }

    fn wait_for_collection_visible(&mut self, directory: &CloudPath) -> StorageResult<()> {
        let started = Instant::now();
        let mut delay = Duration::from_secs(1);
        loop {
            match self.propfind_resource(directory) {
                Ok(Some(meta)) if meta.kind == RemoteKind::Collection => return Ok(()),
                Ok(Some(_)) => return Err(collection_conflict()),
                Ok(None) | Err(_) if started.elapsed() < Duration::from_secs(180) => {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(5));
                }
                Ok(None) => return Err(StorageError::non_retryable(
                    "MKCOL_VISIBILITY_TIMEOUT",
                    "远端接受了 MKCOL，但新建目录在等待后仍不可见；未继续上传或删除任何本地文件",
                )),
                Err(error) => return Err(error),
            }
        }
    }

    fn ensure_collection_path(&mut self, target: &CloudPath) -> StorageResult<CollectionOutcome> {
        let prefix = self.config.test_prefix();
        let prefix_segments = prefix.segment_count();
        let target_segments = target.segment_count();
        if target_segments <= prefix_segments || !target.starts_with(prefix) {
            return Err(StorageError::forbidden(
                "PATH_OUT_OF_SCOPE",
                "目录创建目标不在绑定的测试前缀内",
            ));
        }

        // Fast path: the target already exists. This avoids walking every ancestor with
        // separate PROPFIND requests (important with Quark rate limiting / cache disabled).
        match self.propfind_resource(target) {
            Ok(Some(meta)) if meta.kind == RemoteKind::Collection => {
                return Ok(CollectionOutcome::AlreadyExisted);
            }
            Ok(Some(_)) => return Err(collection_conflict()),
            Ok(None) => {}
            Err(error) if matches!(error.code(), "CONFLICT" | "OBJECT_NOT_FOUND") => {}
            Err(error) => return Err(error),
        }

        // Find the deepest existing ancestor (at least the configured prefix). This needs
        // only one probe per missing level and avoids querying all existing ancestors.
        let mut existing_depth = prefix_segments;
        for count in (prefix_segments..target_segments).rev() {
            let directory = target.ancestor(count).ok_or_else(|| {
                StorageError::non_retryable("INVALID_OPERATION_PATH", "无法解析目录祖先路径")
            })?;
            match self.propfind_resource(&directory) {
                Ok(Some(meta)) if meta.kind == RemoteKind::Collection => {
                    existing_depth = count;
                    break;
                }
                Ok(Some(_)) => return Err(collection_conflict()),
                Ok(None) => {}
                Err(error) if matches!(error.code(), "CONFLICT" | "OBJECT_NOT_FOUND") => {}
                Err(error) => return Err(error),
            }
        }

        let mut last = CollectionOutcome::AlreadyExisted;
        for count in (existing_depth + 1)..=target_segments {
            let directory = target.ancestor(count).ok_or_else(|| {
                StorageError::non_retryable("INVALID_OPERATION_PATH", "无法解析目录祖先路径")
            })?;
            // OpenList can accept MKCOL for a new parent before that parent is visible to
            // a following child MKCOL (observed as 409). Retry the idempotent MKCOL with
            // slow bounded backoff; never re-issue file PUTs under this reconciliation.
            let started = Instant::now();
            let mut delay = Duration::from_secs(1);
            let mut last_error: Option<StorageError> = None;
            last = loop {
                match self.ensure_single_collection(&directory) {
                    Ok(outcome) => break outcome,
                    Err(error)
                        if matches!(error.code(), "MKCOL_PARENT_MISSING" | "CONFLICT")
                            && started.elapsed() < Duration::from_secs(180) =>
                    {
                        last_error = Some(error);
                        std::thread::sleep(delay);
                        delay = (delay * 2).min(Duration::from_secs(5));
                    }
                    Err(error) => return Err(last_error.unwrap_or(error)),
                }
            };
            // Only new directories need a visibility wait. Poll slowly (starting at 1s)
            // so a cache-disabled Quark mount is not pushed into its own rate limiter.
            if last != CollectionOutcome::AlreadyExisted {
                let started = Instant::now();
                let mut delay = Duration::from_secs(1);
                loop {
                    match self.propfind_resource(&directory) {
                        Ok(Some(meta)) if meta.kind == RemoteKind::Collection => break,
                        Ok(Some(_)) => return Err(collection_conflict()),
                        Ok(None) | Err(_) if started.elapsed() < Duration::from_secs(180) => {
                            std::thread::sleep(delay);
                            delay = (delay * 2).min(Duration::from_secs(5));
                        }
                        Ok(None) => {
                            return Err(StorageError::non_retryable(
                                "MKCOL_VISIBILITY_TIMEOUT",
                                "远端接受了 MKCOL，但新建目录在等待后仍不可见；未继续上传或删除任何本地文件",
                            ))
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        Ok(last)
    }

    fn ensure_single_collection(&mut self, full: &CloudPath) -> StorageResult<CollectionOutcome> {
        match self.propfind_resource(full)? {
            Some(meta) if meta.kind == RemoteKind::Collection => {
                Ok(CollectionOutcome::AlreadyExisted)
            }
            Some(_) => Err(collection_conflict()),
            None => self.mkcol(full),
        }
    }

    fn mkcol(&mut self, full: &CloudPath) -> StorageResult<CollectionOutcome> {
        let request = self.build_mkcol_request(full);
        match self.transport.send(&request, &mut self.credentials) {
            Ok(response) => {
                let status = response.status();
                match status {
                    200 | 201 | 204 => Ok(CollectionOutcome::Created),
                    401 => {
                        self.credentials.invalidate();
                        Err(
                            StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                                .with_status(status),
                        )
                    }
                    403 => Err(error_for_status(status, None)),
                    405 => match self.propfind_resource(full)? {
                        Some(meta) if meta.kind == RemoteKind::Collection => {
                            Ok(CollectionOutcome::AlreadyExisted)
                        }
                        Some(_) => Err(collection_conflict()),
                        None => Err(StorageError::non_retryable(
                            "COLLECTION_CONFLICT",
                            "MKCOL 被拒绝，且只读查询无法确认目录已存在",
                        )
                        .with_status(status)),
                    },
                    409 => Err(StorageError::non_retryable(
                        "MKCOL_PARENT_MISSING",
                        "上级目录不存在；测试前缀必须由用户预先创建并确认",
                    )
                    .with_status(status)),
                    429 => Err(error_for_status(
                        status,
                        parse_retry_after(response.header("retry-after"), self.clock.now()),
                    )),
                    507 => Err(error_for_status(status, None)),
                    408 | 500 | 502 | 503 | 504 => self.reconcile_mkcol(full),
                    _ => Err(error_for_status(status, None)),
                }
            }
            Err(failure) => match failure.kind() {
                TransportFailureKind::CredentialsUnavailable => {
                    self.credentials.invalidate();
                    Err(StorageError::auth_required(
                        "CREDENTIALS_UNAVAILABLE",
                        "尚未提供可用的授权凭据，请先授权",
                    ))
                }
                _ => self.reconcile_mkcol(full),
            },
        }
    }

    /// MKCOL 响应丢失后只查询原路径，不重发 MKCOL、不换名。
    fn reconcile_mkcol(&mut self, full: &CloudPath) -> StorageResult<CollectionOutcome> {
        match self.propfind_resource(full) {
            Ok(Some(meta)) if meta.kind == RemoteKind::Collection => {
                Ok(CollectionOutcome::ConfirmedAfterLostResponse)
            }
            Ok(Some(_)) => Err(collection_conflict()),
            Ok(None) => Err(StorageError::unknown_outcome(
                "MKCOL_OUTCOME_UNKNOWN",
                "创建目录的响应丢失且原路径当前不可见；请只读核对原路径，不要自动重发或换名",
            )),
            Err(_) => Err(StorageError::unknown_outcome(
                "MKCOL_OUTCOME_UNKNOWN",
                "创建目录的响应丢失且暂时无法核对原路径；请只读核对原路径，不要自动重发或换名",
            )),
        }
    }

    fn propfind_resource(&mut self, full: &CloudPath) -> StorageResult<Option<ObjectMeta>> {
        let request = self.build_propfind_request(full, 0);
        let response = self.send_read(&request)?;
        let status = response.status();
        if status == 404 {
            return Ok(None);
        }
        if status != 207 {
            return Err(error_for_status(status, None));
        }
        let text = std::str::from_utf8(response.body()).map_err(|_| invalid_dav_body())?;
        let resources = parse_multistatus(text)?;
        let mut saw_not_found = false;
        for resource in &resources {
            let href_full = self.resolve_href(&resource.href, full, false)?;
            if href_full != *full {
                return Err(href_rejected());
            }
            if let Some(code) = resource.status {
                if code == 404 {
                    saw_not_found = true;
                    continue;
                }
                if code == 401 {
                    self.credentials.invalidate();
                    return Err(
                        StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                            .with_status(code),
                    );
                }
                return Err(error_for_status(code, None));
            }
            return Ok(Some(ObjectMeta {
                kind: if resource.collection {
                    RemoteKind::Collection
                } else {
                    RemoteKind::File
                },
                size: if resource.collection {
                    None
                } else {
                    resource.length
                },
                etag: resource.etag.clone(),
                last_modified: resource.last_modified.clone(),
                version: None,
            }));
        }
        if saw_not_found {
            Ok(None)
        } else {
            Err(StorageError::non_retryable(
                "INVALID_DAV_RESPONSE",
                "WebDAV 属性响应未包含目标资源",
            ))
        }
    }

    /// Permanently delete one scoped snapshot directory (WebDAV DELETE). Missing paths
    /// are treated as already deleted. This is only called after an explicit user
    /// confirmation or by retention cleanup for positively tagged automatic backups.
    pub fn delete_scoped(&mut self, path: &ScopedPath) -> StorageResult<()> {
        self.check_scoped(path)?;
        let request = self.build_delete_request(path.full_path());
        match self.transport.send(&request, &mut self.credentials) {
            Ok(response) => {
                let status = response.status();
                match status {
                    200 | 204 | 404 => Ok(()),
                    202 | 207 | 500..=599 => Err(StorageError::unknown_outcome(
                        "CLOUD_DELETE_OUTCOME_UNKNOWN",
                        "未确认云端版本已删除，请刷新列表核对",
                    )
                    .with_status(status)),
                    401 => {
                        self.credentials.invalidate();
                        Err(
                            StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                                .with_status(status),
                        )
                    }
                    429 => Err(error_for_status(
                        status,
                        parse_retry_after(response.header("retry-after"), self.clock.now()),
                    )),
                    _ => Err(error_for_status(status, None)),
                }
            }
            Err(_) => Err(StorageError::unknown_outcome(
                "CLOUD_DELETE_OUTCOME_UNKNOWN",
                "删除云端快照的结果未知；请刷新云端列表确认，不要立即重复删除",
            )),
        }
    }

    fn get_impl(&mut self, path: &ScopedPath) -> StorageResult<DownloadedObject> {
        self.check_scoped(path)?;
        let request = self.build_get_request(path.full_path());
        let response = self.send_read(&request)?;
        let status = response.status();
        if status != 200 {
            return Err(match status {
                404 => StorageError::non_retryable("OBJECT_NOT_FOUND", "远端对象不存在"),
                206 => StorageError::non_retryable(
                    "PARTIAL_CONTENT_REFUSED",
                    "回读拒绝部分响应；必须完整 GET 后才能校验",
                ),
                _ => error_for_status(status, None),
            }
            .with_status(status));
        }

        if let Some(raw_length) = response.header("content-length") {
            let declared = raw_length.trim().parse::<u64>().map_err(|_| {
                StorageError::integrity(
                    "INVALID_CONTENT_LENGTH",
                    "回读响应的 Content-Length 无法解析",
                )
                .with_status(status)
            })?;
            if declared != response.body().len() as u64 {
                return Err(StorageError::integrity(
                    "CONTENT_LENGTH_MISMATCH",
                    "回读响应体长度与 Content-Length 不一致",
                )
                .with_status(status));
            }
        }

        let etag = response.header("etag").map(str::to_owned);
        let version = response.header("x-gamehub-version").map(str::to_owned);
        Ok(DownloadedObject::new(response.into_body(), etag, version))
    }

    /// 有界缓冲 GET：只读取 `max_len` 字节以内的对象，超限立即失败，不把整个
    /// 大对象读进内存。用于 manifest 这类有硬上限的小对象；成功返回原始字节。
    pub fn get_bounded(&mut self, path: &ScopedPath, max_len: u64) -> StorageResult<Vec<u8>> {
        self.get_bounded_with_etag(path, max_len)
            .map(|(bytes, _)| bytes)
    }

    pub(crate) fn get_bounded_with_etag(
        &mut self,
        path: &ScopedPath,
        max_len: u64,
    ) -> StorageResult<(Vec<u8>, Option<String>)> {
        self.check_scoped(path)?;
        let request = self.build_get_request(path.full_path());
        let mut retry_index: u32 = 0;
        loop {
            let mut sink = BoundedBuffer::new(max_len);
            let attempt =
                self.transport
                    .send_read_streaming(&request, &mut self.credentials, &mut sink);
            let overflowed = sink.overflowed;
            let (error, hint): (StorageError, Option<Duration>) = match attempt {
                Ok(head) => {
                    let status = head.status();
                    if status == 200 {
                        if overflowed {
                            return Err(StorageError::integrity(
                                "OBJECT_TOO_LARGE",
                                "远端对象超过允许读取的大小上限，已拒绝",
                            ));
                        }
                        if let Some(raw_length) = head.header("content-length") {
                            let declared = raw_length.trim().parse::<u64>().map_err(|_| {
                                StorageError::integrity(
                                    "INVALID_CONTENT_LENGTH",
                                    "读取响应的 Content-Length 无法解析",
                                )
                                .with_status(status)
                            })?;
                            if declared != sink.bytes.len() as u64 {
                                return Err(StorageError::integrity(
                                    "CONTENT_LENGTH_MISMATCH",
                                    "读取响应体长度与 Content-Length 不一致",
                                )
                                .with_status(status));
                            }
                        }
                        return Ok((sink.bytes, head.header("etag").map(str::to_owned)));
                    }
                    if status == 401 {
                        self.credentials.invalidate();
                        return Err(StorageError::auth_required(
                            "AUTH_REQUIRED",
                            "网盘要求重新授权",
                        )
                        .with_status(status));
                    }
                    if status == 404 {
                        return Err(StorageError::non_retryable(
                            "OBJECT_NOT_FOUND",
                            "远端对象不存在",
                        )
                        .with_status(status));
                    }
                    if status == 206 {
                        return Err(StorageError::non_retryable(
                            "PARTIAL_CONTENT_REFUSED",
                            "读取拒绝部分响应；必须完整 GET 后才能校验",
                        )
                        .with_status(status));
                    }
                    if is_retryable_read_status(status) {
                        let hint = parse_retry_after(head.header("retry-after"), self.clock.now());
                        (error_for_status(status, hint), hint)
                    } else {
                        return Err(error_for_status(status, None));
                    }
                }
                Err(failure) => match failure.kind() {
                    TransportFailureKind::CredentialsUnavailable => {
                        self.credentials.invalidate();
                        return Err(StorageError::auth_required(
                            "CREDENTIALS_UNAVAILABLE",
                            "尚未提供可用的授权凭据，请先授权",
                        ));
                    }
                    TransportFailureKind::Protocol => {
                        return Err(StorageError::non_retryable(
                            "TRANSPORT_PROTOCOL_ERROR",
                            "传输层无法解析服务端响应",
                        ));
                    }
                    TransportFailureKind::Destination => {
                        if overflowed {
                            return Err(StorageError::integrity(
                                "OBJECT_TOO_LARGE",
                                "远端对象超过允许读取的大小上限，已拒绝",
                            ));
                        }
                        return Err(StorageError::non_retryable(
                            "DESTINATION_WRITE_FAILED",
                            "读取目标写入失败，不能判定读取结果",
                        ));
                    }
                    TransportFailureKind::StreamingUnsupported => {
                        return Err(StorageError::non_retryable(
                            "STREAMING_UNAVAILABLE",
                            "当前 Transport 只能缓冲整个响应体，不能流式读取该大小的对象",
                        ));
                    }
                    TransportFailureKind::Connect
                    | TransportFailureKind::Timeout
                    | TransportFailureKind::ResponseLost => (
                        StorageError::retryable(
                            "TRANSPORT_READ_FAILED",
                            "只读请求传输失败，可以重新读取",
                        ),
                        None,
                    ),
                },
            };
            self.schedule_read_retry(&mut retry_index, hint, error)?;
        }
    }

    fn readback_impl(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
    ) -> StorageResult<VerifiedReadback> {
        let object = self.get_impl(path)?;
        let (body, etag, version) = object.into_parts();
        verify_reader(
            Cursor::new(body),
            expected,
            ReadbackVersion { etag, version },
        )
    }

    fn put_impl(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_impl_inner(path, data, condition, true)
    }

    /// Write a small object whose parent directory was already ensured in this provider.
    /// This avoids a second parent PROPFIND right after an upload in the rate-limit-sensitive
    /// Quark flow; the scoped-path check and all write/readback logic stay unchanged.
    pub fn put_in_prepared_directory(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_impl_inner(path, data, condition, false)
    }

    fn put_impl_inner(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
        condition: PutCondition,
        ensure_parent: bool,
    ) -> StorageResult<PutOutcome> {
        self.check_scoped(path)?;
        if ensure_parent {
            let parent = path.full_path().parent().ok_or_else(|| {
                StorageError::non_retryable("INVALID_OPERATION_PATH", "写入对象不能位于云端根")
            })?;
            self.ensure_collection_path(&parent)?;
        }

        let request = self.build_put_request(path.full_path(), data, &condition)?;
        match self.transport.send(&request, &mut self.credentials) {
            Ok(response) => {
                let status = response.status();
                match status {
                    200 | 201 | 204 => Ok(PutOutcome::Acknowledged {
                        status,
                        etag: response.header("etag").map(str::to_owned),
                    }),
                    401 => {
                        self.credentials.invalidate();
                        Err(
                            StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                                .with_status(status),
                        )
                    }
                    403 => Err(error_for_status(status, None)),
                    412 => Err(error_for_status(status, None)),
                    429 => Err(error_for_status(
                        status,
                        parse_retry_after(response.header("retry-after"), self.clock.now()),
                    )),
                    507 => Err(error_for_status(status, None)),
                    // 5xx/408 可能已部分生效；对写请求不重发，而是只读核对原路径。
                    408 | 500 | 502 | 503 | 504 => {
                        self.reconcile_put_after_ambiguous_result(path, data)
                    }
                    _ => Err(error_for_status(status, None)),
                }
            }
            Err(failure) => match failure.kind() {
                TransportFailureKind::CredentialsUnavailable => {
                    self.credentials.invalidate();
                    Err(StorageError::auth_required(
                        "CREDENTIALS_UNAVAILABLE",
                        "尚未提供可用的授权凭据，请先授权",
                    ))
                }
                // 超时、响应丢失或其他传输失败都不能证明写入未发生。
                _ => self.reconcile_put_after_ambiguous_result(path, data),
            },
        }
    }

    /// 写结果不确定时，只对原路径发起完整只读回读；绝不重发 PUT，绝不换新文件名。
    fn reconcile_put_after_ambiguous_result(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
    ) -> StorageResult<PutOutcome> {
        let expected = ExpectedObject::from_bytes(data);
        match self.readback_impl(path, &expected) {
            Ok(readback) => Ok(PutOutcome::ConfirmedAfterLostResponse { readback }),
            Err(error) => match error.kind() {
                StorageErrorKind::IntegrityMismatch => Err(StorageError::integrity(
                    "WRITE_PATH_CONFLICT",
                    "写入结果不明且原路径内容与本次写入不一致，不能覆盖或重发",
                )),
                _ if error.code() == "OBJECT_NOT_FOUND" => Err(StorageError::unknown_outcome(
                    "WRITE_OUTCOME_UNKNOWN",
                    "写入响应丢失且原路径当前不可见，不能判定写入未发生；请只读核对原路径，不要自动重发或换名",
                )),
                _ => Err(StorageError::unknown_outcome(
                    "WRITE_OUTCOME_UNKNOWN",
                    "写入响应丢失且暂时无法核对原路径；请只读核对原路径，不要自动重发或换名",
                )),
            },
        }
    }

    /// 流式 PUT：请求体不进入内存；写响应丢失/5xx 时用调用方冻结的 `expected`
    /// 对原路径做流式只读核对，绝不自动重发 PUT。
    fn put_streaming_impl(
        &mut self,
        path: &ScopedPath,
        reader: Box<dyn Read + Send>,
        expected: &ExpectedObject,
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_streaming_impl_inner(path, reader, expected, condition, true)
    }

    /// Streaming counterpart of [`Self::put_in_prepared_directory`]. Only call this after
    /// the parent snapshot directory was created/confirmed through this same provider.
    pub fn put_streaming_in_prepared_directory(
        &mut self,
        path: &ScopedPath,
        reader: Box<dyn Read + Send>,
        expected: &ExpectedObject,
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_streaming_impl_inner(path, reader, expected, condition, false)
    }

    fn put_streaming_impl_inner(
        &mut self,
        path: &ScopedPath,
        reader: Box<dyn Read + Send>,
        expected: &ExpectedObject,
        condition: PutCondition,
        ensure_parent: bool,
    ) -> StorageResult<PutOutcome> {
        self.check_scoped(path)?;
        if ensure_parent {
            let parent = path.full_path().parent().ok_or_else(|| {
                StorageError::non_retryable("INVALID_OPERATION_PATH", "写入对象不能位于云端根")
            })?;
            self.ensure_collection_path(&parent)?;
        }

        let request = self.build_put_stream_request(path.full_path(), &condition)?;
        let (digesting, digest_state) = DigestingReader::new(reader);
        match self.transport.send_write_streaming(
            &request,
            &mut self.credentials,
            Box::new(digesting),
            expected.length,
        ) {
            Ok(response) => {
                let status = response.status();
                match status {
                    200 | 201 | 204 => {
                        match finish_upload_digest(&digest_state) {
                            Some((length, sha256))
                                if length == expected.length && sha256 == expected.sha256 => {}
                            _ => {
                                return Err(StorageError::integrity(
                                    "UPLOAD_INPUT_MISMATCH",
                                    "上传时实际读取的字节长度或 SHA-256 与预期不一致，不能把本次写入视为成功",
                                ));
                            }
                        }
                        Ok(PutOutcome::Acknowledged {
                            status,
                            etag: response.header("etag").map(str::to_owned),
                        })
                    }
                    401 => {
                        self.credentials.invalidate();
                        Err(
                            StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                                .with_status(status),
                        )
                    }
                    403 | 412 | 507 => Err(error_for_status(status, None)),
                    429 => Err(error_for_status(
                        status,
                        parse_retry_after(response.header("retry-after"), self.clock.now()),
                    )),
                    // 5xx/408 可能已部分生效；对写请求不重发，而是只读核对原路径。
                    408 | 500 | 502 | 503 | 504 => {
                        self.reconcile_put_streaming_after_ambiguous_result(path, expected)
                    }
                    _ => Err(error_for_status(status, None)),
                }
            }
            Err(failure) => match failure.kind() {
                TransportFailureKind::CredentialsUnavailable => {
                    self.credentials.invalidate();
                    Err(StorageError::auth_required(
                        "CREDENTIALS_UNAVAILABLE",
                        "尚未提供可用的授权凭据，请先授权",
                    ))
                }
                TransportFailureKind::StreamingUnsupported => Err(StorageError::non_retryable(
                    "STREAMING_UNAVAILABLE",
                    "当前 Transport 只能缓冲整个请求体，不能流式上传该大小的对象",
                )),
                // 超时、响应丢失、Protocol 或其他传输失败都不能证明写入未发生。
                _ => self.reconcile_put_streaming_after_ambiguous_result(path, expected),
            },
        }
    }

    fn reconcile_put_streaming_after_ambiguous_result(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
    ) -> StorageResult<PutOutcome> {
        match self.readback_streaming_impl(path, expected, None) {
            Ok(readback) => Ok(PutOutcome::ConfirmedAfterLostResponse { readback }),
            Err(error) => match error.kind() {
                StorageErrorKind::IntegrityMismatch => Err(StorageError::integrity(
                    "WRITE_PATH_CONFLICT",
                    "写入结果不明且原路径内容与本次写入不一致，不能覆盖或重发",
                )),
                _ if error.code() == "OBJECT_NOT_FOUND" => Err(StorageError::unknown_outcome(
                    "WRITE_OUTCOME_UNKNOWN",
                    "写入响应丢失且原路径当前不可见，不能判定写入未发生；请只读核对原路径，不要自动重发或换名",
                )),
                _ => Err(StorageError::unknown_outcome(
                    "WRITE_OUTCOME_UNKNOWN",
                    "写入响应丢失且暂时无法核对原路径；请只读核对原路径，不要自动重发或换名",
                )),
            },
        }
    }

    /// 流式 GET + 增量 SHA-256（可选同时写入 `destination`）。
    ///
    /// 只读重试规则与 `send_read` 相同（最多 2 次、1s/3s、遵守 Retry-After）。
    /// 一旦本次尝试已经向调用方 `destination` 写入过字节，就不再自动重试，
    /// 因为任意 `Write` 不能安全回退；调用方可以截断目标后重新发起完整回读。
    /// 不写目标（只计算摘要）时每次都从新的哈希状态开始，可完整重试。
    fn readback_streaming_impl(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
        mut destination: Option<&mut dyn Write>,
    ) -> StorageResult<VerifiedReadback> {
        self.check_scoped(path)?;
        let request = self.build_get_request(path.full_path());
        let mut retry_index: u32 = 0;
        loop {
            // Take the destination out for this attempt so the sink only borrows the
            // local `target`; after a failed attempt it is put back for the retry.
            let mut target = destination.take();
            let mut sink = ReadbackSink::new(target.as_deref_mut());
            let attempt =
                self.transport
                    .send_read_streaming(&request, &mut self.credentials, &mut sink);
            let written_to_destination = sink.destination_bytes();
            let (error, hint): (StorageError, Option<Duration>) = match attempt {
                Ok(head) => {
                    let status = head.status();
                    if status == 200 {
                        if let Some(raw_length) = head.header("content-length") {
                            let declared = raw_length.trim().parse::<u64>().map_err(|_| {
                                StorageError::integrity(
                                    "INVALID_CONTENT_LENGTH",
                                    "回读响应的 Content-Length 无法解析",
                                )
                                .with_status(status)
                            })?;
                            if declared != sink.total() {
                                return Err(StorageError::integrity(
                                    "CONTENT_LENGTH_MISMATCH",
                                    "回读响应体长度与 Content-Length 不一致",
                                )
                                .with_status(status));
                            }
                        }
                        let version = ReadbackVersion {
                            etag: head.header("etag").map(str::to_owned),
                            version: head.header("x-gamehub-version").map(str::to_owned),
                        };
                        return sink.finish(expected, version);
                    }
                    if status == 401 {
                        self.credentials.invalidate();
                        return Err(StorageError::auth_required(
                            "AUTH_REQUIRED",
                            "网盘要求重新授权",
                        )
                        .with_status(status));
                    }
                    if status == 404 {
                        return Err(StorageError::non_retryable(
                            "OBJECT_NOT_FOUND",
                            "远端对象不存在",
                        )
                        .with_status(status));
                    }
                    if status == 206 {
                        return Err(StorageError::non_retryable(
                            "PARTIAL_CONTENT_REFUSED",
                            "回读拒绝部分响应；必须完整 GET 后才能校验",
                        )
                        .with_status(status));
                    }
                    if is_retryable_read_status(status) {
                        let hint = parse_retry_after(head.header("retry-after"), self.clock.now());
                        (error_for_status(status, hint), hint)
                    } else {
                        return Err(error_for_status(status, None));
                    }
                }
                Err(failure) => match failure.kind() {
                    TransportFailureKind::CredentialsUnavailable => {
                        self.credentials.invalidate();
                        return Err(StorageError::auth_required(
                            "CREDENTIALS_UNAVAILABLE",
                            "尚未提供可用的授权凭据，请先授权",
                        ));
                    }
                    TransportFailureKind::Protocol => {
                        return Err(StorageError::non_retryable(
                            "TRANSPORT_PROTOCOL_ERROR",
                            "传输层无法解析服务端响应",
                        ));
                    }
                    TransportFailureKind::Destination => {
                        return Err(StorageError::non_retryable(
                            "READBACK_DESTINATION_FAILED",
                            "回读目标写入失败，不能判定校验通过",
                        ));
                    }
                    TransportFailureKind::StreamingUnsupported => {
                        return Err(StorageError::non_retryable(
                            "STREAMING_UNAVAILABLE",
                            "当前 Transport 只能缓冲整个响应体，不能流式回读该大小的对象",
                        ));
                    }
                    TransportFailureKind::Connect
                    | TransportFailureKind::Timeout
                    | TransportFailureKind::ResponseLost => {
                        let error = StorageError::retryable(
                            "TRANSPORT_READ_FAILED",
                            "只读请求传输失败，可以重新读取",
                        );
                        if written_to_destination > 0 {
                            // 目标只能追加/覆盖已写过的前缀时重试会重复数据；不自动重试。
                            return Err(error);
                        }
                        (error, None)
                    }
                },
            };
            drop(sink);
            destination = target;
            self.schedule_read_retry(&mut retry_index, hint, error)?;
        }
    }

    fn schedule_read_retry(
        &mut self,
        retry_index: &mut u32,
        hint: Option<Duration>,
        error: StorageError,
    ) -> StorageResult<()> {
        if *retry_index >= MAX_READ_RETRIES {
            return Err(error);
        }
        let default_delay = READ_RETRY_BACKOFF[*retry_index as usize];
        let delay = match hint {
            Some(hint) if hint > default_delay => hint,
            _ => default_delay,
        };
        if delay > MAX_AUTOMATIC_RETRY_DELAY {
            return Err(error.with_retry_after(Some(delay)));
        }
        self.clock.sleep(delay);
        *retry_index += 1;
        Ok(())
    }

    fn list_children_impl(
        &mut self,
        directory: &ScopedPath,
        request: ListChildrenRequest,
    ) -> StorageResult<ListPage> {
        self.check_scoped(directory)?;
        if request.limit == 0 || request.limit > MAX_LIST_LIMIT {
            return Err(StorageError::non_retryable(
                "INVALID_PAGE_LIMIT",
                "分页大小必须在 1 到上限之间",
            ));
        }

        let dir_full = directory.full_path().clone();
        let http_request = self.build_propfind_request(&dir_full, 1);
        let response = self.send_read(&http_request)?;
        let status = response.status();
        if status == 404 {
            return Err(
                StorageError::non_retryable("COLLECTION_NOT_FOUND", "远端目录不存在")
                    .with_status(status),
            );
        }
        if status != 207 {
            return Err(error_for_status(status, None));
        }
        let text = std::str::from_utf8(response.body()).map_err(|_| invalid_dav_body())?;
        let resources = parse_multistatus(text)?;
        if resources.is_empty() {
            return Err(StorageError::non_retryable(
                "INVALID_DAV_RESPONSE",
                "WebDAV 目录响应为空",
            ));
        }

        let mut entries: Vec<RemoteEntry> = Vec::new();
        let mut self_is_collection = false;
        let mut saw_successful_resource = false;
        let mut saw_not_found = false;

        for resource in &resources {
            if let Some(code) = resource.status {
                if code == 404 {
                    saw_not_found = true;
                    continue;
                }
                if code == 401 {
                    self.credentials.invalidate();
                    return Err(
                        StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权")
                            .with_status(code),
                    );
                }
                // 个别子项失败不伪装成空列表的另一份“成功”；继续列其他成功子项。
                continue;
            }
            saw_successful_resource = true;
            let full = self.resolve_href(&resource.href, &dir_full, true)?;
            if full == dir_full {
                if !resource.collection {
                    return Err(not_a_collection());
                }
                self_is_collection = true;
                continue;
            }
            if full.parent().as_ref() != Some(&dir_full) {
                return Err(href_rejected());
            }
            let scoped = self
                .config
                .scope()
                .scoped_from_full(&full)
                .ok_or_else(href_rejected)?;
            let name = full.file_name().to_owned();
            entries.push(RemoteEntry {
                name,
                path: scoped,
                kind: if resource.collection {
                    RemoteKind::Collection
                } else {
                    RemoteKind::File
                },
                size: if resource.collection {
                    None
                } else {
                    resource.length
                },
                etag: resource.etag.clone(),
                last_modified: resource.last_modified.clone(),
            });
        }

        if !saw_successful_resource {
            return Err(if saw_not_found {
                StorageError::non_retryable("COLLECTION_NOT_FOUND", "远端目录不存在")
            } else {
                StorageError::non_retryable(
                    "DAV_COLLECTION_UNAVAILABLE",
                    "WebDAV 目录响应中没有可用的资源条目",
                )
            });
        }
        if self_is_collection {
            // 仅用于表达目录本身是集合；空目录是合法的分页结果。
        }

        entries.sort_by(|left, right| left.name.cmp(&right.name));
        entries.dedup_by(|left, right| left.name == right.name);

        let cursor = request.cursor.as_ref().map(ListCursor::as_str);
        let mut entries: Vec<RemoteEntry> = entries
            .into_iter()
            .filter(|entry| cursor.map_or(true, |last| entry.name.as_str() > last))
            .collect();
        let limit = request.limit as usize;
        let next_cursor = if entries.len() > limit {
            Some(ListCursor::new(&entries[limit - 1].name))
        } else {
            None
        };
        entries.truncate(limit);
        Ok(ListPage {
            entries,
            next_cursor,
        })
    }

    fn resolve_href(
        &self,
        href: &str,
        request_full: &CloudPath,
        request_is_collection: bool,
    ) -> StorageResult<CloudPath> {
        let href = href.trim();
        if href.is_empty()
            || href.contains('?')
            || href.contains('#')
            || href.contains('\\')
            || href.starts_with("//")
        {
            return Err(href_rejected());
        }

        let endpoint = self.config.endpoint();
        let origin = endpoint.as_origin();
        let authority = origin
            .strip_prefix("http://")
            .expect("LoopbackEndpoint always formats as http origin");

        let parsed_path = if let Some(scheme_separator) = href.find("://") {
            let scheme = &href[..scheme_separator];
            if !scheme.eq_ignore_ascii_case("http") {
                return Err(href_rejected());
            }
            let after_scheme = &href[scheme_separator + 3..];
            let (href_authority, path) = match after_scheme.find('/') {
                Some(index) => (&after_scheme[..index], &after_scheme[index..]),
                None => (after_scheme, ""),
            };
            if href_authority != authority || !path.starts_with('/') {
                return Err(href_rejected());
            }
            percent_decode_path(&path[1..])?
        } else if let Some(path) = href.strip_prefix('/') {
            percent_decode_path(path)?
        } else {
            let decoded = percent_decode_path(href)?;
            let decoded = decoded.trim_end_matches('/');
            if decoded.is_empty() {
                return Err(href_rejected());
            }
            let relative = CloudPath::parse_readable_with(
                decoded,
                "DAV_HREF_REJECTED",
                "网盘返回的 href 不是绑定目录下的规范路径",
            )?;
            let base = if request_is_collection {
                Some(request_full.clone())
            } else {
                request_full.parent()
            };
            return Ok(match base {
                Some(base) => base.join(&relative),
                None => relative,
            });
        };

        self.canonical_absolute_href(&parsed_path, request_full, request_is_collection)
    }

    /// 把已经百分号解码的绝对 href 路径规范化为“账号根相对”的 `CloudPath`。
    ///
    /// 配置了挂载路径时，OpenList 一类服务端会返回 `/dav/<scope...>` 形式；
    /// 这里优先尝试去掉挂载前缀，也接受未带挂载前缀的根相对 href。无论采用哪种
    /// 写法，调用方随后仍会把它与请求路径/账号根精确比较，越界路径一律拒绝。
    fn canonical_absolute_href(
        &self,
        decoded: &str,
        request_full: &CloudPath,
        request_is_collection: bool,
    ) -> StorageResult<CloudPath> {
        let trimmed = decoded.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(href_rejected());
        }
        let message = "网盘返回的 href 不是绑定目录下的规范路径";
        let mut candidates: Vec<String> = Vec::new();
        if let Some(mount) = self.config.mount_path() {
            let mount_text = mount.as_str();
            if trimmed == mount_text {
                return Err(href_rejected());
            }
            if let Some(rest) = trimmed.strip_prefix(&format!("{mount_text}/")) {
                if !rest.is_empty() {
                    candidates.push(rest.to_owned());
                }
            }
        }
        candidates.push(trimmed.to_owned());
        let parsed: Vec<CloudPath> = candidates
            .iter()
            .filter_map(|candidate| {
                CloudPath::parse_readable_with(candidate, "DAV_HREF_REJECTED", message).ok()
            })
            .collect();
        let Some(first) = parsed.first() else {
            // 没有任何可解析的候选：调用统一的解析器返回错误。
            return CloudPath::parse_readable_with(trimmed, "DAV_HREF_REJECTED", message);
        };
        let matches_request = |candidate: &CloudPath| {
            candidate == request_full
                || (request_is_collection && candidate.parent().as_ref() == Some(request_full))
        };
        if let Some(matched) = parsed.iter().find(|candidate| matches_request(candidate)) {
            return Ok(matched.clone());
        }
        Ok(first.clone())
    }

    /// 只读请求：对瞬时失败最多自动重试 2 次；401/403/校验失败绝不重试。
    fn send_read(&mut self, request: &HttpRequest) -> StorageResult<HttpResponse> {
        let mut retry_index: u32 = 0;
        loop {
            let (error, hint): (StorageError, Option<Duration>) =
                match self.transport.send(request, &mut self.credentials) {
                    Ok(response) => {
                        let status = response.status();
                        if (200..=299).contains(&status) {
                            return Ok(response);
                        }
                        if status == 401 {
                            self.credentials.invalidate();
                            return Err(StorageError::auth_required(
                                "AUTH_REQUIRED",
                                "网盘要求重新授权",
                            )
                            .with_status(status));
                        }
                        if is_retryable_read_status(status) {
                            let hint =
                                parse_retry_after(response.header("retry-after"), self.clock.now());
                            (error_for_status(status, hint), hint)
                        } else {
                            // 非 2xx 且非瞬时失败（例如 404/403/507）交回调用方，
                            // 由各操作把“缺失”映射为 Ok(None) 或自己的错误码。
                            return Ok(response);
                        }
                    }
                    Err(failure) => match failure.kind() {
                        TransportFailureKind::CredentialsUnavailable => {
                            self.credentials.invalidate();
                            return Err(StorageError::auth_required(
                                "CREDENTIALS_UNAVAILABLE",
                                "尚未提供可用的授权凭据，请先授权",
                            ));
                        }
                        TransportFailureKind::Protocol => {
                            return Err(StorageError::non_retryable(
                                "TRANSPORT_PROTOCOL_ERROR",
                                "传输层无法解析服务端响应",
                            ));
                        }
                        TransportFailureKind::Destination => {
                            return Err(StorageError::non_retryable(
                                "DESTINATION_WRITE_FAILED",
                                "传输目标写入失败，不能判定读取结果",
                            ));
                        }
                        TransportFailureKind::StreamingUnsupported => {
                            return Err(StorageError::non_retryable(
                                "STREAMING_UNAVAILABLE",
                                "当前 Transport 只能缓冲整个响应体，不能流式回读该大小的对象",
                            ));
                        }
                        TransportFailureKind::Connect
                        | TransportFailureKind::Timeout
                        | TransportFailureKind::ResponseLost => (
                            StorageError::retryable(
                                "TRANSPORT_READ_FAILED",
                                "只读请求传输失败，可以重新读取",
                            ),
                            None,
                        ),
                    },
                };

            self.schedule_read_retry(&mut retry_index, hint, error)?;
        }
    }
}

struct BoundedBuffer {
    bytes: Vec<u8>,
    max_len: u64,
    overflowed: bool,
}

impl BoundedBuffer {
    fn new(max_len: u64) -> Self {
        Self {
            bytes: Vec::new(),
            max_len,
            overflowed: false,
        }
    }
}

impl Write for BoundedBuffer {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let remaining = self.max_len.saturating_sub(self.bytes.len() as u64);
        if buffer.len() as u64 > remaining {
            self.overflowed = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bounded buffer limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<T: Transport, C: CredentialSource, K: RetryClock> StorageProvider for WebDavProvider<T, C, K> {
    fn identity(&self) -> &StorageIdentity {
        self.config.identity()
    }

    fn capabilities(&self) -> &StorageCapabilities {
        &self.capabilities
    }

    fn list_children(
        &mut self,
        directory: &ScopedPath,
        request: ListChildrenRequest,
    ) -> StorageResult<ListPage> {
        self.list_children_impl(directory, request)
    }

    fn put(
        &mut self,
        path: &ScopedPath,
        data: &[u8],
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_impl(path, data, condition)
    }

    fn get(&mut self, path: &ScopedPath) -> StorageResult<DownloadedObject> {
        self.get_impl(path)
    }

    fn stat(&mut self, path: &ScopedPath) -> StorageResult<Option<ObjectMeta>> {
        self.check_scoped(path)?;
        self.propfind_resource(path.full_path())
    }

    fn readback(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
    ) -> StorageResult<VerifiedReadback> {
        self.readback_impl(path, expected)
    }

    fn reauthorize(&mut self) -> StorageResult<()> {
        self.credentials.reauthorize().map_err(|_| {
            StorageError::auth_required(
                "REAUTHORIZATION_FAILED",
                "重新授权未完成，请稍后重试或重新发起授权",
            )
        })
    }
}

impl<T: Transport, C: CredentialSource, K: RetryClock> StreamingStorageProvider
    for WebDavProvider<T, C, K>
{
    fn put_streaming(
        &mut self,
        path: &ScopedPath,
        reader: Box<dyn Read + Send>,
        expected: &ExpectedObject,
        condition: PutCondition,
    ) -> StorageResult<PutOutcome> {
        self.put_streaming_impl(path, reader, expected, condition)
    }

    fn readback_streaming(
        &mut self,
        path: &ScopedPath,
        expected: &ExpectedObject,
        destination: Option<&mut dyn Write>,
    ) -> StorageResult<VerifiedReadback> {
        self.readback_streaming_impl(path, expected, destination)
    }
}

/// 上传时对实际从 reader 读出的字节做增量摘要，发送完成后与 `ExpectedObject`
/// 比对，防止文件在校验后、上传中被替换却仍被当作成功。
struct UploadDigestState {
    hasher: Sha256,
    total: u64,
    overflow: bool,
}

struct DigestingReader {
    inner: Box<dyn Read + Send>,
    state: Arc<Mutex<UploadDigestState>>,
}

impl DigestingReader {
    fn new(inner: Box<dyn Read + Send>) -> (Self, Arc<Mutex<UploadDigestState>>) {
        let state = Arc::new(Mutex::new(UploadDigestState {
            hasher: Sha256::new(),
            total: 0,
            overflow: false,
        }));
        (
            Self {
                inner,
                state: state.clone(),
            },
            state,
        )
    }
}

impl Read for DigestingReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        if read > 0 {
            let mut state = self
                .state
                .lock()
                .map_err(|_| std::io::Error::other("upload digest state unavailable"))?;
            state.hasher.update(&buffer[..read]);
            match state.total.checked_add(read as u64) {
                Some(total) => state.total = total,
                None => state.overflow = true,
            }
        }
        Ok(read)
    }
}

fn finish_upload_digest(state: &Arc<Mutex<UploadDigestState>>) -> Option<(u64, Sha256Hex)> {
    let state = state.lock().ok()?;
    if state.overflow {
        return None;
    }
    Some((
        state.total,
        Sha256Hex::from_digest(&state.hasher.clone().finalize()),
    ))
}

fn is_retryable_read_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

fn error_for_status(status: u16, retry_after: Option<Duration>) -> StorageError {
    let error = match status {
        401 => StorageError::auth_required("AUTH_REQUIRED", "网盘要求重新授权"),
        403 => StorageError::forbidden("ACCESS_FORBIDDEN", "网盘拒绝访问该路径"),
        404 => StorageError::non_retryable("OBJECT_NOT_FOUND", "远端对象不存在"),
        405 => StorageError::non_retryable("METHOD_NOT_ALLOWED", "网盘不支持此操作"),
        408 => StorageError::retryable("REQUEST_TIMEOUT", "只读请求超时"),
        409 => StorageError::non_retryable("CONFLICT", "远端路径状态冲突"),
        412 => StorageError::non_retryable(
            "PUT_PRECONDITION_FAILED",
            "远端对象已存在或版本已变化，写入前置条件失败",
        ),
        413 => StorageError::non_retryable("PAYLOAD_TOO_LARGE", "网盘拒绝过大的请求体"),
        415 => StorageError::non_retryable("UNSUPPORTED_MEDIA_TYPE", "网盘不支持此请求格式"),
        429 => StorageError::rate_limited(
            "RATE_LIMITED",
            "网盘限流，请遵守 retry_after 后再处理",
            retry_after,
        ),
        500 | 502 | 503 | 504 => {
            StorageError::retryable("SERVER_TEMPORARILY_UNAVAILABLE", "网盘服务暂不可用")
        }
        501 | 505 => StorageError::non_retryable("METHOD_NOT_IMPLEMENTED", "网盘未实现此协议方法"),
        507 => StorageError::quota("QUOTA_EXCEEDED", "网盘配额或空间不足"),
        value if (300..=399).contains(&value) => StorageError::non_retryable(
            "REDIRECT_REFUSED",
            "网盘返回重定向，未跟随以免离开回环端点",
        ),
        _ => StorageError::non_retryable("HTTP_ERROR", "网盘返回了未预期的 HTTP 状态"),
    };
    let mut error = error.with_status(status);
    if matches!(
        error.kind(),
        StorageErrorKind::Retryable | StorageErrorKind::RateLimited
    ) {
        error = error.with_retry_after(retry_after);
    }
    error
}

pub(super) fn parse_retry_after(value: Option<&str>, now: SystemTime) -> Option<Duration> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse::<u64>().ok().map(Duration::from_secs);
    }
    let target = DateTime::parse_from_rfc2822(value)
        .ok()?
        .with_timezone(&Utc);
    let now_utc: DateTime<Utc> = DateTime::<Utc>::from(now);
    if target <= now_utc {
        return Some(Duration::ZERO);
    }
    target.signed_duration_since(now_utc).to_std().ok()
}

fn valid_etag_header_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value.trim() == value
        && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

fn percent_decode_path(value: &str) -> StorageResult<String> {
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
                return Err(href_rejected());
            }
            let high = hex(bytes[index + 1]).ok_or_else(href_rejected)?;
            let low = hex(bytes[index + 2]).ok_or_else(href_rejected)?;
            output.push(high * 16 + low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).map_err(|_| href_rejected())
}

fn invalid_dav_body() -> StorageError {
    StorageError::non_retryable("INVALID_DAV_RESPONSE", "WebDAV 响应不是 UTF-8 XML")
}

fn href_rejected() -> StorageError {
    StorageError::non_retryable(
        "DAV_HREF_REJECTED",
        "网盘返回的 href 不在绑定目录内，或不是可接受、规范的路径",
    )
}

fn collection_conflict() -> StorageError {
    StorageError::non_retryable(
        "COLLECTION_CONFLICT",
        "需要目录的位置已被文件占用或目录类型冲突",
    )
}

fn not_a_collection() -> StorageError {
    StorageError::non_retryable("NOT_A_COLLECTION", "请求列出的路径不是目录")
}
