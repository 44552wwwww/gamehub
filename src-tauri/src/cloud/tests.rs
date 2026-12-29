//! 云端可读目录 + 旧格式兼容的端到端测试。
//!
//! 全部使用 tempfile 数据目录和回环 `TestDavServer`，不访问真实 `%LOCALAPPDATA%`、
//! 真实游戏目录、真实 OpenList 或夸克。远端夹具只存在于测试进程的内存服务器中。

use std::fs;
use std::path::Path;

use super::*;
use crate::models::{RootKind, SaveRoot};
use crate::saves::{create_snapshot, SaveLimits, SnapshotMeta, SnapshotPackage};
use crate::storage::http_tests::TestDavServer;
use crate::storage::{
    is_readable_snapshot_directory_name, QuarkWebDavConfig, SnapshotLayout, CLOUD_LAYOUT_ROOT,
    CLOUD_LAYOUT_VERSION, SNAPSHOT_ARCHIVE_FILE, SNAPSHOT_MANIFEST_FILE,
};
use tempfile::TempDir;

const TEST_PREFIX: &str = "GameHubTests/readable-cloud";
const TEST_USERNAME: &str = "loopback-tester";
const TEST_PASSWORD: &str = "Correct-Horse-Battery-Staple-1!";

struct CloudFixture {
    server: TestDavServer,
    data: TempDir,
    work: TempDir,
    account_root: String,
}

impl CloudFixture {
    fn new() -> Self {
        let server = TestDavServer::start();
        server.add_collection(TEST_PREFIX);
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let config =
            QuarkWebDavConfig::with_base_url(&server.base_url(), TEST_PREFIX, TEST_USERNAME)
                .unwrap();
        let account_root = config.account_root().as_str().to_owned();
        let view = connect_storage(
            data.path(),
            ConnectStorageInput {
                base_url: server.base_url(),
                test_prefix: TEST_PREFIX.to_owned(),
                username: TEST_USERNAME.to_owned(),
                password: TEST_PASSWORD.to_owned(),
                label: Some("loopback readable cloud test".to_owned()),
            },
        )
        .unwrap();
        assert!(view.connected);
        Self {
            server,
            data,
            work,
            account_root,
        }
    }

    fn remote(&self, relative: &str) -> String {
        format!("{}/{relative}", self.account_root)
    }

    fn snapshot_remote(
        &self,
        game_directory: &str,
        snapshot_directory: &str,
        file: &str,
    ) -> String {
        self.remote(&format!(
            "{CLOUD_LAYOUT_ROOT}/{CLOUD_LAYOUT_VERSION}/games/{game_directory}/snapshots/{snapshot_directory}/{file}"
        ))
    }

    /// Build a real, fully verified snapshot package under the temp work directory.
    fn build(
        &self,
        game_id: &str,
        game_name: &str,
        snapshot_id: &str,
        created_at: &str,
    ) -> SnapshotPackage {
        let saves = self
            .work
            .path()
            .join(format!("saves-{game_id}-{snapshot_id}"));
        fs::create_dir_all(&saves).unwrap();
        fs::write(
            saves.join("slot1.dat"),
            format!("save-data::{game_id}::{snapshot_id}::payload"),
        )
        .unwrap();
        let meta = SnapshotMeta {
            game_id: game_id.to_owned(),
            game_name: game_name.to_owned(),
            snapshot_id: snapshot_id.to_owned(),
            parent_id: None,
            created_at: Some(created_at.to_owned()),
        };
        let output = self
            .work
            .path()
            .join(format!("out-{game_id}-{snapshot_id}"));
        create_snapshot(
            &[SaveRoot {
                root_id: "root-1".to_owned(),
                kind: RootKind::Directory,
                path: saves.to_string_lossy().into_owned(),
            }],
            &meta,
            &output,
            &SaveLimits::default(),
        )
        .unwrap()
    }

    fn upload(&self, package: &SnapshotPackage) -> CloudPublishedSnapshot {
        upload_snapshot_package(
            self.data.path(),
            None,
            &package.archive_path,
            &package.manifest_bytes,
        )
        .unwrap()
    }

    /// Seed an already-built package into an arbitrary remote directory (used for legacy
    /// layouts and malformed/mismatched fixtures without touching production upload).
    fn seed(&self, game_directory: &str, snapshot_directory: &str, package: &SnapshotPackage) {
        self.server.add_file(
            &self.snapshot_remote(game_directory, snapshot_directory, SNAPSHOT_MANIFEST_FILE),
            &package.manifest_bytes,
        );
        self.server.add_file(
            &self.snapshot_remote(game_directory, snapshot_directory, SNAPSHOT_ARCHIVE_FILE),
            &fs::read(&package.archive_path).unwrap(),
        );
    }
}

