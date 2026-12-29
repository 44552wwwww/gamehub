//! 协议层集成测试。全部流量都在内存 fake transport 中；没有任何真实网络实现。

use super::crypto::sha256_hex;
use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone)]
struct FakeClock {
    state: Rc<RefCell<FakeClockState>>,
}

struct FakeClockState {
    now: SystemTime,
    sleeps: Vec<Duration>,
}

impl FakeClock {
    fn new(now_epoch_seconds: u64) -> Self {
        Self {
            state: Rc::new(RefCell::new(FakeClockState {
                now: UNIX_EPOCH + Duration::from_secs(now_epoch_seconds),
                sleeps: Vec::new(),
            })),
        }
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.state.borrow().sleeps.clone()
    }
}

impl RetryClock for FakeClock {
    fn now(&self) -> SystemTime {
        self.state.borrow().now
    }

    fn sleep(&mut self, duration: Duration) {
        let mut state = self.state.borrow_mut();
        state.sleeps.push(duration);
        state.now += duration;
    }
}

struct FakeCredentialState {
    token: Option<String>,
    invalidations: u32,
    reauth_calls: u32,
    reauth_succeeds: bool,
}

#[derive(Clone)]
struct FakeCredentials {
    state: Rc<RefCell<FakeCredentialState>>,
}

impl FakeCredentials {
    fn new(token: &str, reauth_succeeds: bool) -> Self {
        Self {
            state: Rc::new(RefCell::new(FakeCredentialState {
                token: Some(token.to_owned()),
                invalidations: 0,
                reauth_calls: 0,
                reauth_succeeds,
            })),
        }
    }

    fn invalidations(&self) -> u32 {
        self.state.borrow().invalidations
    }

    fn reauth_calls(&self) -> u32 {
        self.state.borrow().reauth_calls
    }

    fn has_token(&self) -> bool {
        self.state.borrow().token.is_some()
    }
}

impl CredentialSource for FakeCredentials {
    fn authorization(&mut self) -> Option<SecretHeader> {
        let state = self.state.borrow();
        state
            .token
            .as_ref()
            .and_then(|token| SecretHeader::new(format!("Bearer {token}")).ok())
    }

    fn reauthorize(&mut self) -> Result<(), CredentialError> {
        let mut state = self.state.borrow_mut();
        state.reauth_calls += 1;
        if state.reauth_succeeds {
            state.token = Some("reauthorized-token".to_owned());
            Ok(())
        } else {
            Err(CredentialError::new("REAUTH_DENIED"))
        }
    }

    fn invalidate(&mut self) {
        let mut state = self.state.borrow_mut();
        state.invalidations += 1;
        state.token = None;
    }
}

#[derive(Clone, Debug)]
enum FakeNode {
    Collection,
    File { body: Vec<u8>, etag: String },
}

#[derive(Clone, Debug)]
enum InterceptAction {
    Transport(TransportFailureKind),
    Http {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
}

#[derive(Clone, Debug)]
struct Intercept {
    method: Option<HttpMethod>,
    path: Option<String>,
    action: InterceptAction,
}

impl Intercept {
    fn matches(&self, method: HttpMethod, path: &str) -> bool {
        self.method.map_or(true, |expected| expected == method)
            && self
                .path
                .as_deref()
                .map_or(true, |expected| expected == path)
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: HttpMethod,
    url: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    authenticated: bool,
}

#[derive(Default)]
struct FakeDavState {
    resources: BTreeMap<String, FakeNode>,
    requests: Vec<RecordedRequest>,
    intercepts: VecDeque<Intercept>,
    drop_next_put_response: bool,
    mount_prefix: Option<String>,
}

#[derive(Clone)]
struct FakeDav {
    state: Rc<RefCell<FakeDavState>>,
}

impl FakeDav {
    fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(FakeDavState::default())),
        }
    }

    fn add_parents(&self, full: &str) {
        let mut state = self.state.borrow_mut();
        let mut current = String::new();
        for part in full.split('/') {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            state
                .resources
                .entry(current.clone())
                .or_insert(FakeNode::Collection);
        }
    }

    fn add_collection(&self, full: &str) {
        if let Some((parent, _)) = full.rsplit_once('/') {
            self.add_parents(parent);
        }
        self.state
            .borrow_mut()
            .resources
            .insert(full.to_owned(), FakeNode::Collection);
    }

    fn add_file(&self, full: &str, body: &[u8]) {
        if let Some((parent, _)) = full.rsplit_once('/') {
            self.add_parents(parent);
        }
        let etag = format!("\"{}\"", &sha256_hex(body)[..16]);
        self.state.borrow_mut().resources.insert(
            full.to_owned(),
            FakeNode::File {
                body: body.to_vec(),
                etag,
            },
        );
    }

    fn replace_file_body_keeping_etag(&self, full: &str, new_body: &[u8]) {
        if let Some(FakeNode::File { body, .. }) = self.state.borrow_mut().resources.get_mut(full) {
            *body = new_body.to_vec();
        }
    }

    fn file_body(&self, full: &str) -> Option<Vec<u8>> {
        match self.state.borrow().resources.get(full) {
            Some(FakeNode::File { body, .. }) => Some(body.clone()),
            _ => None,
        }
    }

    fn queue_transport_failure_for(
        &self,
        method: HttpMethod,
        full: &str,
        kind: TransportFailureKind,
    ) {
        self.state.borrow_mut().intercepts.push_back(Intercept {
            method: Some(method),
            path: Some(full.to_owned()),
            action: InterceptAction::Transport(kind),
        });
    }

    fn queue_http_for(
        &self,
        method: HttpMethod,
        full: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) {
        self.state.borrow_mut().intercepts.push_back(Intercept {
            method: Some(method),
            path: Some(full.to_owned()),
            action: InterceptAction::Http {
                status,
                headers,
                body,
            },
        });
    }

    fn set_drop_next_put_response(&self, value: bool) {
        self.state.borrow_mut().drop_next_put_response = value;
    }

    fn set_mount_prefix(&self, prefix: &str) {
        self.state.borrow_mut().mount_prefix = Some(prefix.to_owned());
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.borrow().requests.clone()
    }
}

