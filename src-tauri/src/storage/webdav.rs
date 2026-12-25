use std::io::Cursor;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use super::config::{CloudPath, LoopbackEndpoint, QuarkWebDavConfig, ScopedPath, WebDavScope};
use super::dav_xml::parse_multistatus;
use super::error::{StorageError, StorageErrorKind, StorageResult};
use super::provider::{
    DownloadedObject, ListChildrenRequest, ListCursor, ListPage, ObjectMeta, PutCondition,
    PutOutcome, RemoteEntry, RemoteKind, StorageCapabilities, StorageIdentity, StorageProvider,
    MAX_LIST_LIMIT,
};
use super::readback::{verify_reader, ExpectedObject, ReadbackVersion, VerifiedReadback};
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
/// 不存在默认真实网络传输、缓存或“已连接”状态。所有请求 URL 都从
/// `scope.root()` 下的规范路径生成；凭据只经 `CredentialSource` 回调在发送时取得。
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
        format!("{}/{}", self.config.endpoint().as_origin(), path.as_str())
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

    fn build_put_request(
        &self,
        path: &CloudPath,
        data: &[u8],
        condition: &PutCondition,
    ) -> StorageResult<HttpRequest> {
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
        Ok(HttpRequest::new(
            HttpMethod::Put,
            self.url_for(path),
            headers,
            data.to_vec(),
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

    /// 确保该目录存在：只 MKCOL 缺失的目录，绝不删除。目录必须位于当前账号根下。
    pub fn ensure_directory(&mut self, path: &ScopedPath) -> StorageResult<CollectionOutcome> {
        self.check_scoped(path)?;
        let target = path.full_path().clone();
        self.ensure_collection_path(&target)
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

        let mut last = CollectionOutcome::AlreadyExisted;
        for count in (prefix_segments + 1)..=target_segments {
            let directory = target.ancestor(count).ok_or_else(|| {
                StorageError::non_retryable("INVALID_OPERATION_PATH", "无法解析目录祖先路径")
            })?;
            last = self.ensure_single_collection(&directory)?;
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
        self.check_scoped(path)?;
        let parent = path.full_path().parent().ok_or_else(|| {
            StorageError::non_retryable("INVALID_OPERATION_PATH", "写入对象不能位于云端根")
        })?;
        self.ensure_collection_path(&parent)?;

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
            let relative = CloudPath::parse_with(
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

        let trimmed = parsed_path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(href_rejected());
        }
        CloudPath::parse_with(
            trimmed,
            "DAV_HREF_REJECTED",
            "网盘返回的 href 不是绑定目录下的规范路径",
        )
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

            if retry_index >= MAX_READ_RETRIES {
                return Err(error);
            }
            let default_delay = READ_RETRY_BACKOFF[retry_index as usize];
            let delay = match hint {
                Some(hint) if hint > default_delay => hint,
                _ => default_delay,
            };
            if delay > MAX_AUTOMATIC_RETRY_DELAY {
                return Err(error.with_retry_after(Some(delay)));
            }
            self.clock.sleep(delay);
            retry_index += 1;
        }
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

fn parse_retry_after(value: Option<&str>, now: SystemTime) -> Option<Duration> {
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