fn list_snapshots(fixture: &CloudFixture, game_id: &str) -> ListCloudSnapshotsResult {
    list_cloud_snapshots(
        fixture.data.path(),
        ListCloudSnapshotsInput {
            game_id: game_id.to_owned(),
            binding_id: None,
        },
    )
    .unwrap()
}

fn list_games(fixture: &CloudFixture) -> ListCloudGamesResult {
    list_cloud_games(fixture.data.path(), ListCloudGamesInput::default()).unwrap()
}

#[test]
fn listing_revalidates_cached_manifests_and_archive_sizes_without_repeating_get() {
    let fixture = CloudFixture::new();
    let package = fixture.build("game-1", "测试", "snap-1", "2026-12-25T21:30:00+08:00");
    fixture.seed("game-1", "snap-1", &package);
    let manifest = fixture.snapshot_remote("game-1", "snap-1", SNAPSHOT_MANIFEST_FILE);
    let archive = fixture.snapshot_remote("game-1", "snap-1", SNAPSHOT_ARCHIVE_FILE);
    let reads = || {
        fixture
            .server
            .requests()
            .iter()
            .filter(|request| request.method == "GET" && request.path == manifest)
            .count()
    };
    let first = list_snapshots(&fixture, "game-1");
    assert_eq!(first.snapshots.len(), 1);
    assert_eq!(
        list_snapshots(&fixture, "game-1").snapshots,
        first.snapshots
    );
    assert_eq!(reads(), 1);
    assert_eq!(
        read_cloud_manifest(fixture.data.path(), None, "game-1", "snap-1").unwrap(),
        package.manifest
    );
    assert_eq!(reads(), 2);
    fixture.server.add_file(&archive, b"bad");
    let broken = list_snapshots(&fixture, "game-1");
    assert!(broken.snapshots.is_empty());
    assert!(!broken.warnings.is_empty());
    fixture.seed("game-1", "snap-1", &package);
    fixture
        .server
        .add_file(&manifest, &vec![0; package.manifest_bytes.len()]);
    let changed = list_snapshots(&fixture, "game-1");
    assert!(changed.snapshots.is_empty());
    assert!(!changed.warnings.is_empty());
    assert_eq!(reads(), 3);
}