impl Transport for FakeDav {
    fn send(
        &mut self,
        request: &HttpRequest,
        credentials: &mut dyn CredentialSource,
    ) -> Result<HttpResponse, TransportFailure> {
        let authenticated = credentials.authorization().is_some();
        let raw_path = path_from_url(request.url());
        let mut state = self.state.borrow_mut();
        let path = match state
            .mount_prefix
            .as_deref()
            .and_then(|mount| raw_path.strip_prefix(&format!("{mount}/")))
        {
            Some(stripped) => stripped.to_owned(),
            None => raw_path,
        };
        state.requests.push(RecordedRequest {
            method: request.method(),
            url: request.url().to_owned(),
            path: path.clone(),
            headers: request.headers().to_vec(),
            body: request.body().to_vec(),
            authenticated,
        });

        if let Some(index) = state
            .intercepts
            .iter()
            .position(|intercept| intercept.matches(request.method(), &path))
        {
            let intercept = state.intercepts.remove(index).expect("index from position");
            return match intercept.action {
                InterceptAction::Transport(kind) => Err(TransportFailure::new(kind)),
                InterceptAction::Http {
                    status,
                    headers,
                    body,
                } => Ok(HttpResponse::new(status, headers, body)),
            };
        }

        if !authenticated {
            return Ok(HttpResponse::new(
                401,
                Vec::new(),
                b"missing credential".to_vec(),
            ));
        }

        match request.method() {
            HttpMethod::Delete => {
                return Ok(HttpResponse::new(
                    405,
                    Vec::new(),
                    b"not implemented in fixture".to_vec(),
                ));
            }
            HttpMethod::Propfind => {
                let depth = request.header("depth").unwrap_or("0").trim();
                let Some(node) = state.resources.get(&path).cloned() else {
                    return Ok(HttpResponse::new(404, Vec::new(), b"not found".to_vec()));
                };
                let mut items: Vec<(String, FakeNode)> = vec![(path.clone(), node.clone())];
                if depth == "1" && matches!(node, FakeNode::Collection) {
                    let prefix = format!("{path}/");
                    for (key, child) in &state.resources {
                        if let Some(rest) = key.strip_prefix(&prefix) {
                            if !rest.is_empty() && !rest.contains('/') {
                                items.push((key.clone(), child.clone()));
                            }
                        }
                    }
                }
                let xml = multistatus_xml(&items, state.mount_prefix.as_deref());
                Ok(HttpResponse::new(
                    207,
                    vec![(
                        "Content-Type".to_owned(),
                        "application/xml; charset=utf-8".to_owned(),
                    )],
                    xml.into_bytes(),
                ))
            }
            HttpMethod::Mkcol => {
                if state.resources.contains_key(&path) {
                    return Ok(HttpResponse::new(405, Vec::new(), Vec::new()));
                }
                if parent_path(&path).is_some_and(|parent| {
                    !parent.is_empty() && !state.resources.contains_key(&parent)
                }) {
                    return Ok(HttpResponse::new(409, Vec::new(), Vec::new()));
                }
                state.resources.insert(path.clone(), FakeNode::Collection);
                Ok(HttpResponse::new(201, Vec::new(), Vec::new()))
            }
            HttpMethod::Put => {
                if parent_path(&path).is_some_and(|parent| {
                    !parent.is_empty() && !state.resources.contains_key(&parent)
                }) {
                    return Ok(HttpResponse::new(409, Vec::new(), Vec::new()));
                }
                let etag = format!("\"{}\"", &sha256_hex(request.body())[..16]);
                match state.resources.get(&path).cloned() {
                    Some(FakeNode::Collection) => {
                        Ok(HttpResponse::new(405, Vec::new(), Vec::new()))
                    }
                    Some(FakeNode::File {
                        etag: current_etag, ..
                    }) => {
                        if request.header("if-none-match") == Some("*") {
                            return Ok(HttpResponse::new(412, Vec::new(), Vec::new()));
                        }
                        if let Some(expected) = request.header("if-match") {
                            if expected != current_etag.as_str() {
                                return Ok(HttpResponse::new(412, Vec::new(), Vec::new()));
                            }
                        }
                        state.resources.insert(
                            path.clone(),
                            FakeNode::File {
                                body: request.body().to_vec(),
                                etag: etag.clone(),
                            },
                        );
                        if state.drop_next_put_response {
                            state.drop_next_put_response = false;
                            return Err(TransportFailure::new(TransportFailureKind::ResponseLost));
                        }
                        Ok(HttpResponse::new(
                            204,
                            vec![("ETag".to_owned(), etag)],
                            Vec::new(),
                        ))
                    }
                    None => {
                        if request.header("if-match").is_some() {
                            return Ok(HttpResponse::new(412, Vec::new(), Vec::new()));
                        }
                        state.resources.insert(
                            path.clone(),
                            FakeNode::File {
                                body: request.body().to_vec(),
                                etag: etag.clone(),
                            },
                        );
                        if state.drop_next_put_response {
                            state.drop_next_put_response = false;
                            return Err(TransportFailure::new(TransportFailureKind::ResponseLost));
                        }
                        Ok(HttpResponse::new(
                            201,
                            vec![("ETag".to_owned(), etag)],
                            Vec::new(),
                        ))
                    }
                }
            }
            HttpMethod::Get => match state.resources.get(&path).cloned() {
                Some(FakeNode::File { body, etag }) => {
                    let headers = vec![
                        ("Content-Length".to_owned(), body.len().to_string()),
                        ("ETag".to_owned(), etag),
                        ("X-GameHub-Version".to_owned(), "fake-v1".to_owned()),
                    ];
                    Ok(HttpResponse::new(200, headers, body))
                }
                Some(FakeNode::Collection) => Ok(HttpResponse::new(405, Vec::new(), Vec::new())),
                None => Ok(HttpResponse::new(404, Vec::new(), b"not found".to_vec())),
            },
            HttpMethod::Head => match state.resources.get(&path).cloned() {
                Some(FakeNode::File { body, etag }) => {
                    let headers = vec![
                        ("Content-Length".to_owned(), body.len().to_string()),
                        ("ETag".to_owned(), etag),
                        ("X-GameHub-Version".to_owned(), "fake-v1".to_owned()),
                    ];
                    Ok(HttpResponse::new(200, headers, Vec::new()))
                }
                Some(FakeNode::Collection) => Ok(HttpResponse::new(200, Vec::new(), Vec::new())),
                None => Ok(HttpResponse::new(404, Vec::new(), Vec::new())),
            },
        }
    }
}

