//! 本机回环 HTTP/WebDAV 传输集成测试。
//!
//! 这些测试只绑定 `127.0.0.1`、由测试进程内的最小 HTTP 服务器应答，测试结束即
//! 关闭；不连接任何真实网盘，不使用真实凭据，也不依赖外部网络。所有“令牌”都
//! 是测试专用假值，不会出现在断言消息或日志里。

use super::crypto::sha256_hex;
use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TEST_TOKEN: &str = "Bearer test-only-loopback-token";
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Minimal loopback WebDAV test server
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Node {
    Collection,
    File { body: Vec<u8>, etag: String },
}

#[derive(Clone, Debug)]
pub(crate) struct RecordedRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body_len: usize,
}

impl RecordedRequest {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Debug)]
enum FaultAction {
    Status {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    StallBeforeResponse,
    StallMidBody {
        content_length: u64,
        partial: Vec<u8>,
    },
    /// Apply the request normally (e.g. commit a PUT) but close without a response.
    DropResponseAfterHandling,
}

#[derive(Clone, Debug)]
struct Fault {
    method: Option<String>,
    path: Option<String>,
    action: FaultAction,
}

struct ServerState {
    resources: BTreeMap<String, Node>,
    requests: Vec<RecordedRequest>,
    faults: VecDeque<Fault>,
    required_authorization: Option<String>,
    echo_authorization_in_401: bool,
}

impl ServerState {
    fn new() -> Self {
        Self {
            resources: BTreeMap::new(),
            requests: Vec::new(),
            faults: VecDeque::new(),
            required_authorization: None,
            echo_authorization_in_401: false,
        }
    }

    fn add_collection(&mut self, path: &str) {
        let mut current = String::new();
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(segment);
            self.resources
                .entry(current.clone())
                .or_insert(Node::Collection);
        }
    }

    fn take_fault(&mut self, method: &str, path: &str) -> Option<FaultAction> {
        let index = self.faults.iter().position(|fault| {
            fault
                .method
                .as_deref()
                .map_or(true, |expected| expected == method)
                && fault
                    .path
                    .as_deref()
                    .map_or(true, |expected| expected == path)
        })?;
        self.faults.remove(index).map(|fault| fault.action)
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn text(status: u16, text: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_owned(), "text/plain".to_owned())],
            body: text.as_bytes().to_vec(),
        }
    }
}