#[test]
fn readable_upload_round_trips_through_manifest_listing_and_cache() {
    let fixture = CloudFixture::new();
    let package = fixture.build(
        "game-12",
        "王国之泪",
        "snap-10",
        "2026-12-25T21:30:00+08:00",
    );
    let expected = SnapshotLayout::readable(
        "game-12",
        "snap-10",
        "王国之泪",
        "2026-12-25T21:30:00+08:00",
    )
    .unwrap();
    assert_eq!(expected.game_directory(), "王国之泪__game-12");
    assert_eq!(
        expected.snapshot_directory(),
        "2026-12-25_21-30-00__snap-10"
    );

    let published = fixture.upload(&package);
    assert_eq!(published.snapshot.game_id, "game-12");
    assert_eq!(published.snapshot.snapshot_id, "snap-10");
    assert_eq!(published.snapshot.game_name, "王国之泪");
    assert_eq!(
        published.snapshot.archive_sha256,
        package.manifest.archive.sha256
    );
    assert_eq!(published.snapshot.manifest_sha256, package.manifest_sha256);

    // New readable directory has the exact manifest bytes and archive bytes.
    let archive_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        "save.zip",
    );
    let manifest_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        "manifest.json",
    );
    assert_eq!(
        fixture.server.stored_body(&manifest_remote),
        Some(package.manifest_bytes.clone())
    );
    assert_eq!(
        fixture.server.stored_body(&archive_remote),
        Some(fs::read(&package.archive_path).unwrap())
    );
    // Old fixed `{gameId}/{snapshotId}` paths are not written by new uploads.
    assert!(fixture
        .server
        .stored_body(&fixture.snapshot_remote("game-12", "snap-10", "save.zip"))
        .is_none());
    assert!(fixture
        .server
        .stored_body(&fixture.snapshot_remote("game-12", "snap-10", "manifest.json"))
        .is_none());

    // Archive is still strictly before manifest, and both were create-only PUTs.
    let puts: Vec<_> = fixture
        .server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0].path, archive_remote);
    assert_eq!(puts[1].path, manifest_remote);
    assert!(puts[0].path.ends_with("/save.zip"));
    assert!(puts[1].path.ends_with("/manifest.json"));
    assert!(puts
        .iter()
        .all(|request| request.header("if-none-match") == Some("*")));

    assert_eq!(
        read_cloud_manifest(fixture.data.path(), None, "game-12", "snap-10").unwrap(),
        package.manifest
    );

    let listed = list_snapshots(&fixture, "game-12");
    assert!(listed.directory_present);
    assert!(listed.warnings.is_empty(), "{:?}", listed.warnings);
    assert_eq!(listed.snapshots.len(), 1);
    let snapshot = &listed.snapshots[0];
    assert_eq!(snapshot.snapshot_id, "snap-10");
    assert_eq!(snapshot.game_id, "game-12");
    assert_eq!(snapshot.game_name, "王国之泪");
    assert_eq!(snapshot.created_at, "2026-12-25T21:30:00+08:00");
    assert_eq!(snapshot.file_count, package.file_count);
    assert_eq!(snapshot.total_bytes, package.total_bytes);
    assert_eq!(snapshot.archive_size, package.archive_size);
    assert_eq!(snapshot.manifest_sha256, package.manifest_sha256);
    assert_eq!(snapshot.archive_sha256, package.archive_sha256);
    assert_eq!(snapshot.source, CloudSnapshotSource::Cloud);
    assert_eq!(snapshot.binding_id, published.binding_id);

    let games = list_games(&fixture);
    assert!(games.root_present);
    assert!(games.warnings.is_empty(), "{:?}", games.warnings);
    assert_eq!(games.games.len(), 1);
    let game = &games.games[0];
    assert_eq!(game.game_id, "game-12");
    assert_eq!(game.game_name, "王国之泪");
    assert_eq!(game.snapshot_count, 1);
    assert_eq!(game.latest_snapshot_id, "snap-10");
    assert_eq!(game.latest_created_at, "2026-12-25T21:30:00+08:00");
    assert_eq!(game.latest_archive_size, package.archive_size);
    assert_eq!(game.total_bytes, package.archive_size);
    assert_eq!(game.roots.len(), 1);
    assert_eq!(game.roots[0].root_id, "root-1");
    assert_eq!(game.snapshots.len(), 1);
    // The cloud index is keyed by the stable manifest gameId, not the readable folder.
    let cached = cached_cloud_snapshots(fixture.data.path(), "game-12", None);
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].snapshot_id, "snap-10");

    let verified =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "game-12", "snap-10").unwrap();
    assert_eq!(verified.manifest, package.manifest);
    assert_eq!(verified.manifest_bytes, package.manifest_bytes);
    assert_eq!(verified.archive_path, verified.cache_dir.join("save.zip"));
    assert_eq!(
        fs::read(&verified.archive_path).unwrap(),
        fs::read(&package.archive_path).unwrap()
    );
    assert_eq!(verified.archive_sha256, package.archive_sha256);
    assert_eq!(verified.archive_size, package.archive_size);
    assert!(verified
        .cache_dir
        .ends_with(Path::new("game-12").join("snap-10")));
    assert!(!verified.cache_dir.to_string_lossy().contains("王国之泪"));
}