fn path_from_url(url: &str) -> String {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    without_scheme
        .find('/')
        .map(|index| without_scheme[index + 1..].to_owned())
        .unwrap_or_default()
}

fn parent_path(path: &str) -> Option<String> {
    path.rsplit_once('/').map(|(parent, _)| parent.to_owned())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn multistatus_xml(items: &[(String, FakeNode)], mount_prefix: Option<&str>) -> String {
    let mut xml =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for (key, node) in items {
        xml.push_str("<D:response><D:href>/");
        if let Some(mount) = mount_prefix {
            xml.push_str(mount);
            xml.push('/');
        }
        xml.push_str(&xml_escape(key));
        if matches!(node, FakeNode::Collection) {
            xml.push('/');
        }
        xml.push_str("</D:href><D:propstat><D:prop>");
        match node {
            FakeNode::Collection => {
                xml.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
            }
            FakeNode::File { body, etag } => {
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

struct Fixture {
    provider: WebDavProvider<FakeDav, FakeCredentials, FakeClock>,
    dav: FakeDav,
    credentials: FakeCredentials,
    clock: FakeClock,
    config: QuarkWebDavConfig,
}

impl Fixture {
    fn new(prefix: &str, account: &str) -> Self {
        let config = QuarkWebDavConfig::new("http://127.0.0.1:5244", prefix, account).unwrap();
        let dav = FakeDav::new();
        dav.add_parents(config.test_prefix().as_str());
        let credentials = FakeCredentials::new("initial-token-secret", true);
        let clock = FakeClock::new(1_700_000_000);
        let provider = WebDavProvider::with_clock(
            config.clone(),
            dav.clone(),
            credentials.clone(),
            clock.clone(),
        );
        Self {
            provider,
            dav,
            credentials,
            clock,
            config,
        }
    }

    fn default_fixture() -> Self {
        Self::new("GameHubTests/t01", "account-1")
    }

    fn mounted_fixture(mount: &str) -> Self {
        let config = QuarkWebDavConfig::with_base_url(
            &format!("http://127.0.0.1:5244/{mount}"),
            "GameHubTests/t01",
            "account-1",
        )
        .unwrap();
        let dav = FakeDav::new();
        dav.set_mount_prefix(mount);
        dav.add_parents(config.test_prefix().as_str());
        let credentials = FakeCredentials::new("initial-token-secret", true);
        let clock = FakeClock::new(1_700_000_000);
        let provider = WebDavProvider::with_clock(
            config.clone(),
            dav.clone(),
            credentials.clone(),
            clock.clone(),
        );
        Self {
            provider,
            dav,
            credentials,
            clock,
            config,
        }
    }

    fn scoped(&self, relative: &str) -> ScopedPath {
        self.config.scope().resolve(relative).unwrap()
    }

    fn snapshot_paths(&self, layout: &SnapshotLayout) -> ScopedSnapshotPaths {
        self.config.scope().snapshot_paths(layout).unwrap()
    }
}

fn method_requests(dav: &FakeDav, method: HttpMethod) -> Vec<RecordedRequest> {
    dav.requests()
        .into_iter()
        .filter(|request| request.method == method)
        .collect()
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn entry_names(page: &ListPage) -> Vec<&str> {
    page.entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect()
}

#[test]
fn publish_snapshot_writes_fixed_archive_then_manifest_through_injected_transport() {
    let mut fixture = Fixture::default_fixture();
    let layout = SnapshotLayout::new("game-12", "snap-10").unwrap();
    let paths = fixture.snapshot_paths(&layout);
    let archive = b"PK\x03\x04-save-archive-bytes";
    let manifest = br#"{"schemaVersion":"1.0","snapshotId":"snap-10"}"#;

    let published = publish_snapshot(&mut fixture.provider, &paths, archive, manifest).unwrap();
    assert!(matches!(
        published.archive_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));
    assert!(matches!(
        published.manifest_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));

    let puts = method_requests(&fixture.dav, HttpMethod::Put);
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0].path, paths.archive().full_path().as_str());
    assert_eq!(puts[0].body, archive);
    assert_eq!(puts[1].path, paths.manifest().full_path().as_str());
    assert_eq!(puts[1].body, manifest);
    assert!(puts[0]
        .path
        .ends_with("/GameHub/v1/games/game-12/snapshots/snap-10/save.zip"));
    assert!(puts[1]
        .path
        .ends_with("/GameHub/v1/games/game-12/snapshots/snap-10/manifest.json"));
    for put in &puts {
        assert_eq!(header_value(&put.headers, "if-none-match"), Some("*"));
        assert!(put.authenticated);
        assert!(header_value(&put.headers, "authorization").is_none());
        assert!(header_value(&put.headers, "cookie").is_none());
        assert!(put.url.starts_with("http://127.0.0.1:5244/"));
    }

    let prefix_with_slash = format!("{}/", fixture.config.test_prefix().as_str());
    let mkcols = method_requests(&fixture.dav, HttpMethod::Mkcol);
    assert!(!mkcols.is_empty());
    for mkcol in &mkcols {
        assert!(mkcol.path.starts_with(&prefix_with_slash));
        assert_ne!(
            mkcol.path.as_str(),
            fixture.config.test_prefix().as_str(),
            "the user-confirmed test prefix itself is never created by the provider"
        );
    }
    assert_eq!(
        fixture
            .dav
            .file_body(paths.archive().full_path().as_str())
            .as_deref(),
        Some(&archive[..])
    );
    assert_eq!(
        fixture
            .dav
            .file_body(paths.manifest().full_path().as_str())
            .as_deref(),
        Some(&manifest[..])
    );
}

#[test]
fn lost_put_response_is_confirmed_by_full_readback_of_original_path_without_retry() {
    let mut fixture = Fixture::default_fixture();
    let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
    let paths = fixture.snapshot_paths(&layout);
    let archive = b"archive stored by fake server before losing the response";
    fixture.dav.set_drop_next_put_response(true);

    let outcome = fixture
        .provider
        .put(paths.archive(), archive, PutCondition::CreateOnly)
        .unwrap();
    let readback = match outcome {
        PutOutcome::ConfirmedAfterLostResponse { readback } => readback,
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert!(readback.verified);
    assert_eq!(readback.length, archive.len() as u64);
    assert_eq!(readback.sha256, Sha256Hex::from_bytes(archive));

    let requests = fixture.dav.requests();
    let puts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Put)
        .collect();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].path, paths.archive().full_path().as_str());
    let gets: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Get)
        .collect();
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].path, paths.archive().full_path().as_str());
    assert!(fixture.clock.sleeps().is_empty());
    assert_eq!(
        fixture
            .dav
            .file_body(paths.archive().full_path().as_str())
            .as_deref(),
        Some(&archive[..])
    );
}

