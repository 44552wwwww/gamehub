use crate::storage::config::{CloudPath, SafeSegment, ScopedPath};
use crate::storage::error::{StorageError, StorageResult};
use crate::storage::provider::{
    PutCondition, PutOutcome, StorageProvider, StreamingStorageProvider,
};
use crate::storage::readback::ExpectedObject;
use std::io::Read;

pub const CLOUD_LAYOUT_ROOT: &str = "GameHub";
pub const CLOUD_LAYOUT_VERSION: &str = "v1";
pub const SNAPSHOT_ARCHIVE_FILE: &str = "save.zip";
pub const SNAPSHOT_MANIFEST_FILE: &str = "manifest.json";

/// 不透明 ID 仍然只能由安全路径段组成。用于拒绝路径符号、空值、`..`、编码和 Unicode。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SafeId(String);

impl SafeId {
    pub fn parse(value: &str) -> StorageResult<Self> {
        Self::parse_with(
            value,
            "INVALID_SAFE_ID",
            "标识只能包含 ASCII 字母数字和 - _ . ~，不能是 .、..、空值或含路径符号",
        )
    }

    fn parse_with(value: &str, code: &'static str, message: &'static str) -> StorageResult<Self> {
        let segment = SafeSegment::parse_with(value, code, message)?;
        Ok(Self(segment.as_str().to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SafeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SafeId({:?})", self.0)
    }
}

impl std::fmt::Display for SafeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 固定云端布局（相对于账号根的路径）：
/// `GameHub/v1/games/{gameId}/snapshots/{snapshotId}/save.zip`
/// 与同目录 `manifest.json`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotLayout {
    game_id: SafeId,
    snapshot_id: SafeId,
}

impl SnapshotLayout {
    pub fn new(game_id: &str, snapshot_id: &str) -> StorageResult<Self> {
        let game_id = SafeId::parse_with(
            game_id,
            "INVALID_GAME_ID",
            "gameId 只能包含 ASCII 字母数字和 - _ . ~，不能是 .、..、空值或路径符号",
        )?;
        let snapshot_id = SafeId::parse_with(
            snapshot_id,
            "INVALID_SNAPSHOT_ID",
            "snapshotId 只能包含 ASCII 字母数字和 - _ . ~，不能是 .、..、空值或路径符号",
        )?;
        Ok(Self {
            game_id,
            snapshot_id,
        })
    }

    pub fn game_id(&self) -> &str {
        self.game_id.as_str()
    }

    pub fn snapshot_id(&self) -> &str {
        self.snapshot_id.as_str()
    }

    pub fn archive_relative(&self) -> CloudPath {
        CloudPath::parse(&format!(
            "{CLOUD_LAYOUT_ROOT}/{CLOUD_LAYOUT_VERSION}/games/{}/snapshots/{}/{}",
            self.game_id, self.snapshot_id, SNAPSHOT_ARCHIVE_FILE
        ))
        .expect("validated IDs always form a canonical snapshot archive path")
    }

    pub fn manifest_relative(&self) -> CloudPath {
        CloudPath::parse(&format!(
            "{CLOUD_LAYOUT_ROOT}/{CLOUD_LAYOUT_VERSION}/games/{}/snapshots/{}/{}",
            self.game_id, self.snapshot_id, SNAPSHOT_MANIFEST_FILE
        ))
        .expect("validated IDs always form a canonical snapshot manifest path")
    }

    pub fn relative_paths(&self) -> (CloudPath, CloudPath) {
        (self.archive_relative(), self.manifest_relative())
    }
}

/// 已解析到账号根下的固定快照路径。只能通过 `WebDavScope::snapshot_paths` 构造。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedSnapshotPaths {
    archive: ScopedPath,
    manifest: ScopedPath,
}

impl ScopedSnapshotPaths {
    pub(crate) fn new(archive: ScopedPath, manifest: ScopedPath) -> Self {
        Self { archive, manifest }
    }