pub(crate) struct TestDavServer {
    address: SocketAddr,
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl TestDavServer {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback test listener");
        listener
            .set_nonblocking(true)
            .expect("nonblocking loopback listener");
        let address = listener.local_addr().expect("listener address");
        assert!(address.ip().is_loopback());
        let state = Arc::new(Mutex::new(ServerState::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let accept_state = state.clone();
        let accept_stop = stop.clone();
        let accept_thread = thread::spawn(move || {
            while !accept_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let connection_state = accept_state.clone();
                        let connection_stop = accept_stop.clone();
                        thread::spawn(move || {
                            let _ = handle_connection(stream, connection_state, connection_stop);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            state,
            stop,
            accept_thread: Some(accept_thread),
        }
    }

    pub(crate) fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub(crate) fn add_collection(&self, path: &str) {
        self.state.lock().unwrap().add_collection(path);
    }

    /// 测试夹具：直接放入一个文件对象（并补齐父集合）。仅供云端发现/兼容性测试
    /// 构造旧格式、损坏或不匹配的远端目录，不经过生产写入路径。
    pub(crate) fn add_file(&self, path: &str, body: &[u8]) {
        let mut state = self.state.lock().unwrap();
        if let Some((parent, _)) = path.rsplit_once('/') {
            state.add_collection(parent);
        }
        state.resources.insert(
            path.to_owned(),
            Node::File {
                body: body.to_vec(),
                etag: format!("\"{}\"", &sha256_hex(body)[..16]),
            },
        );
    }

    /// Test-only fault injection: return a specific HTTP status for the next matching request.
    pub(crate) fn inject_status_fault(&self, method: &str, path: &str, status: u16) {
        self.push_fault(
            Some(method),
            Some(path),
            FaultAction::Status {
                status,
                headers: Vec::new(),
                body: Vec::new(),
            },
        );
    }

    fn set_required_authorization(&self, authorization: Option<&str>) {
        self.state.lock().unwrap().required_authorization = authorization.map(str::to_owned);
    }

    fn echo_authorization_in_401(&self, value: bool) {
        self.state.lock().unwrap().echo_authorization_in_401 = value;
    }

    fn push_fault(&self, method: Option<&str>, path: Option<&str>, action: FaultAction) {
        self.state.lock().unwrap().faults.push_back(Fault {
            method: method.map(str::to_owned),
            path: path.map(str::to_owned),
            action,
        });
    }

    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub(crate) fn count(&self, method: &str, path: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|request| request.method == method && request.path == path)
            .count()
    }

    pub(crate) fn stored_body(&self, path: &str) -> Option<Vec<u8>> {
        match self.state.lock().unwrap().resources.get(path) {
            Some(Node::File { body, .. }) => Some(body.clone()),
            _ => None,
        }
    }
}

impl Drop for TestDavServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn stop_aware_sleep(duration: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

fn write_http_response(
    writer: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> std::io::Result<()> {
    write!(writer, "HTTP/1.1 {status} {}\r\n", reason_phrase(status))?;
    for (name, value) in headers {
        write!(writer, "{name}: {value}\r\n")?;
    }
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
    {
        write!(writer, "Content-Length: {}\r\n", body.len())?;
    }
    write!(writer, "Connection: close\r\n\r\n")?;
    writer.write_all(body)?;
    writer.flush()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn multistatus_xml(items: &[(String, Node)]) -> String {
    let mut xml =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for (key, node) in items {
        xml.push_str("<D:response><D:href>/");
        xml.push_str(&xml_escape(&super::config::encode_cloud_path(key)));
        if matches!(node, Node::Collection) {
            xml.push('/');
        }
        xml.push_str("</D:href><D:propstat><D:prop>");
        match node {
            Node::Collection => {
                xml.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
            }
            Node::File { body, etag } => {
                xml.push_str("<D:resourcetype/>");
                xml.push_str(&format!(
                    "<D:getcontentlength>{}</D:getcontentlength><D:getetag>{}</D:getetag>",
                    body.len(),
                    xml_escape(etag)
                ));
            }
        }
        xml.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
    }
    xml.push_str("</D:multistatus>");
    xml
}

fn apply_request(
    state: &Arc<Mutex<ServerState>>,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Response {
    let mut guard = state.lock().unwrap();
    match method {
        "PROPFIND" => {
            let Some(node) = guard.resources.get(path).cloned() else {
                return Response::text(404, "not found");
            };
            let depth = header_value(headers, "depth").unwrap_or_else(|| "0".to_owned());
            let mut items: Vec<(String, Node)> = vec![(path.to_owned(), node.clone())];
            if depth.trim() == "1" && matches!(node, Node::Collection) {
                let prefix = format!("{path}/");
                for (key, child) in &guard.resources {
                    if let Some(rest) = key.strip_prefix(&prefix) {
                        if !rest.is_empty() && !rest.contains('/') {
                            items.push((key.clone(), child.clone()));
                        }
                    }
                }
            }
            Response {
                status: 207,
                headers: vec![(
                    "Content-Type".to_owned(),
                    "application/xml; charset=utf-8".to_owned(),
                )],
                body: multistatus_xml(&items).into_bytes(),
            }
        }
        "MKCOL" => {
            if guard.resources.contains_key(path) {
                return Response::text(405, "already exists");
            }
            if let Some((parent, _)) = path.rsplit_once('/') {
                if !guard.resources.contains_key(parent) {
                    return Response::text(409, "parent missing");
                }
            }
            guard.resources.insert(path.to_owned(), Node::Collection);
            Response::empty(201)
        }
        "PUT" => {
            if let Some((parent, _)) = path.rsplit_once('/') {
                if !guard.resources.contains_key(parent) {
                    return Response::text(409, "parent missing");
                }
            }
            let existing = guard.resources.get(path).cloned();
            let new_etag = format!("\"{}\"", &sha256_hex(body)[..16]);
            let status = match existing {
                Some(Node::Collection) => return Response::text(405, "collection"),
                Some(Node::File {
                    etag: current_etag, ..
                }) => {
                    if header_value(headers, "if-none-match").as_deref() == Some("*") {
                        return Response::text(412, "already exists");
                    }
                    if let Some(expected) = header_value(headers, "if-match") {
                        if expected != current_etag {
                            return Response::text(412, "etag mismatch");
                        }
                    }
                    204
                }
                None => {
                    if header_value(headers, "if-match").is_some() {
                        return Response::text(412, "missing");
                    }
                    201
                }
            };
            guard.resources.insert(
                path.to_owned(),
                Node::File {
                    body: body.to_vec(),
                    etag: new_etag.clone(),
                },
            );
            Response {
                status,
                headers: vec![("ETag".to_owned(), new_etag)],
                body: Vec::new(),
            }
        }
        "GET" | "HEAD" => match guard.resources.get(path).cloned() {
            Some(Node::File { body, etag }) => {
                let headers = vec![
                    ("Content-Length".to_owned(), body.len().to_string()),
                    ("ETag".to_owned(), etag),
                    ("X-GameHub-Version".to_owned(), "loopback-v1".to_owned()),
                ];
                if method == "HEAD" {
                    Response {
                        status: 200,
                        headers,
                        body: Vec::new(),
                    }
                } else {
                    Response {
                        status: 200,
                        headers,
                        body,
                    }
                }
            }
            Some(Node::Collection) => Response::text(405, "collection"),
            None => Response::text(404, "not found"),
        },
        _ => Response::text(405, "method not allowed"),
    }
}

fn handle_connection(
    stream: TcpStream,
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<()> {
    // On Windows a socket accepted from a nonblocking listener inherits the
    // nonblocking mode. Switch the accepted connection back to blocking before
    // applying read/write timeouts, otherwise recv returns WSAEWOULDBLOCK whenever
    // the body arrives in separate chunks (streaming PUT/GET).
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("").to_owned();
    let path = match super::config::decode_request_path(target.trim_start_matches('/')) {
        Some(decoded) => decoded,
        None => return write_http_response(&mut writer, 400, &[], b"bad request target"),
    };

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let line = line.trim_end_matches(|character| character == '\r' || character == '\n');
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }

    if header_value(&headers, "transfer-encoding").is_some() {
        return write_http_response(
            &mut writer,
            400,
            &[],
            b"chunked request bodies are not supported by this test server",
        );
    }
    let content_length = match header_value(&headers, "content-length") {
        Some(value) => match value.parse::<u64>() {
            Ok(length) => length,
            Err(_) => return write_http_response(&mut writer, 400, &[], b"bad content-length"),
        },
        None => 0,
    };
    let request_index = {
        let mut guard = state.lock().unwrap();
        guard.requests.push(RecordedRequest {
            method: method.clone(),
            path: path.clone(),
            headers: headers.clone(),
            body_len: content_length as usize,
        });
        guard.requests.len() - 1
    };
    let mut body = vec![0u8; content_length as usize];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        // The client aborted mid-body (e.g. a streaming reader shorter than the
        // declared length): never apply a partial object and never respond. The
        // request is still recorded (with the declared length) so tests can prove
        // that it was not retried.
        return Ok(());
    }
    {
        let mut guard = state.lock().unwrap();
        guard.requests[request_index].body_len = body.len();
    }

    let authorization = header_value(&headers, "authorization");
    let (required_authorization, echo_authorization, fault) = {
        let mut guard = state.lock().unwrap();
        let required = guard.required_authorization.clone();
        let echo = guard.echo_authorization_in_401;
        let fault = guard.take_fault(&method, &path);
        (required, echo, fault)
    };

    if let Some(required) = required_authorization.as_deref() {
        if authorization.as_deref() != Some(required) {
            let body = if echo_authorization {
                format!(
                    "denied; received authorization: {}",
                    authorization.as_deref().unwrap_or("<none>")
                )
                .into_bytes()
            } else {
                b"unauthorized".to_vec()
            };
            return write_http_response(&mut writer, 401, &[], &body);
        }
    }

    if let Some(action) = fault {
        match action {
            FaultAction::Status {
                status,
                headers,
                body,
            } => return write_http_response(&mut writer, status, &headers, &body),
            FaultAction::StallBeforeResponse => {
                stop_aware_sleep(Duration::from_millis(1500), &stop);
                return Ok(());
            }
            FaultAction::StallMidBody {
                content_length,
                partial,
            } => {
                write!(
                    writer,
                    "HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nETag: \"stalled\"\r\nConnection: close\r\n\r\n"
                )?;
                writer.write_all(&partial)?;
                writer.flush()?;
                stop_aware_sleep(Duration::from_millis(1500), &stop);
                return Ok(());
            }
            FaultAction::DropResponseAfterHandling => {
                let _ = apply_request(&state, &method, &path, &headers, &body);
                return Ok(());
            }
        }
    }

    let response = apply_request(&state, &method, &path, &headers, &body);
    write_http_response(
        &mut writer,
        response.status,
        &response.headers,
        &response.body,
    )
}

// ---------------------------------------------------------------------------
// Canned clock / credentials (never real secrets)
// ---------------------------------------------------------------------------

struct CredentialState {
    authorization: Option<String>,
    authorization_calls: u32,
    invalidations: u32,
}

#[derive(Clone)]
struct TestCredentials {
    state: Arc<Mutex<CredentialState>>,
}

impl TestCredentials {
    fn new(authorization: &str) -> Self {
        Self {
            state: Arc::new(Mutex::new(CredentialState {
                authorization: Some(authorization.to_owned()),
                authorization_calls: 0,
                invalidations: 0,
            })),
        }
    }

    fn authorization_calls(&self) -> u32 {
        self.state.lock().unwrap().authorization_calls
    }

    fn invalidations(&self) -> u32 {
        self.state.lock().unwrap().invalidations
    }
}

impl CredentialSource for TestCredentials {
    fn authorization(&mut self) -> Option<SecretHeader> {
        let mut state = self.state.lock().unwrap();
        state.authorization_calls += 1;
        let value = state.authorization.clone()?;
        SecretHeader::new(value).ok()
    }

    fn reauthorize(&mut self) -> Result<(), CredentialError> {
        Err(CredentialError::new("NOT_CONFIGURED"))
    }

    fn invalidate(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.invalidations += 1;
        state.authorization = None;
    }
}

#[derive(Clone)]
struct RecordingClock {
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl RecordingClock {
    fn new() -> Self {
        Self {
            sleeps: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl RetryClock for RecordingClock {
    fn now(&self) -> SystemTime {
        // 2023-11-14T22:13:20Z, fixed so Retry-After HTTP dates are deterministic.
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn sleep(&mut self, duration: Duration) {
        assert!(
            duration <= MAX_AUTOMATIC_RETRY_DELAY,
            "provider must never auto-sleep above the documented cap"
        );
        self.sleeps.lock().unwrap().push(duration);
    }
}

type HttpProvider = WebDavProvider<LoopbackHttpTransport, TestCredentials, RecordingClock>;

fn make_provider(
    server: &TestDavServer,
    token: &str,
) -> (
    HttpProvider,
    QuarkWebDavConfig,
    TestCredentials,
    RecordingClock,
) {
    server.add_collection("GameHubTests");
    let config =
        QuarkWebDavConfig::new(&server.base_url(), "GameHubTests", "account-http-tests").unwrap();
    let transport = LoopbackHttpTransport::with_timeouts(TEST_TIMEOUT, TEST_TIMEOUT).unwrap();
    let credentials = TestCredentials::new(token);
    let clock = RecordingClock::new();
    let provider = WebDavProvider::with_clock(
        config.clone(),
        transport,
        credentials.clone(),
        clock.clone(),
    );
    (provider, config, credentials, clock)
}

fn authenticated_provider(
    server: &TestDavServer,
) -> (
    HttpProvider,
    QuarkWebDavConfig,
    TestCredentials,
    RecordingClock,
) {
    server.set_required_authorization(Some(TEST_TOKEN));
    make_provider(server, TEST_TOKEN)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn real_http_put_propfind_head_get_and_sha256_readback_on_loopback() {
    let server = TestDavServer::start();
    let (mut provider, config, credentials, clock) = authenticated_provider(&server);

    let layout = SnapshotLayout::new("game-http-1", "snap-http-1").unwrap();
    let paths = config.scope().snapshot_paths(&layout).unwrap();
    let archive: Vec<u8> = (0..(256 * 1024 + 17))
        .map(|index| ((index * 31 + 7) % 251) as u8)
        .collect();
    let manifest = br#"{"schemaVersion":"1.0","snapshotId":"snap-http-1"}"#;

    let published = publish_snapshot(&mut provider, &paths, &archive, manifest).unwrap();
    assert!(matches!(
        published.archive_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));
    assert!(matches!(
        published.manifest_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));

    // PROPFIND Depth: 0 via stat.
    let meta = provider.stat(paths.archive()).unwrap().unwrap();
    assert_eq!(meta.kind, RemoteKind::File);
    assert_eq!(meta.size, Some(archive.len() as u64));
    assert!(meta.etag.is_some());

    // PROPFIND Depth: 1 via list_children.
    let directory = config
        .scope()
        .resolve("GameHub/v1/games/game-http-1/snapshots/snap-http-1")
        .unwrap();
    let page = provider
        .list_children(&directory, ListChildrenRequest::first_page(10))
        .unwrap();
    let names: Vec<&str> = page
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, vec!["manifest.json", "save.zip"]);
    assert!(page.next_cursor.is_none());
    // Depth 0 / Depth 1 queries plus the PROPFINDs used while ensuring parent collections.
    assert!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "PROPFIND")
            .count()
            >= 2
    );

    // HEAD metadata.
    let head = provider.head(paths.archive()).unwrap().unwrap();
    assert_eq!(head.length, Some(archive.len() as u64));
    assert_eq!(head.etag, meta.etag);

    // Buffered GET and buffered SHA-256 readback.
    let downloaded = provider.get(paths.archive()).unwrap();
    assert_eq!(downloaded.body(), archive.as_slice());
    let expected = ExpectedObject::from_bytes(&archive);
    let verified = provider.readback(paths.archive(), &expected).unwrap();
    assert!(verified.verified);
    assert_eq!(verified.length, archive.len() as u64);
    assert_eq!(verified.sha256, expected.sha256);

    // The manifest is a separate, independently readable object.
    assert_eq!(provider.get(paths.manifest()).unwrap().body(), manifest);

    let requests = server.requests();
    let archive_len = archive.len().to_string();
    let archive_put = requests
        .iter()
        .find(|request| {
            request.method == "PUT" && request.path == paths.archive().full_path().as_str()
        })
        .expect("archive PUT recorded");
    assert_eq!(
        archive_put.header("content-length"),
        Some(archive_len.as_str())
    );
    assert_eq!(archive_put.header("if-none-match"), Some("*"));
    assert_eq!(archive_put.header("authorization"), Some(TEST_TOKEN));
    assert_eq!(archive_put.header("transfer-encoding"), None);
    assert!(requests.iter().any(|request| request.method == "MKCOL"));
    assert!(requests.iter().any(|request| request.method == "HEAD"));
    assert!(
        requests
            .iter()
            .filter(|request| request.method == "GET")
            .count()
            >= 3
    );
    assert!(server
        .stored_body(paths.archive().full_path().as_str())
        .is_some());
    // No retry happened on the happy path, and the credentials were never invalidated.
    assert!(clock.sleeps().is_empty());
    assert_eq!(credentials.invalidations(), 0);
}

#[test]
fn unauthorized_and_forbidden_are_not_retried_over_real_http() {
    let server = TestDavServer::start();
    server.add_collection("GameHubTests");
    server.set_required_authorization(Some("Bearer expected-test-token"));
    let config =
        QuarkWebDavConfig::new(&server.base_url(), "GameHubTests", "account-auth").unwrap();
    let transport = LoopbackHttpTransport::with_timeouts(TEST_TIMEOUT, TEST_TIMEOUT).unwrap();
    let credentials = TestCredentials::new("Bearer deliberately-wrong-test-token");
    let clock = RecordingClock::new();
    let mut provider = WebDavProvider::with_clock(
        config.clone(),
        transport,
        credentials.clone(),
        clock.clone(),
    );
    let path = config.scope().resolve("unauthorized.bin").unwrap();

    let error = provider.stat(&path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::AuthRequired);
    assert_eq!(error.code(), "AUTH_REQUIRED");
    assert_eq!(error.http_status(), Some(401));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PROPFIND");
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer deliberately-wrong-test-token")
    );
    assert!(clock.sleeps().is_empty());
    assert_eq!(credentials.invalidations(), 1);

    // 403: fresh server, matching credentials, explicit forbidden response for the read.
    let forbidden_server = TestDavServer::start();
    let (mut forbidden_provider, forbidden_config, forbidden_credentials, forbidden_clock) =
        authenticated_provider(&forbidden_server);
    let forbidden_path = forbidden_config.scope().resolve("forbidden.bin").unwrap();
    forbidden_server.push_fault(
        Some("PROPFIND"),
        Some(forbidden_path.full_path().as_str()),
        FaultAction::Status {
            status: 403,
            headers: Vec::new(),
            body: b"access denied".to_vec(),
        },
    );
    let error = forbidden_provider.stat(&forbidden_path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::Forbidden);
    assert_eq!(error.code(), "ACCESS_FORBIDDEN");
    assert_eq!(error.http_status(), Some(403));
    assert_eq!(forbidden_server.requests().len(), 1);
    assert!(forbidden_clock.sleeps().is_empty());
    assert_eq!(forbidden_credentials.invalidations(), 0);
}

#[test]
fn read_only_request_retries_twice_with_one_then_three_second_backoff() {
    let server = TestDavServer::start();
    let (mut provider, config, _credentials, clock) = authenticated_provider(&server);
    let path = config.scope().resolve("retry.bin").unwrap();
    for _ in 0..5 {
        server.push_fault(
            Some("GET"),
            Some(path.full_path().as_str()),
            FaultAction::Status {
                status: 500,
                headers: Vec::new(),
                body: b"temporary failure".to_vec(),
            },
        );
    }

    let error = provider.get(&path).unwrap_err();
    assert!(error.is_retryable());
    assert_eq!(error.code(), "SERVER_TEMPORARILY_UNAVAILABLE");
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(3)]
    );
    assert_eq!(server.count("GET", path.full_path().as_str()), 3);

    // 429 with Retry-After larger than the default backoff: sleep the hint, still
    // at most two retries, and surface the server's retry_after on the final error.
    let limited_server = TestDavServer::start();
    let (mut limited_provider, limited_config, _limited_credentials, limited_clock) =
        authenticated_provider(&limited_server);
    let limited_path = limited_config.scope().resolve("limited.bin").unwrap();
    for _ in 0..5 {
        limited_server.push_fault(
            Some("GET"),
            Some(limited_path.full_path().as_str()),
            FaultAction::Status {
                status: 429,
                headers: vec![("Retry-After".to_owned(), "5".to_owned())],
                body: b"slow down".to_vec(),
            },
        );
    }
    let error = limited_provider.get(&limited_path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::RateLimited);
    assert_eq!(error.code(), "RATE_LIMITED");
    assert_eq!(error.retry_after(), Some(Duration::from_secs(5)));
    assert_eq!(
        limited_clock.sleeps(),
        vec![Duration::from_secs(5), Duration::from_secs(5)]
    );
    assert_eq!(
        limited_server.count("GET", limited_path.full_path().as_str()),
        3
    );

    // A hint above MAX_AUTOMATIC_RETRY_DELAY is returned to the caller without sleeping
    // or retrying.
    let impatient_server = TestDavServer::start();
    let (mut impatient_provider, impatient_config, _credentials, impatient_clock) =
        authenticated_provider(&impatient_server);
    let impatient_path = impatient_config
        .scope()
        .resolve("come-back-later.bin")
        .unwrap();
    impatient_server.push_fault(
        Some("GET"),
        Some(impatient_path.full_path().as_str()),
        FaultAction::Status {
            status: 429,
            headers: vec![("Retry-After".to_owned(), "60".to_owned())],
            body: Vec::new(),
        },
    );
    let error = impatient_provider.get(&impatient_path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::RateLimited);
    assert_eq!(error.retry_after(), Some(Duration::from_secs(60)));
    assert!(impatient_clock.sleeps().is_empty());
    assert_eq!(
        impatient_server.count("GET", impatient_path.full_path().as_str()),
        1
    );
}

#[test]
fn stalled_response_times_out_on_read_idle_without_a_total_request_deadline() {
    let server = TestDavServer::start();
    let mut transport = LoopbackHttpTransport::with_timeouts(
        Duration::from_millis(500),
        Duration::from_millis(180),
    )
    .unwrap();
    let mut credentials = TestCredentials::new(TEST_TOKEN);
    let stall_path = "GameHubTests/stall/headers.bin";
    let request = HttpRequest::new(
        HttpMethod::Get,
        format!("{}/{stall_path}", server.base_url()),
        vec![("Accept-Encoding".to_owned(), "identity".to_owned())],
        Vec::new(),
    );
    server.push_fault(
        Some("GET"),
        Some(stall_path),
        FaultAction::StallBeforeResponse,
    );
    let started = Instant::now();
    let failure = transport.send(&request, &mut credentials).unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Timeout);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(150));
    assert!(
        elapsed < Duration::from_secs(2),
        "read timeout must be the configured idle timeout, not 60s"
    );

    // Mid-body stall: headers and some bytes arrive, then no data for longer than the
    // idle timeout. Both buffered and streaming reads must classify this as Timeout.
    let partial_path = "GameHubTests/stall/body.bin";
    server.push_fault(
        Some("GET"),
        Some(partial_path),
        FaultAction::StallMidBody {
            content_length: 4096,
            partial: vec![1u8; 1024],
        },
    );
    let streaming_request = HttpRequest::new(
        HttpMethod::Get,
        format!("{}/{partial_path}", server.base_url()),
        Vec::new(),
        Vec::new(),
    );
    let mut sink = Vec::new();
    let failure = transport
        .send_read_streaming(&streaming_request, &mut credentials, &mut sink)
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Timeout);
    assert_eq!(sink.len(), 1024);
    assert!(sink.iter().all(|byte| *byte == 1));

    server.push_fault(
        Some("GET"),
        Some(partial_path),
        FaultAction::StallMidBody {
            content_length: 4096,
            partial: vec![2u8; 2048],
        },
    );
    let failure = transport
        .send(&streaming_request, &mut credentials)
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Timeout);
}

#[test]
fn connection_refused_is_classified_as_connect() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let request = HttpRequest::new(
        HttpMethod::Get,
        format!("http://127.0.0.1:{port}/GameHubTests/refused.bin"),
        Vec::new(),
        Vec::new(),
    );

    // Production ordering is connect timeout (10s) < read-idle timeout (60s). A
    // connect timeout must be a Connect failure (nothing was sent), not an ambiguous
    // response Timeout. Use a short connect timeout so it beats the OS refusal.
    let mut timeout_transport =
        LoopbackHttpTransport::with_timeouts(Duration::from_millis(150), Duration::from_secs(5))
            .unwrap();
    let started = Instant::now();
    let failure = timeout_transport
        .send(&request, &mut TestCredentials::new(TEST_TOKEN))
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Connect);
    assert!(started.elapsed() >= Duration::from_millis(120));
    assert!(started.elapsed() < Duration::from_secs(2));

    // A refused loopback connect takes about two seconds on this Windows host, so
    // both timeouts must be longer than that to observe the OS refusal rather than a
    // timeout. (Production uses 10s connect / 60s read-idle.)
    let mut transport =
        LoopbackHttpTransport::with_timeouts(Duration::from_secs(4), Duration::from_secs(5))
            .unwrap();
    let failure = transport
        .send(&request, &mut TestCredentials::new(TEST_TOKEN))
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Connect);
}