#[test]
fn timed_out_write_without_visible_object_is_unknown_and_never_retried_or_renamed() {
    let mut fixture = Fixture::default_fixture();
    let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
    let paths = fixture.snapshot_paths(&layout);
    let archive_full = paths.archive().full_path().as_str().to_owned();
    fixture.dav.queue_transport_failure_for(
        HttpMethod::Put,
        &archive_full,
        TransportFailureKind::Timeout,
    );

    let error = fixture
        .provider
        .put(
            paths.archive(),
            b"write that the fake server never applied",
            PutCondition::CreateOnly,
        )
        .unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::UnknownOutcome);
    assert_eq!(error.code(), "WRITE_OUTCOME_UNKNOWN");
    assert!(!error.is_retryable());

    let requests = fixture.dav.requests();
    let puts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Put)
        .collect();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].path, archive_full);
    let gets: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Get)
        .collect();
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].path, archive_full);
    assert!(fixture.clock.sleeps().is_empty());
    assert!(fixture.dav.file_body(&archive_full).is_none());
}

#[test]
fn read_only_get_retries_at_most_two_times_and_tests_never_really_sleep() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let bytes = b"never delivered";
    fixture.dav.add_file(&full, bytes);
    for _ in 0..3 {
        fixture.dav.queue_transport_failure_for(
            HttpMethod::Get,
            &full,
            TransportFailureKind::Timeout,
        );
    }

    let error = fixture.provider.get(paths.archive()).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::Retryable);
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 3);
    assert_eq!(
        fixture.clock.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(3)]
    );
}