#[test]
fn legacy_and_readable_directories_are_grouped_and_sorted_after_a_rename() {
    let fixture = CloudFixture::new();
    let legacy = fixture.build("game-1", "旧名字", "snap-old", "2026-12-20T10:00:00+08:00");
    fixture.seed("game-1", "snap-old", &legacy);

    let renamed = fixture.build(
        "game-1",
        "新名字 王国之泪",
        "snap-new",
        "2026-12-25T21:30:00+08:00",
    );
    fixture.upload(&renamed);
    let expected_dir = "新名字 王国之泪__game-1";
    let expected_snapshot_dir = "2026-12-25_21-30-00__snap-new";
    assert!(fixture
        .server
        .stored_body(&fixture.snapshot_remote(expected_dir, expected_snapshot_dir, "manifest.json"))
        .is_some());

    // No upload ever wrote into the legacy directory; it keeps its original bytes.
    assert!(fixture
        .server
        .requests()
        .iter()
        .filter(|request| request.method == "PUT")
        .all(|request| !request.path.contains("/games/game-1/snapshots/")));
    assert_eq!(
        fixture
            .server
            .stored_body(&fixture.snapshot_remote("game-1", "snap-old", "manifest.json")),
        Some(legacy.manifest_bytes.clone())
    );
    assert_eq!(
        fixture
            .server
            .stored_body(&fixture.snapshot_remote("game-1", "snap-old", "save.zip")),
        Some(fs::read(&legacy.archive_path).unwrap())
    );

    let listed = list_snapshots(&fixture, "game-1");
    assert!(listed.directory_present);
    assert!(listed.warnings.is_empty(), "{:?}", listed.warnings);
    let ids: Vec<_> = listed
        .snapshots
        .iter()
        .map(|snapshot| snapshot.snapshot_id.as_str())
        .collect();
    assert_eq!(ids, vec!["snap-new", "snap-old"]);
    assert!(listed
        .snapshots
        .iter()
        .all(|snapshot| snapshot.game_id == "game-1"));
    assert_eq!(listed.snapshots[0].game_name, "新名字 王国之泪");
    assert_eq!(listed.snapshots[1].game_name, "旧名字");

    let games = list_games(&fixture);
    assert!(games.warnings.is_empty(), "{:?}", games.warnings);
    assert_eq!(games.games.len(), 1);
    let game = &games.games[0];
    assert_eq!(game.game_id, "game-1");
    assert_eq!(game.game_name, "新名字 王国之泪");
    assert_eq!(game.snapshot_count, 2);
    assert_eq!(game.latest_snapshot_id, "snap-new");
    assert_eq!(game.snapshots.len(), 2);
    assert_eq!(game.total_bytes, renamed.archive_size + legacy.archive_size);
    // Old readable-name index lookup still works by stable gameId.
    assert_eq!(
        cached_cloud_snapshots(fixture.data.path(), "game-1", None).len(),
        2
    );

    // Old-format snapshot: manifest and verified cache download both still work.
    assert_eq!(
        read_cloud_manifest(fixture.data.path(), None, "game-1", "snap-old").unwrap(),
        legacy.manifest
    );
    let verified =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "game-1", "snap-old").unwrap();
    assert_eq!(verified.manifest, legacy.manifest);
    assert_eq!(verified.manifest_bytes, legacy.manifest_bytes);
    assert_eq!(
        fs::read(&verified.archive_path).unwrap(),
        fs::read(&legacy.archive_path).unwrap()
    );
    assert_eq!(verified.archive_sha256, legacy.archive_sha256);
    assert!(verified
        .cache_dir
        .ends_with(Path::new("game-1").join("snap-old")));
}

#[test]
fn same_readable_game_name_with_different_stable_ids_does_not_collide() {
    let fixture = CloudFixture::new();
    let first = fixture.build("game-a", "同名游戏", "snap-1", "2026-12-25T21:30:00+08:00");
    let second = fixture.build("game-b", "同名游戏", "snap-1", "2026-12-25T21:30:00+08:00");
    assert_ne!(first.archive_sha256, second.archive_sha256);

    fixture.upload(&first);
    fixture.upload(&second);
    for (game_id, package) in [("game-a", &first), ("game-b", &second)] {
        let game_directory = format!("同名游戏__{game_id}");
        assert_eq!(
            fixture.server.stored_body(&fixture.snapshot_remote(
                &game_directory,
                "2026-12-25_21-30-00__snap-1",
                "manifest.json"
            )),
            Some(package.manifest_bytes.clone()),
            "{game_id}"
        );
        assert_eq!(
            fixture.server.stored_body(&fixture.snapshot_remote(
                &game_directory,
                "2026-12-25_21-30-00__snap-1",
                "save.zip"
            )),
            Some(fs::read(&package.archive_path).unwrap()),
            "{game_id}"
        );
    }
    assert!(is_readable_snapshot_directory_name("同名游戏__game-a"));
    assert!(is_readable_snapshot_directory_name("同名游戏__game-b"));

    let games = list_games(&fixture);
    assert!(games.warnings.is_empty(), "{:?}", games.warnings);
    assert_eq!(games.games.len(), 2);
    for (game_id, package) in [("game-a", &first), ("game-b", &second)] {
        let game = games
            .games
            .iter()
            .find(|game| game.game_id == game_id)
            .unwrap_or_else(|| panic!("missing game {game_id}"));
        assert_eq!(game.game_name, "同名游戏");
        assert_eq!(game.snapshot_count, 1);
        assert_eq!(game.latest_archive_size, package.archive_size);
        assert_eq!(game.snapshots[0].archive_sha256, package.archive_sha256);
        assert_eq!(game.snapshots[0].game_id, game_id);
    }

    let listed_a = list_snapshots(&fixture, "game-a");
    assert_eq!(listed_a.snapshots.len(), 1);
    assert_eq!(listed_a.snapshots[0].archive_sha256, first.archive_sha256);
    let listed_b = list_snapshots(&fixture, "game-b");
    assert_eq!(listed_b.snapshots.len(), 1);
    assert_eq!(listed_b.snapshots[0].archive_sha256, second.archive_sha256);

    let verified_a =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "game-a", "snap-1").unwrap();
    assert_eq!(
        fs::read(&verified_a.archive_path).unwrap(),
        fs::read(&first.archive_path).unwrap()
    );
    let verified_b =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "game-b", "snap-1").unwrap();
    assert_eq!(
        fs::read(&verified_b.archive_path).unwrap(),
        fs::read(&second.archive_path).unwrap()
    );
}