#[test]
fn real_http_read_timeouts_retry_at_most_twice_and_return_a_retryable_error() {
    let server = TestDavServer::start();
    server.add_collection("GameHubTests");
    let config =
        QuarkWebDavConfig::new(&server.base_url(), "GameHubTests", "account-timeout").unwrap();
    let transport = LoopbackHttpTransport::with_timeouts(
        Duration::from_millis(500),
        Duration::from_millis(150),
    )
    .unwrap();
    let clock = RecordingClock::new();
    let mut provider = WebDavProvider::with_clock(
        config.clone(),
        transport,
        TestCredentials::new(TEST_TOKEN),
        clock.clone(),
    );
    let path = config.scope().resolve("stall.bin").unwrap();
    for _ in 0..3 {
        server.push_fault(
            Some("PROPFIND"),
            Some(path.full_path().as_str()),
            FaultAction::StallBeforeResponse,
        );
    }

    let started = Instant::now();
    let error = provider.stat(&path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::Retryable);
    assert_eq!(error.code(), "TRANSPORT_READ_FAILED");
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(3)]
    );
    assert_eq!(server.count("PROPFIND", path.full_path().as_str()), 3);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "three read-idle timeouts only; fake clock sleep was recorded, not waited"
    );
}

#[test]
fn redirects_are_never_followed_to_loopback_or_non_loopback_hosts() {
    let target = TestDavServer::start();
    let source = TestDavServer::start();
    let (mut provider, config, _credentials, clock) = authenticated_provider(&source);
    let path = config.scope().resolve("redirect.bin").unwrap();

    // Redirect to another loopback HTTP server: must not contact it.
    let loopback_location = format!("{}/GameHubTests/stolen.bin", target.base_url());
    source.push_fault(
        Some("GET"),
        Some(path.full_path().as_str()),
        FaultAction::Status {
            status: 302,
            headers: vec![("Location".to_owned(), loopback_location)],
            body: b"redirect".to_vec(),
        },
    );
    let error = provider.get(&path).unwrap_err();
    assert_eq!(error.code(), "REDIRECT_REFUSED");
    assert_eq!(error.http_status(), Some(302));
    assert!(error.kind() == StorageErrorKind::NonRetryable);
    assert_eq!(source.count("GET", path.full_path().as_str()), 1);
    assert!(target.requests().is_empty());
    assert!(clock.sleeps().is_empty());

    // Redirect to a non-loopback host: still a plain 3xx response, never followed.
    source.push_fault(
        Some("GET"),
        Some(path.full_path().as_str()),
        FaultAction::Status {
            status: 307,
            headers: vec![(
                "Location".to_owned(),
                "http://example.invalid/outside".to_owned(),
            )],
            body: Vec::new(),
        },
    );
    let error = provider.get(&path).unwrap_err();
    assert_eq!(error.code(), "REDIRECT_REFUSED");
    assert_eq!(error.http_status(), Some(307));
    assert_eq!(source.count("GET", path.full_path().as_str()), 2);
    assert!(target.requests().is_empty());
    assert!(clock.sleeps().is_empty());
}