#[test]
fn read_recovers_after_two_transient_failures_using_injected_backoff() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let bytes = b"delivered after retries";
    fixture.dav.add_file(&full, bytes);
    fixture
        .dav
        .queue_transport_failure_for(HttpMethod::Get, &full, TransportFailureKind::Timeout);
    fixture.dav.queue_transport_failure_for(
        HttpMethod::Get,
        &full,
        TransportFailureKind::ResponseLost,
    );

    let object = fixture.provider.get(paths.archive()).unwrap();
    assert_eq!(object.body(), bytes);
    assert_eq!(object.version(), Some("fake-v1"));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 3);
    assert_eq!(
        fixture.clock.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(3)]
    );
    assert_eq!(
        object.etag(),
        Some(format!("\"{}\"", &sha256_hex(bytes)[..16])).as_deref()
    );
    assert!(header_value(
        &method_requests(&fixture.dav, HttpMethod::Get)[0].headers,
        "range"
    )
    .is_none());
}

#[test]
fn rate_limit_hint_is_obeyed_and_an_excessive_hint_is_returned_instead_of_sleeping() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let bytes = b"rate limited response then success";
    fixture.dav.add_file(&full, bytes);
    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        429,
        vec![("Retry-After".to_owned(), "5".to_owned())],
        b"server rate limit body".to_vec(),
    );

    let object = fixture.provider.get(paths.archive()).unwrap();
    assert_eq!(object.body(), bytes);
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 2);
    assert_eq!(fixture.clock.sleeps(), vec![Duration::from_secs(5)]);

    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        429,
        vec![("Retry-After".to_owned(), "120".to_owned())],
        b"server rate limit body".to_vec(),
    );
    let error = fixture.provider.get(paths.archive()).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::RateLimited);
    assert_eq!(error.retry_after(), Some(Duration::from_secs(120)));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 3);
    assert_eq!(fixture.clock.sleeps(), vec![Duration::from_secs(5)]);
    assert!(!format!("{error} {error:?}").contains("server rate limit body"));
}

#[test]
fn retry_after_http_date_is_resolved_against_the_injected_clock() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let bytes = b"served after the HTTP-date";
    fixture.dav.add_file(&full, bytes);
    let target = UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 4);
    let date = chrono::DateTime::<chrono::Utc>::from(target)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        503,
        vec![("Retry-After".to_owned(), date)],
        b"temporarily busy".to_vec(),
    );

    let object = fixture.provider.get(paths.archive()).unwrap();
    assert_eq!(object.body(), bytes);
    assert_eq!(fixture.clock.sleeps(), vec![Duration::from_secs(4)]);
}

#[test]
fn propfind_uses_the_same_read_only_retry_policy_and_retry_after_hint() {
    let mut fixture = Fixture::default_fixture();
    let path = fixture.scoped("GameHub/v1/games/game-1/snapshots/snap-1/save.zip");
    let full = path.full_path().as_str().to_owned();
    fixture.dav.add_file(&full, b"file metadata");
    fixture.dav.queue_http_for(
        HttpMethod::Propfind,
        &full,
        503,
        vec![("Retry-After".to_owned(), "2".to_owned())],
        b"busy".to_vec(),
    );

    let meta = fixture.provider.stat(&path).unwrap().unwrap();
    assert_eq!(meta.kind, RemoteKind::File);
    assert_eq!(meta.size, Some(13));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Propfind).len(), 2);
    assert_eq!(fixture.clock.sleeps(), vec![Duration::from_secs(2)]);
}