#[test]
fn corrupt_mismatched_or_illegal_directories_are_skipped_with_warnings() {
    let fixture = CloudFixture::new();
    let valid = fixture.build("g1", "好游戏", "s-ok", "2026-12-25T21:30:00+08:00");
    fixture.seed("好游戏__g1", "2026-12-25_21-30-00__s-ok", &valid);

    // Missing manifest (only the archive is present).
    fixture.server.add_file(
        &fixture.snapshot_remote(
            "缺清单__g1",
            "2026-12-24_00-00-00__s-no-manifest",
            SNAPSHOT_ARCHIVE_FILE,
        ),
        &fs::read(&valid.archive_path).unwrap(),
    );

    // Archive length differs from the manifest.
    let wrong_size = fixture.build("g1", "坏大小", "s-wrong-size", "2026-12-24T00:00:00+08:00");
    let wrong_archive = fs::read(&wrong_size.archive_path).unwrap();
    let truncated = &wrong_archive[..wrong_archive.len() - 1];
    fixture.server.add_file(
        &fixture.snapshot_remote(
            "坏大小__g1",
            "2026-12-24_00-00-00__s-wrong-size",
            SNAPSHOT_MANIFEST_FILE,
        ),
        &wrong_size.manifest_bytes,
    );
    fixture.server.add_file(
        &fixture.snapshot_remote(
            "坏大小__g1",
            "2026-12-24_00-00-00__s-wrong-size",
            SNAPSHOT_ARCHIVE_FILE,
        ),
        truncated,
    );

    // Manifest belongs to another game, inside a directory named for g1.
    let foreign = fixture.build("g2", "外部游戏", "s-foreign", "2026-12-24T00:00:00+08:00");
    fixture.seed("外游__g1", "2026-12-24_00-00-00__s-foreign", &foreign);

    // Snapshot directory suffix does not match manifest.snapshotId.
    let wrong_id = fixture.build("g1", "错ID", "s-other", "2026-12-24T00:00:00+08:00");
    fixture.seed("错ID__g1", "2026-12-24_00-00-00__s-wrongid", &wrong_id);

    // New-format snapshot directory renamed so its suffix no longer matches the manifest.
    let renamed = fixture.build("g1", "旧名", "s-renamed", "2026-12-24T00:00:00+08:00");
    fixture.seed("旧名__g1", "renamed-folder", &renamed);

    // Illegal readable characters in a game directory (":" is replaced when we generate
    // names, so a hand-made directory with ":" is rejected without accessing its manifest).
    let illegal_game = fixture.build("g1", "非法", "s-illegal-game", "2026-12-24T00:00:00+08:00");
    fixture.seed(
        "非法:目录__g1",
        "2026-12-24_00-00-00__s-illegal-game",
        &illegal_game,
    );

    // Illegal readable characters in a snapshot directory under an otherwise valid game.
    let illegal_snapshot = fixture.build(
        "g1",
        "好游戏",
        "s-illegal-snapshot",
        "2026-12-24T00:00:00+08:00",
    );
    fixture.seed(
        "好游戏__g1",
        "非法:快照__s-illegal-snapshot",
        &illegal_snapshot,
    );

    let listed = list_snapshots(&fixture, "g1");
    assert!(listed.directory_present);
    let ids: Vec<_> = listed
        .snapshots
        .iter()
        .map(|snapshot| snapshot.snapshot_id.as_str())
        .collect();
    assert_eq!(ids, vec!["s-ok"]);
    assert!(listed
        .snapshots
        .iter()
        .all(|snapshot| snapshot.game_id == "g1"));
    let codes: Vec<&str> = listed
        .warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect();
    for expected in [
        "CLOUD_SNAPSHOT_INCOMPLETE",
        "CLOUD_SNAPSHOT_INVALID",
        "CLOUD_GAME_NAME_INVALID",
        "CLOUD_SNAPSHOT_NAME_INVALID",
    ] {
        assert!(
            codes.contains(&expected),
            "expected warning {expected} in {codes:?}"
        );
    }
    // The valid snapshot produced no warning.
    assert!(listed
        .warnings
        .iter()
        .all(|warning| warning.snapshot_id.as_deref() != Some("s-ok")));

    let games = list_games(&fixture);
    assert!(games.root_present);
    assert_eq!(games.games.len(), 1);
    assert_eq!(games.games[0].game_id, "g1");
    assert_eq!(games.games[0].snapshot_count, 1);
    assert_eq!(games.games[0].latest_snapshot_id, "s-ok");
    // The foreign manifest (g2) was skipped, not grouped into a new g2 game.
    assert!(games.games.iter().all(|game| game.game_id != "g2"));
    let game_codes: Vec<&str> = games
        .warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect();
    assert!(
        game_codes.contains(&"CLOUD_SNAPSHOT_INVALID"),
        "{game_codes:?}"
    );
    assert!(
        game_codes.contains(&"CLOUD_GAME_NAME_INVALID"),
        "{game_codes:?}"
    );

    // Corrupt/mismatched snapshots are not downloadable and leave no cache behind.
    for snapshot_id in [
        "s-no-manifest",
        "s-wrong-size",
        "s-foreign",
        "s-wrongid",
        "s-renamed",
        "s-illegal-snapshot",
    ] {
        assert!(
            download_cloud_snapshot_to_cache(fixture.data.path(), None, "g1", snapshot_id).is_err(),
            "{snapshot_id} must not be downloadable"
        );
    }
    let cache_root = crate::cloud::cloud_cache_root(fixture.data.path());
    assert!(!cache_root
        .join(&listed.binding_id)
        .join("g1")
        .join("s-no-manifest")
        .exists());

    // The valid snapshot still round-trips.
    let verified =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "g1", "s-ok").unwrap();
    assert_eq!(verified.manifest, valid.manifest);
    assert_eq!(
        fs::read(&verified.archive_path).unwrap(),
        fs::read(&valid.archive_path).unwrap()
    );
}