#[test]
fn credentials_never_appear_in_errors_or_debug_output() {
    let server = TestDavServer::start();
    server.add_collection("GameHubTests");
    let sentinel = "Bearer test-only-SENTINEL-7f3c9a";
    server.set_required_authorization(Some("Bearer expected-test-token"));
    server.echo_authorization_in_401(true);
    let config =
        QuarkWebDavConfig::new(&server.base_url(), "GameHubTests", "account-leak").unwrap();
    let transport = LoopbackHttpTransport::with_timeouts(TEST_TIMEOUT, TEST_TIMEOUT).unwrap();
    let clock = RecordingClock::new();
    let mut provider = WebDavProvider::with_clock(
        config.clone(),
        transport,
        TestCredentials::new(sentinel),
        clock,
    );
    let path = config.scope().resolve("private.bin").unwrap();

    let error = provider.stat(&path).unwrap_err();
    // The test server really did echo the credential in its 401 body; the storage error
    // must still be a static, credential-free message.
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("authorization"), Some(sentinel));
    assert_eq!(error.http_status(), Some(401));
    assert_eq!(error.kind(), StorageErrorKind::AuthRequired);

    let surfaces = [
        error.to_string(),
        format!("{error:?}"),
        provider.config().display(),
        format!("{:?}", provider.config()),
        format!("{:?}", provider.config().identity()),
        format!("{:?}", LoopbackHttpTransport::new().unwrap()),
    ];
    for surface in surfaces {
        assert!(
            !surface.contains("SENTINEL"),
            "credential leaked in: {surface}"
        );
        assert!(
            !surface.contains("expected-test-token"),
            "credential leaked in: {surface}"
        );
    }
}