#[test]
fn unauthorized_maps_to_reauthorization_and_never_leaks_token_or_response_body() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let bytes = b"archive";
    fixture.dav.add_file(&full, bytes);
    let secret_marker = "super-secret-token-8f2c";
    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        401,
        vec![(
            "WWW-Authenticate".to_owned(),
            "Basic realm=\"secret-realm\"".to_owned(),
        )],
        format!("{secret_marker} {secret_marker}").into_bytes(),
    );

    let error = fixture.provider.get(paths.archive()).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::AuthRequired);
    assert!(error.requires_reauthorization());
    assert_eq!(error.code(), "AUTH_REQUIRED");
    assert_eq!(error.http_status(), Some(401));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 1);
    assert!(fixture.clock.sleeps().is_empty());
    assert_eq!(fixture.credentials.invalidations(), 1);
    assert!(!fixture.credentials.has_token());

    let rendered = format!("{error} {error:?} {error:#?}");
    for marker in [
        secret_marker,
        "secret-realm",
        "initial-token-secret",
        "Bearer",
    ] {
        assert!(!rendered.contains(marker), "leaked marker {marker:?}");
    }

    assert_eq!(fixture.provider.reauthorize().unwrap(), ());
    assert_eq!(fixture.credentials.reauth_calls(), 1);
    assert!(fixture.credentials.has_token());
    let object = fixture.provider.get(paths.archive()).unwrap();
    assert_eq!(object.body(), bytes);

    for request in fixture.dav.requests() {
        assert!(request.authenticated);
        assert!(header_value(&request.headers, "authorization").is_none());
        assert!(header_value(&request.headers, "cookie").is_none());
    }
}

#[test]
fn readback_mismatch_is_non_retryable_and_matching_metadata_etag_does_not_hide_it() {
    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&SnapshotLayout::new("game-1", "snap-1").unwrap());
    let full = paths.archive().full_path().as_str().to_owned();
    let original = b"archive content v1 good";
    fixture.dav.add_file(&full, original);

    let head = fixture.provider.head(paths.archive()).unwrap().unwrap();
    assert_eq!(head.length, Some(original.len() as u64));
    let etag = head.etag.clone().unwrap();
    let expected = ExpectedObject::from_bytes(original).with_etag(etag.clone());

    // A stat/cache-style check sees the old, matching ETag and length.
    let stat = fixture.provider.stat(paths.archive()).unwrap().unwrap();
    assert_eq!(stat.etag.as_deref(), Some(etag.as_str()));
    assert_eq!(stat.size, Some(original.len() as u64));

    let mut modified = original.to_vec();
    modified[0] ^= 0x01;
    assert_eq!(modified.len(), original.len());
    fixture.dav.replace_file_body_keeping_etag(&full, &modified);

    let error = fixture
        .provider
        .readback(paths.archive(), &expected)
        .unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::IntegrityMismatch);
    assert_eq!(error.code(), "READBACK_MISMATCH");
    assert!(!error.is_retryable());
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 1);
    assert!(fixture.clock.sleeps().is_empty());

    // Even after the failed full readback, stale metadata still reports the matching ETag.
    let stat = fixture.provider.stat(paths.archive()).unwrap().unwrap();
    assert_eq!(stat.etag.as_deref(), Some(etag.as_str()));
}

#[test]
fn list_children_paginates_sorted_direct_children_with_a_cursor() {
    let mut fixture = Fixture::default_fixture();
    let dir_relative = "GameHub/v1/games/game-1/snapshots";
    let directory = fixture.scoped(dir_relative);
    let dir_full = directory.full_path().as_str().to_owned();
    for (name, body) in [
        ("e.bin", b"e".as_slice()),
        ("a.bin", b"aa".as_slice()),
        ("d.bin", b"dddd".as_slice()),
        ("c.bin", b"ccc".as_slice()),
        ("b.bin", b"bb".as_slice()),
    ] {
        fixture.dav.add_file(&format!("{dir_full}/{name}"), body);
    }
    fixture.dav.add_collection(&format!("{dir_full}/sub"));

    let page1 = fixture
        .provider
        .list_children(&directory, ListChildrenRequest::first_page(2))
        .unwrap();
    assert_eq!(entry_names(&page1), vec!["a.bin", "b.bin"]);
    assert_eq!(page1.next_cursor.as_ref().unwrap().as_str(), "b.bin");
    assert_eq!(page1.entries[0].kind, RemoteKind::File);
    assert_eq!(page1.entries[0].size, Some(2));

    let page2 = fixture
        .provider
        .list_children(
            &directory,
            ListChildrenRequest {
                limit: 2,
                cursor: page1.next_cursor.clone(),
            },
        )
        .unwrap();
    assert_eq!(entry_names(&page2), vec!["c.bin", "d.bin"]);
    assert_eq!(page2.next_cursor.as_ref().unwrap().as_str(), "d.bin");

    let page3 = fixture
        .provider
        .list_children(
            &directory,
            ListChildrenRequest {
                limit: 2,
                cursor: page2.next_cursor.clone(),
            },
        )
        .unwrap();
    assert_eq!(entry_names(&page3), vec!["e.bin", "sub"]);
    assert!(page3.next_cursor.is_none());
    assert_eq!(page3.entries[1].kind, RemoteKind::Collection);
    assert_eq!(page3.entries[1].size, None);

    for entry in page1
        .entries
        .iter()
        .chain(page2.entries.iter())
        .chain(page3.entries.iter())
    {
        assert_eq!(entry.path.scope_root(), fixture.config.scope().root());
        assert!(entry.path.full_path().starts_with(directory.full_path()));
        assert_eq!(
            entry.path.full_path().as_str(),
            format!("{dir_full}/{}", entry.name)
        );
    }
    let list_requests = method_requests(&fixture.dav, HttpMethod::Propfind);
    assert_eq!(list_requests.len(), 3);
    for request in &list_requests {
        assert_eq!(header_value(&request.headers, "depth"), Some("1"));
    }

    let empty = fixture.scoped("GameHub/v1/games/game-1/snapshots/snap-empty");
    fixture.dav.add_parents(empty.full_path().as_str());
    let empty_page = fixture
        .provider
        .list_children(&empty, ListChildrenRequest::first_page(10))
        .unwrap();
    assert!(empty_page.entries.is_empty());
    assert!(empty_page.next_cursor.is_none());
}