#[test]
fn manifest_rate_limit_is_retried_create_only_without_resending_archive() {
    let fixture = CloudFixture::new();
    let package = fixture.build(
        "game-rate",
        "限流重试夹具",
        "snap-rate",
        "2026-12-25T22:41:08+08:00",
    );
    let expected = SnapshotLayout::readable(
        "game-rate",
        "snap-rate",
        "限流重试夹具",
        "2026-12-25T22:41:08+08:00",
    )
    .unwrap();
    let archive_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_ARCHIVE_FILE,
    );
    let manifest_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_MANIFEST_FILE,
    );
    // Simulate OpenList/Quark returning HTTP 500 "限流" for the first manifest PUT.
    fixture
        .server
        .inject_status_fault("PUT", &manifest_remote, 500);

    let published = fixture.upload(&package);
    assert_eq!(published.snapshot.snapshot_id, "snap-rate");
    assert_eq!(
        fixture.server.stored_body(&manifest_remote),
        Some(package.manifest_bytes.clone())
    );
    assert_eq!(
        fixture.server.stored_body(&archive_remote),
        Some(fs::read(&package.archive_path).unwrap())
    );
    let put_paths: Vec<String> = fixture
        .server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .map(|request| request.path)
        .collect();
    assert_eq!(
        put_paths.iter().filter(|p| *p == &archive_remote).count(),
        1
    );
    assert_eq!(
        put_paths.iter().filter(|p| *p == &manifest_remote).count(),
        2
    );
    assert_eq!(put_paths.len(), 3);
}