#[test]
fn transport_rejects_non_loopback_urls_and_injected_headers_before_asking_for_credentials() {
    let mut transport = LoopbackHttpTransport::new().unwrap();
    let mut credentials = TestCredentials::new(TEST_TOKEN);
    for url in [
        "http://192.0.2.10:80/GameHubTests/a.bin",
        "http://localhost:5244/GameHubTests/a.bin",
        "http://127.0.0.2:5244/GameHubTests/a.bin",
        "https://127.0.0.1:5244/GameHubTests/a.bin",
        "http://127.0.0.1:5244/GameHubTests/a.bin?token=1",
        "http://127.0.0.1:5244/GameHubTests/a.bin#fragment",
        "http://user:pass@127.0.0.1:5244/GameHubTests/a.bin",
        "http://127.0.0.1:5244/GameHubTests/%2e%2e/a.bin",
        "http://127.0.0.1:5244/GameHubTests/../a.bin",
    ] {
        let request = HttpRequest::new(HttpMethod::Get, url, Vec::new(), Vec::new());
        let failure = transport.send(&request, &mut credentials).unwrap_err();
        assert_eq!(
            failure.kind(),
            TransportFailureKind::Protocol,
            "refuse {url:?}"
        );
    }
    assert_eq!(credentials.authorization_calls(), 0);

    // The URL is valid but the header value would split the request; reject before
    // connecting or touching the credential source.
    let injected = HttpRequest::new(
        HttpMethod::Get,
        "http://127.0.0.1:9/GameHubTests/a.bin",
        vec![("X-Test".to_owned(), "ok\r\nX-Evil: 1".to_owned())],
        Vec::new(),
    );
    assert_eq!(
        transport
            .send(&injected, &mut credentials)
            .unwrap_err()
            .kind(),
        TransportFailureKind::Protocol
    );
    // Caller-supplied Authorization is never accepted; only CredentialSource may set it.
    let caller_authorization = HttpRequest::new(
        HttpMethod::Get,
        "http://127.0.0.1:9/GameHubTests/a.bin",
        vec![("Authorization".to_owned(), "Bearer from-request".to_owned())],
        Vec::new(),
    );
    assert_eq!(
        transport
            .send(&caller_authorization, &mut credentials)
            .unwrap_err()
            .kind(),
        TransportFailureKind::Protocol
    );
    assert_eq!(credentials.authorization_calls(), 0);
}