#[test]
fn listing_rejects_hrefs_that_escape_the_directory_or_use_encoded_traversal() {
    let mut fixture = Fixture::default_fixture();
    let directory = fixture.scoped("GameHub/v1/games/game-1/snapshots");
    let dir_full = directory.full_path().as_str().to_owned();

    for bad_href in [
        "../other-account/secret",
        "%2e%2e/other-account/secret",
        "/outside/account/secret",
    ] {
        let xml = format!(
            concat!(
                r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">"#,
                r#"<D:response><D:href>/{self_href}/</D:href><D:propstat><D:prop>"#,
                r#"<D:resourcetype><D:collection/></D:resourcetype></D:prop>"#,
                r#"<D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#,
                r#"<D:response><D:href>{bad}</D:href><D:propstat><D:prop>"#,
                r#"<D:resourcetype/></D:prop><D:status>HTTP/1.1 200 OK</D:status>"#,
                r#"</D:propstat></D:response></D:multistatus>"#
            ),
            self_href = dir_full,
            bad = bad_href
        );
        fixture.dav.queue_http_for(
            HttpMethod::Propfind,
            &dir_full,
            207,
            vec![("Content-Type".to_owned(), "application/xml".to_owned())],
            xml.into_bytes(),
        );
        let error = fixture
            .provider
            .list_children(&directory, ListChildrenRequest::first_page(10))
            .unwrap_err();
        assert_eq!(error.kind(), StorageErrorKind::NonRetryable);
        assert_eq!(error.code(), "DAV_HREF_REJECTED");
        assert!(fixture.clock.sleeps().is_empty());
    }
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Propfind).len(), 3);
}

#[test]
fn head_reports_metadata_for_existing_file_and_none_for_missing() {
    let mut fixture = Fixture::default_fixture();
    let path = fixture.scoped("GameHub/v1/games/game-1/snapshots/snap-1/save.zip");
    let full = path.full_path().as_str().to_owned();
    fixture.dav.add_file(&full, b"head metadata body");

    let head = fixture.provider.head(&path).unwrap().unwrap();
    assert_eq!(head.length, Some(18));
    assert!(head.etag.is_some());
    assert_eq!(head.version.as_deref(), Some("fake-v1"));
    let missing = fixture.scoped("GameHub/v1/missing.bin");
    assert!(fixture.provider.head(&missing).unwrap().is_none());
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Head).len(), 2);
}

#[test]
fn path_resolved_for_another_account_is_rejected_before_transport() {
    let mut fixture = Fixture::default_fixture();
    let other =
        QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-2").unwrap();
    let foreign = other
        .scope()
        .resolve("GameHub/v1/games/game-1/snapshots/snap-1/save.zip")
        .unwrap();
    let error = fixture.provider.stat(&foreign).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::Forbidden);
    assert_eq!(error.code(), "PATH_OUT_OF_SCOPE");
    assert!(fixture.dav.requests().is_empty());
    assert_ne!(fixture.config.scope().root(), other.scope().root());
}