#[test]
fn interrupted_upload_repairs_only_missing_manifest_after_archive_verification() {
    let fixture = CloudFixture::new();
    let package = fixture.build(
        "game-repair",
        "王国之泪",
        "snap-repair",
        "2026-12-25T22:41:08+08:00",
    );
    let expected = SnapshotLayout::readable(
        "game-repair",
        "snap-repair",
        "王国之泪",
        "2026-12-25T22:41:08+08:00",
    )
    .unwrap();
    let archive_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_ARCHIVE_FILE,
    );
    let manifest_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_MANIFEST_FILE,
    );
    // Reproduce the interrupted state: archive fully uploaded, manifest absent.
    fixture
        .server
        .add_file(&archive_remote, &fs::read(&package.archive_path).unwrap());
    ensure_interrupted_cloud_manifest(fixture.data.path(), None, &package.manifest_bytes).unwrap();
    assert_eq!(
        fixture.server.stored_body(&manifest_remote),
        Some(package.manifest_bytes.clone())
    );
    let put_paths: Vec<String> = fixture
        .server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .map(|request| request.path)
        .collect();
    assert_eq!(put_paths, vec![manifest_remote]);
    assert!(!put_paths.contains(&archive_remote));
    let verified =
        download_cloud_snapshot_to_cache(fixture.data.path(), None, "game-repair", "snap-repair")
            .unwrap();
    assert_eq!(verified.manifest, package.manifest);
}

#[test]
fn interrupted_upload_repair_never_resends_archive_when_missing_or_mismatched() {
    let fixture = CloudFixture::new();
    let package = fixture.build(
        "game-repair-missing",
        "中断夹具",
        "snap-missing",
        "2026-12-25T22:41:08+08:00",
    );
    let error =
        ensure_interrupted_cloud_manifest(fixture.data.path(), None, &package.manifest_bytes)
            .unwrap_err();
    assert_eq!(error.code, "CLOUD_ARCHIVE_NOT_CONFIRMED");
    assert!(fixture
        .server
        .requests()
        .iter()
        .all(|request| request.method != "PUT"));

    let corrupted = fixture.build(
        "game-repair-corrupt",
        "中断损坏夹具",
        "snap-corrupt",
        "2026-12-25T22:41:08+08:00",
    );
    let expected = SnapshotLayout::readable(
        "game-repair-corrupt",
        "snap-corrupt",
        "中断损坏夹具",
        "2026-12-25T22:41:08+08:00",
    )
    .unwrap();
    let archive_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_ARCHIVE_FILE,
    );
    fixture
        .server
        .add_file(&archive_remote, b"different archive bytes");
    let request_count_before = fixture.server.requests().len();
    assert!(ensure_interrupted_cloud_manifest(
        fixture.data.path(),
        None,
        &corrupted.manifest_bytes
    )
    .is_err());
    assert_eq!(
        fixture.server.stored_body(&archive_remote),
        Some(b"different archive bytes".to_vec())
    );
    assert!(fixture
        .server
        .requests()
        .iter()
        .skip(request_count_before)
        .all(|request| request.method != "PUT"));
}

#[test]
fn repeated_upload_uses_create_first_directory_and_direct_verification_without_rediscovery() {
    let fixture = CloudFixture::new();
    // First upload creates the game/snapshots directory chain (fallback path).
    let first = fixture.build(
        "game-opt",
        "优化夹具",
        "snap-opt-1",
        "2026-12-25T23:00:00+08:00",
    );
    let _ = fixture.upload(&first);

    let before_second = fixture.server.requests().len();
    let second = fixture.build(
        "game-opt",
        "优化夹具",
        "snap-opt-2",
        "2026-12-25T23:10:00+08:00",
    );
    let published = fixture.upload(&second);
    let second_requests: Vec<_> = fixture
        .server
        .requests()
        .into_iter()
        .skip(before_second)
        .filter(|request| request.path.contains("snap-opt-2"))
        .collect();
    let second_methods: Vec<&str> = second_requests
        .iter()
        .map(|request| request.method.as_str())
        .collect();
    assert_eq!(second_methods, vec!["MKCOL", "PROPFIND", "PUT", "PUT"]);
    assert_eq!(published.snapshot.snapshot_id, "snap-opt-2");

    let before_verify = fixture.server.requests().len();
    let verified =
        verify_newly_uploaded_cloud_snapshot(fixture.data.path(), None, &second.manifest_bytes)
            .unwrap();
    let verify_requests: Vec<_> = fixture
        .server
        .requests()
        .into_iter()
        .skip(before_verify)
        .collect();
    let verify_methods: Vec<&str> = verify_requests
        .iter()
        .map(|request| request.method.as_str())
        .collect();
    // Only a fresh manifest GET and a full archive GET; no directory discovery/list.
    assert_eq!(verify_methods, vec!["GET", "GET"]);
    assert_eq!(verified.manifest, second.manifest);
    assert_eq!(
        fs::read(&verified.archive_path).unwrap(),
        fs::read(&second.archive_path).unwrap()
    );
}