#[test]
fn streaming_put_and_readback_use_bounded_chunks_and_verify_sha256() {
    let server = TestDavServer::start();
    let (mut provider, config, _credentials, _clock) = authenticated_provider(&server);
    let path = config.scope().resolve("stream/blob.bin").unwrap();
    let data: Vec<u8> = (0..(3 * 1024 * 1024 + 123))
        .map(|index| ((index * 17 + (index >> 8)) % 256) as u8)
        .collect();
    let expected = ExpectedObject::from_bytes(&data);

    let outcome = provider
        .put_streaming(
            &path,
            Box::new(Cursor::new(data.clone())),
            &expected,
            PutCondition::CreateOnly,
        )
        .unwrap();
    assert!(matches!(
        outcome,
        PutOutcome::Acknowledged { status: 201, .. }
    ));

    let requests = server.requests();
    let expected_length = expected.length.to_string();
    let put = requests
        .iter()
        .find(|request| request.method == "PUT" && request.path == path.full_path().as_str())
        .expect("streaming PUT recorded");
    assert_eq!(put.header("content-length"), Some(expected_length.as_str()));
    assert_eq!(put.header("transfer-encoding"), None);
    assert_eq!(put.header("if-none-match"), Some("*"));
    assert_eq!(put.body_len, data.len());
    assert_eq!(server.stored_body(path.full_path().as_str()).unwrap(), data);

    // Streaming GET into a real file while hashing.
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("blob.download");
    let mut file = std::fs::File::create(&destination).unwrap();
    let report = provider
        .readback_streaming(&path, &expected, Some(&mut file))
        .unwrap();
    drop(file);
    assert!(report.verified);
    assert_eq!(report.length, expected.length);
    assert_eq!(report.sha256, expected.sha256);
    assert_eq!(std::fs::read(&destination).unwrap(), data);

    // Hash-only streaming readback also works, and a mismatching expectation is rejected.
    let report = provider.readback_streaming(&path, &expected, None).unwrap();
    assert_eq!(report.sha256, expected.sha256);
    let wrong = ExpectedObject::from_bytes(b"not the same bytes");
    let error = provider
        .readback_streaming(&path, &wrong, None)
        .unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::IntegrityMismatch);
    assert_eq!(error.code(), "READBACK_MISMATCH");
}