#[test]
fn publish_snapshot_recovers_identical_existing_archive_but_never_overwrites_different_content() {
    let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
    let archive = b"already present identical archive";
    let manifest = b"manifest";

    let mut fixture = Fixture::default_fixture();
    let paths = fixture.snapshot_paths(&layout);
    fixture
        .dav
        .add_file(paths.archive().full_path().as_str(), archive);
    let published = publish_snapshot(&mut fixture.provider, &paths, archive, manifest).unwrap();
    assert!(matches!(
        published.archive_outcome(),
        PutOutcome::AlreadyPresentVerified { .. }
    ));
    assert!(matches!(
        published.manifest_outcome(),
        PutOutcome::Acknowledged { .. }
    ));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Put).len(), 2);
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 1);
    assert_eq!(
        fixture
            .dav
            .file_body(paths.manifest().full_path().as_str())
            .as_deref(),
        Some(&manifest[..])
    );

    let mut second = Fixture::default_fixture();
    let paths2 = second.snapshot_paths(&layout);
    second.dav.add_file(
        paths2.archive().full_path().as_str(),
        b"different existing archive content",
    );
    let error = publish_snapshot(&mut second.provider, &paths2, archive, manifest).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::IntegrityMismatch);
    let puts = method_requests(&second.dav, HttpMethod::Put);
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].path, paths2.archive().full_path().as_str());
    assert!(second
        .dav
        .file_body(paths2.manifest().full_path().as_str())
        .is_none());
    assert_eq!(
        second
            .dav
            .file_body(paths2.archive().full_path().as_str())
            .unwrap(),
        b"different existing archive content".to_vec()
    );
}

#[test]
fn publish_continues_to_manifest_only_after_lost_archive_put_is_confirmed_on_the_original_path() {
    let mut fixture = Fixture::default_fixture();
    let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
    let paths = fixture.snapshot_paths(&layout);
    let archive = b"lost-response-but-applied archive bytes";
    let manifest = b"manifest-after-confirmation";
    fixture.dav.set_drop_next_put_response(true);

    let published = publish_snapshot(&mut fixture.provider, &paths, archive, manifest).unwrap();
    assert!(matches!(
        published.archive_outcome(),
        PutOutcome::ConfirmedAfterLostResponse { .. }
    ));
    assert!(matches!(
        published.manifest_outcome(),
        PutOutcome::Acknowledged { status: 201, .. }
    ));

    let requests = fixture.dav.requests();
    let puts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Put)
        .collect();
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0].path, paths.archive().full_path().as_str());
    assert_eq!(puts[1].path, paths.manifest().full_path().as_str());
    let gets: Vec<_> = requests
        .iter()
        .filter(|request| request.method == HttpMethod::Get)
        .collect();
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].path, paths.archive().full_path().as_str());

    let archive_put_position = requests
        .iter()
        .position(|request| {
            request.method == HttpMethod::Put
                && request.path == paths.archive().full_path().as_str()
        })
        .unwrap();
    let readback_position = requests
        .iter()
        .position(|request| request.method == HttpMethod::Get)
        .unwrap();
    let manifest_put_position = requests
        .iter()
        .position(|request| {
            request.method == HttpMethod::Put
                && request.path == paths.manifest().full_path().as_str()
        })
        .unwrap();
    assert!(archive_put_position < readback_position);
    assert!(readback_position < manifest_put_position);
}

#[test]
fn provider_capabilities_start_unknown_and_never_claim_resume_support() {
    let fixture = Fixture::default_fixture();
    let capabilities = fixture.provider.capabilities();
    assert_eq!(capabilities.upload, Capability::Unknown);
    assert_eq!(capabilities.multipart_upload, Capability::Unknown);
    assert_eq!(capabilities.resumable_upload, Capability::Unknown);
    assert_eq!(capabilities.resumable_download, Capability::Unknown);
    assert_eq!(capabilities.reauthorize, Capability::Unknown);
    assert!(!capabilities.upload.is_supported());
    assert!(!capabilities.multipart_upload.is_supported());
    assert!(!capabilities.resumable_upload.is_supported());
    assert!(!capabilities.resumable_download.is_supported());
    assert!(!capabilities.reauthorize.is_supported());
    assert_eq!(
        fixture.provider.identity().provider(),
        "quark-webdav-loopback"
    );
    assert_eq!(
        fixture.provider.identity().evidence(),
        IdentityEvidence::CallerDeclared
    );
}

#[test]
fn forbidden_and_quota_statuses_are_classified_without_retry_or_response_body_leak() {
    let mut fixture = Fixture::default_fixture();
    let path = fixture.scoped("GameHub/v1/games/game-1/snapshots/snap-1/save.zip");
    let full = path.full_path().as_str().to_owned();
    fixture.dav.add_file(&full, b"body");

    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        403,
        Vec::new(),
        b"secret response body for forbidden".to_vec(),
    );
    let error = fixture.provider.get(&path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::Forbidden);
    assert_eq!(error.http_status(), Some(403));
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 1);
    assert!(fixture.clock.sleeps().is_empty());
    assert!(!format!("{error} {error:?}").contains("secret response body"));

    fixture.dav.queue_http_for(
        HttpMethod::Get,
        &full,
        507,
        Vec::new(),
        b"secret quota response body".to_vec(),
    );
    let error = fixture.provider.get(&path).unwrap_err();
    assert_eq!(error.kind(), StorageErrorKind::QuotaExceeded);
    assert_eq!(error.code(), "QUOTA_EXCEEDED");
    assert_eq!(method_requests(&fixture.dav, HttpMethod::Get).len(), 2);
    assert!(fixture.clock.sleeps().is_empty());
    assert!(!format!("{error} {error:?}").contains("secret quota response body"));
}