#[test]
fn direct_verify_retries_transient_get_500_without_relisting_directories() {
    let fixture = CloudFixture::new();
    let package = fixture.build(
        "game-verify-retry",
        "校验限流夹具",
        "snap-verify-retry",
        "2026-12-25T23:15:00+08:00",
    );
    let expected = SnapshotLayout::readable(
        "game-verify-retry",
        "snap-verify-retry",
        "校验限流夹具",
        "2026-12-25T23:15:00+08:00",
    )
    .unwrap();
    let manifest_remote = fixture.snapshot_remote(
        expected.game_directory(),
        expected.snapshot_directory(),
        SNAPSHOT_MANIFEST_FILE,
    );
    let _ = fixture.upload(&package);
    // First manifest GET attempt exhausts its read retries (HTTP 500 = OpenList 限流).
    for _ in 0..4 {
        fixture
            .server
            .inject_status_fault("GET", &manifest_remote, 500);
    }
    let before_verify = fixture.server.requests().len();
    let verified =
        verify_newly_uploaded_cloud_snapshot(fixture.data.path(), None, &package.manifest_bytes)
            .unwrap();
    let verify_requests: Vec<_> = fixture
        .server
        .requests()
        .into_iter()
        .skip(before_verify)
        .collect();
    assert!(verify_requests
        .iter()
        .all(|request| request.method == "GET"));
    assert!(verify_requests.len() > 2);
    assert_eq!(verified.manifest, package.manifest);
}

#[test]
fn readable_automatic_and_manual_archives_coexist_with_legacy_and_deduplicate() {
    let fx = CloudFixture::new();
    let data = fx.data.path();
    let legacy = fx.build("g1", "测试", "old", "2026-12-25T02:01:00+08:00");
    fx.seed("g1", "old", &legacy);
    crate::auto_backup::set_enabled(data, "g1", true).unwrap();
    for (source, label, day) in [("auto", "自动", 26), ("manual", "手动", 27)] {
        let id = format!("snap-{source}-{}", uuid::Uuid::new_v4());
        let date = format!("2026-12-{day}T02:01:00+08:00");
        let package = fx.build("g1", "测试", &id, &date);
        let before = super::bindings::DiscoveryBaseline::capture(data);
        let published = fx.upload(&package);
        let layout = SnapshotLayout::readable("g1", &id, "测试", &date).unwrap();
        let name = format!("测试_202612{day}_020100_{label}.zip");
        let remote =
            fx.snapshot_remote(layout.game_directory(), layout.snapshot_directory(), &name);
        assert_eq!(
            fx.server.stored_body(&remote),
            Some(fs::read(&package.archive_path).unwrap())
        );
        let verified =
            verify_newly_uploaded_cloud_snapshot(data, None, &package.manifest_bytes).unwrap();
        assert_eq!(verified.manifest, package.manifest);
        assert!(before
            .publish(data, &published.binding_id, "g1", None, vec![])
            .is_err());
        crate::auto_backup::record_upload(
            data,
            &package.manifest,
            &published.snapshot,
            source == "auto",
        )
        .unwrap();
        let game = crate::models::StoredGame {
            game_id: "g1".into(),
            name: "测试".into(),
            revision: 1,
            program_path: String::new(),
            roots: vec![SaveRoot {
                root_id: "root-1".into(),
                kind: RootKind::Directory,
                path: fx
                    .work
                    .path()
                    .join(format!("saves-g1-{id}"))
                    .to_string_lossy()
                    .into_owned(),
            }],
            appearance: Default::default(),
            rules_version: 1,
            save_state: crate::models::SaveState::Local,
            created_at: date.clone(),
            updated_at: date,
        };
        assert!(!crate::auto_backup::evaluate(data, &game).unwrap().changed);
        super::bindings::forget_snapshot(data, &published.snapshot).unwrap();
        assert!(crate::auto_backup::evaluate(data, &game).unwrap().changed);
        let listed = list_snapshots(&fx, "g1");
        assert_eq!(listed.snapshots[0], published.snapshot);
        assert_eq!(listed.snapshots.len(), if source == "auto" { 2 } else { 3 });
        let cache = download_cloud_snapshot_to_cache(data, None, "g1", &id).unwrap();
        assert_eq!(cache.archive_sha256, package.archive_sha256);
        fs::write(
            Path::new(&game.roots[0].path).join("slot1.dat"),
            b"new content",
        )
        .unwrap();
        assert!(crate::auto_backup::evaluate(data, &game).unwrap().changed);
    }
}
