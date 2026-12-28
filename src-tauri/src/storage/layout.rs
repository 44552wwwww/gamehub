use crate::storage::config::{CloudPath, SafeSegment, ScopedPath, MAX_READABLE_SEGMENT_BYTES};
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
/// 新上传的可读游戏目录里，游戏名与稳定 gameId、备份时间与稳定 snapshotId 的分隔符。
pub const READABLE_DIRECTORY_SEPARATOR: &str = "__";
/// 游戏名为空或只剩非法字符时使用的可读回退名。
pub const DEFAULT_SNAPSHOT_GAME_NAME: &str = "未命名游戏";
/// 生成目录时游戏名最多保留的 Unicode 字符数（按字符而非字节截断）。
pub const MAX_SNAPSHOT_GAME_NAME_CHARS: usize = 48;
/// 读回时间目录时使用的墙钟格式（保留 createdAt 原始时区偏移下的墙钟时间）。
pub const SNAPSHOT_TIME_DIRECTORY_FORMAT: &str = "%Y-%m-%d_%H-%M-%S";

fn is_forbidden_directory_char(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '%' | '#'
        )
        // 双向文本控制符与零宽方向标记会伪造显示名称，直接替换。
        || matches!(
            character,
            '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
        // 只允许普通空格作为空白；其它 Unicode 空白替换掉，避免首尾空白歧义。
        || (character.is_whitespace() && character != ' ')
}