#[test]
fn streaming_put_refuses_a_reader_shorter_than_the_expected_length() {
    let server = TestDavServer::start();
    let (mut provider, config, _credentials, _clock) = authenticated_provider(&server);
    let path = config.scope().resolve("stream/short.bin").unwrap();
    let expected = ExpectedObject::from_bytes(b"0123456789");

    let error = provider
        .put_streaming(
            &path,
            Box::new(Cursor::new(b"short".to_vec())),
            &expected,
            PutCondition::CreateOnly,
        )
        .unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::UnknownOutcome);
    assert_eq!(error.code(), "WRITE_OUTCOME_UNKNOWN");
    // reqwest/hyper may notice the exhausted reader before flushing the request
    // headers, so the PUT may not reach the server at all. If it does reach the
    // server, it must be a single attempt (never retried after the ambiguous
    // failure) and the partial object must not have been applied.
    assert!(
        server
            .requests()
            .iter()
            .filter(|request| request.method == "PUT")
            .count()
            <= 1,
        "the failed streaming PUT must not be retried"
    );
    assert!(server.stored_body(path.full_path().as_str()).is_none());
}

#[test]
fn streaming_publish_writes_archive_before_manifest_and_verifies_reexisting_content() {
    let server = TestDavServer::start();
    let (mut provider, config, _credentials, _clock) = authenticated_provider(&server);
    let layout = SnapshotLayout::new("game-stream", "snap-stream").unwrap();
    let paths = config.scope().snapshot_paths(&layout).unwrap();
    let archive: Vec<u8> = (0..(512 * 1024 + 5))
        .map(|index| (index % 233) as u8)
        .collect();
    let expected = ExpectedObject::from_bytes(&archive);
    let manifest = br#"{"schemaVersion":"1.0","snapshotId":"snap-stream"}"#;

    let first = publish_snapshot_streaming(
        &mut provider,
        &paths,
        Cursor::new(archive.clone()),
        &expected,
        manifest,
    )
    .unwrap();
    assert!(matches!(
        first.archive_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));
    assert!(matches!(
        first.manifest_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));
    let requests = server.requests();
    let archive_put = requests
        .iter()
        .position(|request| {
            request.method == "PUT" && request.path == paths.archive().full_path().as_str()
        })
        .unwrap();
    let manifest_put = requests
        .iter()
        .position(|request| {
            request.method == "PUT" && request.path == paths.manifest().full_path().as_str()
        })
        .unwrap();
    assert!(archive_put < manifest_put);

    // Already present: CreateOnly gets 412, then the original path is read back in full
    // and streamed (not re-uploaded) before the manifest step proceeds.
    let puts_before = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .count();
    let second = publish_snapshot_streaming(
        &mut provider,
        &paths,
        Cursor::new(archive.clone()),
        &expected,
        manifest,
    )
    .unwrap();
    assert!(matches!(
        second.archive_outcome(),
        PutOutcome::AlreadyPresentVerified { .. }
    ));
    assert!(matches!(
        second.manifest_outcome(),
        PutOutcome::AlreadyPresentVerified { .. }
    ));
    let after = server.requests();
    assert_eq!(
        after
            .iter()
            .filter(|request| request.method == "PUT")
            .count(),
        puts_before + 2,
        "second publish sends at most one PUT per fixed object, then verifies by GET"
    );
    assert_eq!(
        after
            .iter()
            .filter(|request| request.method == "GET"
                && request.path == paths.archive().full_path().as_str())
            .count(),
        1
    );

    // Different content at the same fixed path: no overwrite, integrity failure.
    let different = b"a different archive payload";
    let different_expected = ExpectedObject::from_bytes(different);
    let error = publish_snapshot_streaming(
        &mut provider,
        &paths,
        Cursor::new(different.to_vec()),
        &different_expected,
        manifest,
    )
    .unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::IntegrityMismatch);
    assert_eq!(
        server
            .stored_body(paths.archive().full_path().as_str())
            .unwrap(),
        archive,
        "existing archive must not be overwritten when content differs"
    );
}