    pub fn archive(&self) -> &ScopedPath {
        &self.archive
    }

    pub fn manifest(&self) -> &ScopedPath {
        &self.manifest
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedSnapshot {
    archive: PutOutcome,
    manifest: PutOutcome,
}

impl PublishedSnapshot {
    /// Construct from explicit per-object outcomes after a caller performed the same
    /// create-only archive-then-manifest publish sequence with reconciliation.
    pub fn from_outcomes(archive: PutOutcome, manifest: PutOutcome) -> Self {
        Self { archive, manifest }
    }

    pub fn archive_outcome(&self) -> &PutOutcome {
        &self.archive
    }

    pub fn manifest_outcome(&self) -> &PutOutcome {
        &self.manifest
    }
}

/// 先把存档包写到固定路径，成功提交后再写清单。
///
/// 这是缓冲接口（`archive` 已在内存中），只适用于小对象；2 GiB 存档包必须使用
/// [`publish_snapshot_streaming`]。
///
/// - 任一步失败都会立即停止；数据包失败时不会尝试清单。
/// - `Acknowledged` 只表示服务端确认提交，不代替独立回读校验。
/// - 如果数据包/清单已存在且 `CreateOnly` 返回前置条件失败，则对原路径做完整
///   回读；内容一致才继续（跨重启的幂等续跑），不一致则以 `IntegrityMismatch`
///   失败，绝不覆盖或换名。
pub fn publish_snapshot<P: StorageProvider + ?Sized>(
    provider: &mut P,
    paths: &ScopedSnapshotPaths,
    archive: &[u8],
    manifest: &[u8],
) -> StorageResult<PublishedSnapshot> {
    if archive.is_empty() {
        return Err(StorageError::non_retryable(
            "EMPTY_SNAPSHOT_ARCHIVE",
            "空存档不会被上传",
        ));
    }
    if manifest.is_empty() {
        return Err(StorageError::non_retryable(
            "EMPTY_SNAPSHOT_MANIFEST",
            "快照清单不能为空",
        ));
    }

    let archive_outcome = put_create_only_or_verify_existing(provider, paths.archive(), archive)?;
    let manifest_outcome =
        put_create_only_or_verify_existing(provider, paths.manifest(), manifest)?;
    Ok(PublishedSnapshot {
        archive: archive_outcome,
        manifest: manifest_outcome,
    })
}

/// 流式发布快照：数据包从 `archive` 逐块上传，不把整个数据包读入内存；清单按
/// 规范的上限（单清单 ≤16 MiB）保持有界缓冲上传。
///
/// `archive_expected` 必须是调用方事先计算并冻结的数据包长度与 SHA-256。它同时
/// 用作流式 PUT 的 Content-Length、上传后对实际读取字节的核对、写响应丢失时对
/// 原路径的流式回读核对，以及 412“已存在”时判断能否幂等续跑。
///
/// 顺序与 [`publish_snapshot`] 相同：先数据包，成功提交后才写清单；任一步失败
/// 立即停止。已经存在且完整回读内容一致才返回 `AlreadyPresentVerified`，否则
/// 以完整性错误失败，绝不覆盖或换名。
pub fn publish_snapshot_streaming<P, R>(
    provider: &mut P,
    paths: &ScopedSnapshotPaths,
    archive: R,
    archive_expected: &ExpectedObject,
    manifest: &[u8],
) -> StorageResult<PublishedSnapshot>
where
    P: StreamingStorageProvider + ?Sized,
    R: Read + Send + 'static,
{
    if archive_expected.length == 0 {
        return Err(StorageError::non_retryable(
            "EMPTY_SNAPSHOT_ARCHIVE",
            "空存档不会被上传",
        ));
    }
    if manifest.is_empty() {
        return Err(StorageError::non_retryable(
            "EMPTY_SNAPSHOT_MANIFEST",
            "快照清单不能为空",
        ));
    }

    let archive_outcome = match provider.put_streaming(
        paths.archive(),
        Box::new(archive),
        archive_expected,
        PutCondition::CreateOnly,
    ) {
        Ok(outcome) => outcome,
        Err(error) if error.code() == "PUT_PRECONDITION_FAILED" => {
            // 原路径已存在：对原路径做完整流式回读，内容相同才可越过该步；不重发 PUT。
            let readback = provider.readback_streaming(paths.archive(), archive_expected, None)?;
            PutOutcome::AlreadyPresentVerified { readback }
        }
        Err(error) => return Err(error),
    };
    let manifest_outcome =
        put_create_only_or_verify_existing(provider, paths.manifest(), manifest)?;
    Ok(PublishedSnapshot {
        archive: archive_outcome,
        manifest: manifest_outcome,
    })
}

fn put_create_only_or_verify_existing<P: StorageProvider + ?Sized>(
    provider: &mut P,
    path: &ScopedPath,
    data: &[u8],
) -> StorageResult<PutOutcome> {
    match provider.put(path, data, PutCondition::CreateOnly) {
        Ok(outcome) => Ok(outcome),
        Err(error) if error.code() == "PUT_PRECONDITION_FAILED" => {
            // 原路径已存在：完整回读原路径，内容相同才可越过该步；不发送第二次 PUT。
            let expected = ExpectedObject::from_bytes(data);
            let readback = provider.readback(path, &expected)?;
            Ok(PutOutcome::AlreadyPresentVerified { readback })
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::config::QuarkWebDavConfig;
    use crate::storage::provider::{
        Capability, DownloadedObject, ListChildrenRequest, ListPage, ObjectMeta,
        StorageCapabilities, StorageIdentity,
    };
    use crate::storage::readback::{ReadbackVersion, VerifiedReadback};

    #[test]
    fn fixed_layout_paths_are_exact_and_ids_are_safe_segments() {
        let layout = SnapshotLayout::new("game-12", "snap-10").unwrap();
        assert_eq!(
            layout.archive_relative().as_str(),
            "GameHub/v1/games/game-12/snapshots/snap-10/save.zip"
        );
        assert_eq!(
            layout.manifest_relative().as_str(),
            "GameHub/v1/games/game-12/snapshots/snap-10/manifest.json"
        );
        assert_eq!(layout.game_id(), "game-12");
        assert_eq!(layout.snapshot_id(), "snap-10");

        for bad in [
            "",
            ".",
            "..",
            "../other",
            "a/b",
            "a\\b",
            "a%2fb",
            "a%2e%2eb",
            "a b",
            "a:b",
            "a?b",
            "a#b",
            "a\u{0000}b",
            "游戏",
            ".hidden",
            "trailing.",
        ] {
            assert_eq!(
                SnapshotLayout::new(bad, "snap-1").unwrap_err().code(),
                "INVALID_GAME_ID",
                "gameId must reject {bad:?}"
            );
            assert_eq!(
                SnapshotLayout::new("game-1", bad).unwrap_err().code(),
                "INVALID_SNAPSHOT_ID",
                "snapshotId must reject {bad:?}"
            );
        }
        assert!(SnapshotLayout::new("game.v1~x_y-z", "snap.1").is_ok());
    }

    struct RecordingProvider {
        identity: StorageIdentity,
        capabilities: StorageCapabilities,
        log: Vec<(String, Vec<u8>)>,
        fail_first_put: Option<StorageError>,
        existing_archive: Option<Vec<u8>>,
    }

    impl RecordingProvider {
        fn new(config: &QuarkWebDavConfig) -> Self {
            Self {
                identity: config.identity().clone(),
                capabilities: StorageCapabilities::default(),
                log: Vec::new(),
                fail_first_put: None,
                existing_archive: None,
            }
        }
    }

    impl StorageProvider for RecordingProvider {
        fn identity(&self) -> &StorageIdentity {
            &self.identity
        }

        fn capabilities(&self) -> &StorageCapabilities {
            &self.capabilities
        }

        fn list_children(
            &mut self,
            _directory: &ScopedPath,
            _request: ListChildrenRequest,
        ) -> StorageResult<ListPage> {
            Err(StorageError::non_retryable("UNIMPLEMENTED", "not used"))
        }

        fn put(
            &mut self,
            path: &ScopedPath,
            data: &[u8],
            condition: PutCondition,
        ) -> StorageResult<PutOutcome> {
            assert_eq!(condition, PutCondition::CreateOnly);
            let full = path.full_path().as_str().to_owned();
            if let Some(error) = self.fail_first_put.take() {
                self.log.push((full, Vec::new()));
                return Err(error);
            }
            if full.ends_with(SNAPSHOT_ARCHIVE_FILE) {
                if let Some(existing) = &self.existing_archive {
                    self.log.push((full, Vec::new()));
                    if existing.as_slice() != data {
                        return Err(StorageError::non_retryable(
                            "PUT_PRECONDITION_FAILED",
                            "existing object differs",
                        ));
                    }
                    return Err(StorageError::non_retryable(
                        "PUT_PRECONDITION_FAILED",
                        "existing object",
                    ));
                }
            }
            self.log.push((full, data.to_vec()));
            Ok(PutOutcome::Acknowledged {
                status: 201,
                etag: None,
            })
        }

        fn get(&mut self, _path: &ScopedPath) -> StorageResult<DownloadedObject> {
            Err(StorageError::non_retryable("UNIMPLEMENTED", "not used"))
        }

        fn stat(&mut self, _path: &ScopedPath) -> StorageResult<Option<ObjectMeta>> {
            Err(StorageError::non_retryable("UNIMPLEMENTED", "not used"))
        }

        fn readback(
            &mut self,
            path: &ScopedPath,
            expected: &ExpectedObject,
        ) -> StorageResult<VerifiedReadback> {
            let existing = self.existing_archive.as_ref().ok_or_else(|| {
                StorageError::non_retryable("UNEXPECTED_READBACK", "no existing archive")
            })?;
            assert_eq!(expected.length, existing.len() as u64);
            let observed = ExpectedObject::from_bytes(existing);
            if observed.length != expected.length || observed.sha256 != expected.sha256 {
                return Err(StorageError::integrity(
                    "READBACK_MISMATCH",
                    "readback mismatch",
                ));
            }
            self.log
                .push((path.full_path().as_str().to_owned(), Vec::new()));
            Ok(VerifiedReadback {
                verified: true,
                length: observed.length,
                sha256: observed.sha256.clone(),
                etag: observed.etag.clone(),
                version: None,
            })
        }

        fn reauthorize(&mut self) -> StorageResult<()> {
            Ok(())
        }
    }

    #[test]
    fn publish_snapshot_writes_archive_strictly_before_manifest() {
        let config =
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-1")
                .unwrap();
        let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
        let paths = config.scope().snapshot_paths(&layout).unwrap();
        let mut provider = RecordingProvider::new(&config);
        let archive = b"PK\x03\x04archive-bytes";
        let manifest = br#"{"schemaVersion":"1.0"}"#;

        let published = publish_snapshot(&mut provider, &paths, archive, manifest).unwrap();
        assert!(matches!(
            published.archive_outcome(),
            PutOutcome::Acknowledged { status: 201, .. }
        ));
        assert!(matches!(
            published.manifest_outcome(),
            PutOutcome::Acknowledged { status: 201, .. }
        ));
        assert_eq!(provider.log.len(), 2);
        assert_eq!(provider.log[0].0, paths.archive().full_path().as_str());
        assert_eq!(provider.log[0].1, archive);
        assert_eq!(provider.log[1].0, paths.manifest().full_path().as_str());
        assert_eq!(provider.log[1].1, manifest);
        assert!(provider.log[0].0.ends_with("/snapshots/snap-1/save.zip"));
        assert!(provider.log[1]
            .0
            .ends_with("/snapshots/snap-1/manifest.json"));
    }

    #[test]
    fn publish_snapshot_does_not_touch_manifest_when_archive_fails() {
        let config =
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-1")
                .unwrap();
        let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
        let paths = config.scope().snapshot_paths(&layout).unwrap();
        let mut provider = RecordingProvider::new(&config);
        provider.fail_first_put = Some(StorageError::unknown_outcome(
            "WRITE_OUTCOME_UNKNOWN",
            "write response lost",
        ));

        let error = publish_snapshot(&mut provider, &paths, b"archive", b"manifest").unwrap_err();
        assert_eq!(
            error.kind(),
            crate::storage::StorageErrorKind::UnknownOutcome
        );
        assert_eq!(provider.log.len(), 1);
        assert!(provider.log[0].0.ends_with("save.zip"));
    }

    #[test]
    fn publish_snapshot_may_resume_only_when_existing_archive_reads_back_identical() {
        let config =
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-1")
                .unwrap();
        let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
        let paths = config.scope().snapshot_paths(&layout).unwrap();
        let archive = b"existing identical archive";

        let mut same = RecordingProvider::new(&config);
        same.existing_archive = Some(archive.to_vec());
        let published = publish_snapshot(&mut same, &paths, archive, b"manifest").unwrap();
        assert!(matches!(
            published.archive_outcome(),
            PutOutcome::AlreadyPresentVerified { .. }
        ));
        assert_eq!(same.log.len(), 3); // archive PUT (fails), archive GET, manifest PUT
        assert!(same.log[1].0.ends_with("save.zip"));
        assert!(same.log[2].0.ends_with("manifest.json"));

        let mut different = RecordingProvider::new(&config);
        different.existing_archive = Some(b"different existing archive".to_vec());
        let error = publish_snapshot(&mut different, &paths, archive, b"manifest").unwrap_err();
        assert_eq!(
            error.kind(),
            crate::storage::StorageErrorKind::IntegrityMismatch
        );
        assert_eq!(different.log.len(), 1); // archive PUT only; failed readback and no manifest write
        assert!(different.log[0].0.ends_with("save.zip"));
    }

    #[test]
    fn publish_snapshot_rejects_empty_archive_or_manifest() {
        let config =
            QuarkWebDavConfig::new("http://127.0.0.1:5244", "GameHubTests/t01", "account-1")
                .unwrap();
        let layout = SnapshotLayout::new("game-1", "snap-1").unwrap();
        let paths = config.scope().snapshot_paths(&layout).unwrap();
        let mut provider = RecordingProvider::new(&config);
        assert_eq!(
            publish_snapshot(&mut provider, &paths, b"", b"manifest")
                .unwrap_err()
                .code(),
            "EMPTY_SNAPSHOT_ARCHIVE"
        );
        assert_eq!(
            publish_snapshot(&mut provider, &paths, b"archive", b"")
                .unwrap_err()
                .code(),
            "EMPTY_SNAPSHOT_MANIFEST"
        );
        assert!(provider.log.is_empty());
    }

    #[test]
    fn capability_defaults_never_claim_resume_support() {
        let capabilities = StorageCapabilities::default();
        assert_eq!(capabilities.upload, Capability::Unknown);
        assert_eq!(capabilities.multipart_upload, Capability::Unknown);
        assert_eq!(capabilities.resumable_upload, Capability::Unknown);
        assert_eq!(capabilities.resumable_download, Capability::Unknown);
        assert_eq!(capabilities.reauthorize, Capability::Unknown);
        assert!(!capabilities.upload.is_supported());
        assert!(!capabilities.resumable_upload.is_supported());
        assert!(!capabilities.resumable_download.is_supported());
        assert!(!capabilities.reauthorize.is_supported());
        // 只用于确认辅助类型不会把未验证状态升级成支持。
        assert!(!Capability::Unverified.is_supported());
    }

    #[allow(dead_code)]
    fn _unused_import_anchor(_: ReadbackVersion) {}
}