/// 把清单里的 `gameName` 变成可安全放进云端目录名的可读前缀：
/// `/ \ : * ? " < > | % #`、控制字符等替换为 `_`；去掉首尾空白与点；折叠 `..`；
/// 按 Unicode 字符数截断（不按字节，避免截断成半个字符）；保留中文/emoji/普通空格；
/// 结果为空或只剩 `_` 时回退到 [`DEFAULT_SNAPSHOT_GAME_NAME`]。
pub fn sanitize_snapshot_game_name(game_name: &str) -> String {
    let trimmed =
        game_name.trim_matches(|character: char| character.is_whitespace() || character == '.');
    let replaced: String = trimmed
        .chars()
        .map(|character| {
            if is_forbidden_directory_char(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let cleaned = replaced.trim_matches(|character: char| character == ' ' || character == '.');
    // 避免目录段里出现 `..`（与首尾点一起保证不会形成穿越或别名）。
    if cleaned.contains("..") {
        let mut collapsed = cleaned.to_owned();
        while collapsed.contains("..") {
            collapsed = collapsed.replace("..", "_");
        }
        let truncated: String = collapsed
            .chars()
            .take(MAX_SNAPSHOT_GAME_NAME_CHARS)
            .collect();
        return finish_sanitized_game_name(&truncated);
    }
    let truncated: String = cleaned.chars().take(MAX_SNAPSHOT_GAME_NAME_CHARS).collect();
    finish_sanitized_game_name(&truncated)
}

fn finish_sanitized_game_name(candidate: &str) -> String {
    let trimmed = candidate.trim_matches(|character: char| character == ' ' || character == '.');
    if trimmed.is_empty()
        || trimmed
            .chars()
            .all(|character| character == '_' || matches!(character, '.' | ' '))
    {
        DEFAULT_SNAPSHOT_GAME_NAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 从 `manifest.createdAt`（RFC 3339，保留其原始时区偏移）的墙钟时间生成
/// `YYYY-MM-DD_HH-mm-ss`。同一 createdAt 永远得到同一目录时间，不读取本机时钟。
pub fn snapshot_wall_clock_timestamp(created_at: &str) -> StorageResult<String> {
    let parsed = chrono::DateTime::parse_from_rfc3339(created_at).map_err(|_| {
        StorageError::non_retryable(
            "INVALID_SNAPSHOT_TIME",
            "createdAt 必须是带时区偏移的 RFC 3339 时间，才能生成确定性的可读备份目录",
        )
    })?;
    Ok(parsed.format(SNAPSHOT_TIME_DIRECTORY_FORMAT).to_string())
}

/// 由本引擎生成的可读目录段（或合法的旧版 ASCII 安全 ID）的严格形状：
/// 非空、长度有界、首尾不是空白/点、不含 Windows 非法字符、控制字符或分隔符。
/// 用于发现阶段：形状不合法的目录直接跳过并给出 warning，绝不访问其内容。
pub fn is_readable_snapshot_directory_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_READABLE_SEGMENT_BYTES {
        return false;
    }
    if value == "." || value == ".." {
        return false;
    }
    if value.trim() != value || value.starts_with('.') || value.ends_with('.') {
        return false;
    }
    !value.chars().any(is_forbidden_directory_char)
}

/// 目录名是否代表给定的稳定 ID：旧格式为 `{stableId}`，新格式为
/// `{任意可读前缀}__{stableId}`（`__` 取最后一个作为分隔；manifest 字段才是
/// 最终依据，调用方必须再用 manifest.gameId/snapshotId 验证）。
pub fn snapshot_directory_matches_id(directory_name: &str, stable_id: &str) -> bool {
    if directory_name == stable_id {
        return true;
    }
    directory_name
        .strip_suffix(stable_id)
        .map(|prefix| {
            prefix.len() > READABLE_DIRECTORY_SEPARATOR.len()
                && prefix.ends_with(READABLE_DIRECTORY_SEPARATOR)
        })
        .unwrap_or(false)
}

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

/// 云端快照布局（相对于账号根的路径）。两种目录形态并存：
///
/// - 旧版固定布局：`GameHub/v1/games/{gameId}/snapshots/{snapshotId}/save.zip`
///   与同目录 `manifest.json`（[`SnapshotLayout::new`]，继续用于旧目录读写/测试）。
/// - 新版可读布局：`GameHub/v1/games/{可读游戏名}__{gameId}/snapshots/`
///   `{YYYY-MM-DD_HH-mm-ss}__{snapshotId}/save.zip` 与同目录 `manifest.json`
///   （[`SnapshotLayout::readable`]，上传始终使用）。游戏改名不迁移旧目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotLayout {
    game_id: SafeId,
    snapshot_id: SafeId,
    game_directory: String,
    snapshot_directory: String,
}

/// Only new, source-qualified IDs use a readable physical cloud object name.
/// The package format, local cache and all older directories still use save.zip.
pub(crate) fn cloud_archive_file(game_directory: &str, snapshot_directory: &str) -> String {
    let legacy = || SNAPSHOT_ARCHIVE_FILE.to_owned();
    let Some((timestamp, id)) = snapshot_directory.split_once("__") else {
        return legacy();
    };
    let Some((name, _)) = game_directory.rsplit_once("__") else {
        return legacy();
    };
    let (source, uuid) = if let Some(id) = id.strip_prefix("snap-auto-") {
        ("自动", id)
    } else if let Some(id) = id.strip_prefix("snap-manual-") {
        ("手动", id)
    } else {
        return legacy();
    };
    if uuid::Uuid::parse_str(uuid).is_err() {
        return legacy();
    }
    let Ok(at) = chrono::NaiveDateTime::parse_from_str(timestamp, SNAPSHOT_TIME_DIRECTORY_FORMAT)
    else {
        return legacy();
    };
    format!(
        "{}_{}_{source}.zip",
        sanitize_snapshot_game_name(name),
        at.format("%Y%m%d_%H%M%S")
    )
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
        let game_directory = game_id.as_str().to_owned();
        let snapshot_directory = snapshot_id.as_str().to_owned();
        Ok(Self {
            game_id,
            snapshot_id,
            game_directory,
            snapshot_directory,
        })
    }

    /// 新上传的可读布局：目录名包含游戏名、稳定 gameId、`createdAt` 墙钟时间与
    /// 稳定 snapshotId。清单字段与 schema 不变；同一 createdAt 产生完全相同的路径。
    pub fn readable(
        game_id: &str,
        snapshot_id: &str,
        game_name: &str,
        created_at: &str,
    ) -> StorageResult<Self> {
        let legacy = Self::new(game_id, snapshot_id)?;
        let timestamp = snapshot_wall_clock_timestamp(created_at)?;
        let game_directory = format!(
            "{}{}{}",
            sanitize_snapshot_game_name(game_name),
            READABLE_DIRECTORY_SEPARATOR,
            legacy.game_id
        );
        let snapshot_directory = format!(
            "{timestamp}{READABLE_DIRECTORY_SEPARATOR}{}",
            legacy.snapshot_id
        );
        debug_assert!(is_readable_snapshot_directory_name(&game_directory));
        debug_assert!(is_readable_snapshot_directory_name(&snapshot_directory));
        Ok(Self {
            game_directory,
            snapshot_directory,
            ..legacy
        })
    }

    /// 由已发现的（旧版或可读版）目录名构造读取用布局。要求目录段形状合法，
    /// 且分别以稳定 ID 结尾（旧版则完全相等）；manifest 里的 gameId/snapshotId
    /// 仍由调用方另行核对。
    pub fn from_directories(
        game_id: &str,
        snapshot_id: &str,
        game_directory: &str,
        snapshot_directory: &str,
    ) -> StorageResult<Self> {
        let legacy = Self::new(game_id, snapshot_id)?;
        if !is_readable_snapshot_directory_name(game_directory)
            || !is_readable_snapshot_directory_name(snapshot_directory)
            || !snapshot_directory_matches_id(game_directory, legacy.game_id())
            || !snapshot_directory_matches_id(snapshot_directory, legacy.snapshot_id())
        {
            return Err(StorageError::non_retryable(
                "INVALID_SNAPSHOT_DIRECTORY",
                "快照目录名不是旧版稳定 ID 或安全的可读“名称__稳定ID”目录",
            ));
        }
        Ok(Self {
            game_id: legacy.game_id,
            snapshot_id: legacy.snapshot_id,
            game_directory: game_directory.to_owned(),
            snapshot_directory: snapshot_directory.to_owned(),
        })
    }

    pub fn game_id(&self) -> &str {
        self.game_id.as_str()
    }

    pub fn snapshot_id(&self) -> &str {
        self.snapshot_id.as_str()
    }

    pub fn game_directory(&self) -> &str {
        &self.game_directory
    }

    pub fn snapshot_directory(&self) -> &str {
        &self.snapshot_directory
    }

    /// 该布局是否仍为旧版固定目录（`games/{gameId}/snapshots/{snapshotId}`）。
    pub fn is_legacy(&self) -> bool {
        self.game_directory == self.game_id.as_str()
            && self.snapshot_directory == self.snapshot_id.as_str()
    }

    /// 快照目录：`GameHub/v1/games/{gameDirectory}/snapshots/{snapshotDirectory}`。
    pub fn directory_relative(&self) -> CloudPath {
        CloudPath::parse_readable(&format!(
            "{CLOUD_LAYOUT_ROOT}/{CLOUD_LAYOUT_VERSION}/games/{}/snapshots/{}",
            self.game_directory, self.snapshot_directory
        ))
        .expect("validated directory names always form a canonical snapshot directory path")
    }

    pub fn archive_relative(&self) -> CloudPath {
        CloudPath::parse_readable(&format!(
            "{}/{}",
            self.directory_relative().as_str(),
            cloud_archive_file(self.game_directory(), self.snapshot_directory())
        ))
        .expect("validated IDs always form a canonical snapshot archive path")
    }

    pub fn manifest_relative(&self) -> CloudPath {
        CloudPath::parse_readable(&format!(
            "{}/{}",
            self.directory_relative().as_str(),
            SNAPSHOT_MANIFEST_FILE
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

    #[test]
    fn readable_layout_uses_wall_clock_created_at_and_stable_ids() {
        let layout = SnapshotLayout::readable(
            "game.v1~x_y-z",
            "snap.1",
            "王国之泪",
            "2026-12-25T21:30:00+08:00",
        )
        .unwrap();
        assert_eq!(layout.game_directory(), "王国之泪__game.v1~x_y-z");
        assert_eq!(layout.snapshot_directory(), "2026-12-25_21-30-00__snap.1");
        assert_eq!(
            layout.directory_relative().as_str(),
            "GameHub/v1/games/王国之泪__game.v1~x_y-z/snapshots/2026-12-25_21-30-00__snap.1"
        );
        assert_eq!(
            layout.archive_relative().as_str(),
            "GameHub/v1/games/王国之泪__game.v1~x_y-z/snapshots/2026-12-25_21-30-00__snap.1/save.zip"
        );
        assert_eq!(
            layout.manifest_relative().as_str(),
            "GameHub/v1/games/王国之泪__game.v1~x_y-z/snapshots/2026-12-25_21-30-00__snap.1/manifest.json"
        );
        assert_eq!(layout.game_id(), "game.v1~x_y-z");
        assert_eq!(layout.snapshot_id(), "snap.1");
        assert!(!layout.is_legacy());

        // Same manifest fields always produce the same directory (no local clock read).
        let again = SnapshotLayout::readable(
            "game.v1~x_y-z",
            "snap.1",
            "王国之泪",
            "2026-12-25T21:30:00+08:00",
        )
        .unwrap();
        assert_eq!(layout, again);

        // Wall clock keeps the original offset: 13:30Z is 13-30, 21:30-05:00 is 21-30.
        assert!(
            SnapshotLayout::readable("g", "s", "名", "2026-12-25T13:30:00Z")
                .unwrap()
                .snapshot_directory()
                .starts_with("2026-12-25_13-30-00__")
        );
        assert!(
            SnapshotLayout::readable("g", "s", "名", "2026-12-25T21:30:00-05:00")
                .unwrap()
                .snapshot_directory()
                .starts_with("2026-12-25_21-30-00__")
        );
        assert_eq!(
            snapshot_wall_clock_timestamp("not-a-time")
                .unwrap_err()
                .code(),
            "INVALID_SNAPSHOT_TIME"
        );

        // Legacy constructor/layout is unchanged.
        let legacy = SnapshotLayout::new("game-12", "snap-10").unwrap();
        assert!(legacy.is_legacy());
        assert_eq!(legacy.game_directory(), "game-12");
        assert_eq!(legacy.snapshot_directory(), "snap-10");
        assert_eq!(
            legacy.archive_relative().as_str(),
            "GameHub/v1/games/game-12/snapshots/snap-10/save.zip"
        );
        assert_eq!(
            legacy.manifest_relative().as_str(),
            "GameHub/v1/games/game-12/snapshots/snap-10/manifest.json"
        );
    }

    #[test]
    fn readable_layout_sanitizes_game_names_but_keeps_readable_chinese() {
        let dirty = "  ..王国/之泪:\\*?\"<>|%..\t  ";
        let layout =
            SnapshotLayout::readable("game-10", "snap-1", dirty, "2026-12-25T21:30:00+08:00")
                .unwrap();
        let directory = layout.game_directory();
        assert!(directory.contains("王国"));
        assert!(directory.contains("之泪"));
        assert!(directory.ends_with("__game-10"));
        for forbidden in ['/', '\\', ':', '*', '?', '"', '<', '>', '|', '%', '#'] {
            assert!(
                !directory.contains(forbidden),
                "generated directory must not contain {forbidden:?}: {directory}"
            );
        }
        assert!(!directory.chars().any(char::is_control));
        assert!(!directory.starts_with(' ') && !directory.ends_with(' '));
        assert!(!directory.starts_with('.') && !directory.ends_with('.'));
        assert!(!directory.contains(".."));
        assert!(is_readable_snapshot_directory_name(directory));
        // The old strict parser stays ASCII-only; the readable parser accepts the new name.
        assert!(CloudPath::parse(directory).is_err());
        assert!(CloudPath::parse_readable(directory).is_ok());

        // Same game name with different stable ids can never collide.
        let other = SnapshotLayout::readable(
            "game-10-2",
            "snap-1",
            "王国之泪",
            "2026-12-25T21:30:00+08:00",
        )
        .unwrap();
        assert_ne!(layout.game_directory(), other.game_directory());
        assert_ne!(layout.archive_relative(), other.archive_relative());
        // A gameId containing "__" is preserved after the last separator.
        let tricky =
            SnapshotLayout::readable("a__b", "s__1", "x", "2026-12-25T21:30:00+08:00").unwrap();
        assert_eq!(tricky.game_directory(), "x__a__b");
        assert_eq!(tricky.snapshot_directory(), "2026-12-25_21-30-00__s__1");

        for raw in ["", "   ", "...", "..", "///\\\\\\", "\t\n", "___"] {
            assert_eq!(
                sanitize_snapshot_game_name(raw),
                DEFAULT_SNAPSHOT_GAME_NAME,
                "raw {raw:?}"
            );
        }
        assert_eq!(
            sanitize_snapshot_game_name("塞尔达传说 王国之泪"),
            "塞尔达传说 王国之泪"
        );
        assert_eq!(
            sanitize_snapshot_game_name("A/B:C*D?\"E<F>G|H%I"),
            "A_B_C_D__E_F_G_H_I"
        );

        // Truncation counts Unicode characters, never splits a character/segment.
        let long = "长".repeat(200);
        let truncated = sanitize_snapshot_game_name(&long);
        assert_eq!(truncated.chars().count(), MAX_SNAPSHOT_GAME_NAME_CHARS);
        let long_layout =
            SnapshotLayout::readable("g1", "s1", &long, "2026-01-01T00:00:00+08:00").unwrap();
        assert!(is_readable_snapshot_directory_name(
            long_layout.game_directory()
        ));
    }

    #[test]
    fn existing_directories_must_match_their_stable_ids() {
        assert!(
            SnapshotLayout::from_directories("game-1", "snap-1", "game-1", "snap-1")
                .unwrap()
                .is_legacy()
        );
        let readable = SnapshotLayout::from_directories(
            "game-1",
            "snap-1",
            "王国之泪__game-1",
            "2026-12-25_21-30-00__snap-1",
        )
        .unwrap();
        assert_eq!(readable.game_directory(), "王国之泪__game-1");
        assert_eq!(
            readable.archive_relative().as_str(),
            "GameHub/v1/games/王国之泪__game-1/snapshots/2026-12-25_21-30-00__snap-1/save.zip"
        );
        for (game_directory, snapshot_directory) in [
            ("other__game-2", "2026-12-25_21-30-00__snap-1"),
            ("王国之泪__game-1", "renamed"),
            ("../game-1", "snap-1"),
            ("王国之泪__game-1", "2026-12-25_21-30-00__snap-2"),
            ("__game-1", "snap-1"),
            ("bad:name__game-1", "snap-1"),
        ] {
            assert!(
                SnapshotLayout::from_directories(
                    "game-1",
                    "snap-1",
                    game_directory,
                    snapshot_directory
                )
                .is_err(),
                "must reject {game_directory:?} / {snapshot_directory:?}"
            );
        }
        // Stable ids that themselves contain "__" still round-trip via the last "__".
        let tricky =
            SnapshotLayout::from_directories("a__b", "s__1", "name__a__b", "time__s__1").unwrap();
        assert_eq!(tricky.game_directory(), "name__a__b");
        assert_eq!(tricky.snapshot_directory(), "time__s__1");
        assert!(snapshot_directory_matches_id("a__b", "a__b"));
        assert!(snapshot_directory_matches_id("name__a__b", "a__b"));
        assert!(snapshot_directory_matches_id("name__a__b", "b"));
        assert!(!snapshot_directory_matches_id("name__a__b", "a"));
    }
}