#[test]
fn lost_put_response_is_reconciled_by_readback_of_the_original_path_without_resending_put() {
    let server = TestDavServer::start();
    let (mut provider, config, _credentials, _clock) = authenticated_provider(&server);
    let path = config.scope().resolve("lost/write.bin").unwrap();
    let data = b"write committed but the response was lost".to_vec();
    server.push_fault(
        Some("PUT"),
        Some(path.full_path().as_str()),
        FaultAction::DropResponseAfterHandling,
    );

    let outcome = provider
        .put(&path, &data, PutCondition::CreateOnly)
        .unwrap();
    match outcome {
        PutOutcome::ConfirmedAfterLostResponse { readback } => {
            assert!(readback.verified);
            assert_eq!(readback.length, data.len() as u64);
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert_eq!(server.count("PUT", path.full_path().as_str()), 1);
    assert!(server.count("GET", path.full_path().as_str()) >= 1);
    assert_eq!(server.stored_body(path.full_path().as_str()).unwrap(), data);
}

struct VecOnlyTransport {
    calls: u32,
    response: HttpResponse,
    last_body: Vec<u8>,
}

impl Transport for VecOnlyTransport {
    fn send(
        &mut self,
        request: &HttpRequest,
        credential_source: &mut dyn CredentialSource,
    ) -> Result<HttpResponse, TransportFailure> {
        self.calls += 1;
        let _ = credential_source.authorization();
        self.last_body = request.body().to_vec();
        Ok(self.response.clone())
    }
}

#[test]
fn legacy_vec_only_transport_has_explicitly_bounded_streaming_fallbacks() {
    let mut credentials = TestCredentials::new(TEST_TOKEN);
    let cap = MAX_BUFFERED_STREAM_FALLBACK;
    let mut transport = VecOnlyTransport {
        calls: 0,
        response: HttpResponse::new(200, Vec::new(), Vec::new()),
        last_body: Vec::new(),
    };
    let put_request = HttpRequest::new(
        HttpMethod::Put,
        "http://127.0.0.1:9/GameHubTests/too-big.bin".to_owned(),
        Vec::new(),
        Vec::new(),
    );

    // Above the fallback cap: refused before reading or sending a 2 GiB-scale body.
    let failure = transport
        .send_write_streaming(
            &put_request,
            &mut credentials,
            Box::new(Cursor::new(vec![0u8; cap as usize + 1])),
            cap + 1,
        )
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::StreamingUnsupported);
    assert_eq!(transport.calls, 0);
    assert_eq!(credentials.authorization_calls(), 0);

    // A short reader is a pre-send local failure, never a successful PUT.
    let failure = transport
        .send_write_streaming(
            &put_request,
            &mut credentials,
            Box::new(Cursor::new(b"short".to_vec())),
            10,
        )
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::Protocol);
    assert_eq!(transport.calls, 0);

    // Within the cap the legacy fake still works through the default implementation.
    let data = b"bounded legacy fallback".to_vec();
    let response = transport
        .send_write_streaming(
            &put_request,
            &mut credentials,
            Box::new(Cursor::new(data.clone())),
            data.len() as u64,
        )
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(transport.calls, 1);
    assert_eq!(transport.last_body, data);

    let get_request = HttpRequest::new(
        HttpMethod::Get,
        "http://127.0.0.1:9/GameHubTests/blob.bin".to_owned(),
        Vec::new(),
        Vec::new(),
    );
    transport.response = HttpResponse::new(
        200,
        vec![("Content-Length".to_owned(), (cap + 1).to_string())],
        vec![7u8; cap as usize + 1],
    );
    let mut sink = Vec::new();
    let failure = transport
        .send_read_streaming(&get_request, &mut credentials, &mut sink)
        .unwrap_err();
    assert_eq!(failure.kind(), TransportFailureKind::StreamingUnsupported);
    assert!(sink.is_empty());
    assert_eq!(transport.calls, 2);

    transport.response = HttpResponse::new(
        200,
        vec![("Content-Length".to_owned(), "5".to_owned())],
        b"small".to_vec(),
    );
    let head = transport
        .send_read_streaming(&get_request, &mut credentials, &mut sink)
        .unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(sink, b"small");
    assert_eq!(transport.calls, 3);
}
