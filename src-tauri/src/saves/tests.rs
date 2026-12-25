//! 存档安全引擎测试：全部在 `tempfile` 夹具上执行，不触碰任何真实用户目录。

use super::clear::*;
use super::manifest::*;
use super::package::*;
use super::restore::*;
use super::scan::*;
use super::*;
use crate::error::{ApiError, AppResult};
use crate::models::{RootKind, SaveRoot};
use std::fs;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct AllowProbe;
impl OccupancyProbe for AllowProbe {
    fn is_unoccupied(&mut self, _path: &Path) -> AppResult<bool> {
        Ok(true)
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn read_file(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn dir_root(id: &str, path: &Path) -> SaveRoot {
    SaveRoot {
        root_id: id.to_owned(),
        kind: RootKind::Directory,
        path: path.to_string_lossy().into_owned(),
    }
}

fn file_root(id: &str, path: &Path) -> SaveRoot {
    SaveRoot {
        root_id: id.to_owned(),
        kind: RootKind::File,
        path: path.to_string_lossy().into_owned(),
    }
}

fn meta(snapshot_id: &str) -> SnapshotMeta {
    SnapshotMeta {
        game_id: "game-1".to_owned(),
        game_name: "测试游戏".to_owned(),
        snapshot_id: snapshot_id.to_owned(),
        parent_id: None,
        created_at: Some("2026-12-25T12:00:00+08:00".to_owned()),
    }
}

fn snap(base: &Path, name: &str, roots: &[SaveRoot], limits: &SaveLimits) -> SnapshotPackage {
    create_snapshot(roots, &meta(name), &base.join(name), limits).expect("create snapshot")
}

fn staged_of(
    base: &Path,
    name: &str,
    pkg: &SnapshotPackage,
    limits: &SaveLimits,
) -> StagedSnapshot {
    stage_package(
        &pkg.manifest_bytes,
        &pkg.archive_path,
        &pkg.manifest_sha256,
        &base.join(format!("stage-{name}")),
        limits,
    )
    .expect("stage snapshot")
}

fn error_code<T>(result: AppResult<T>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error.code,
    }
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn assert_targets_equal(root: &Path, expected: &[(&str, &[u8])]) {
    for (relative, bytes) in expected {
        let mut path = root.to_path_buf();
        for segment in relative.split('/') {
            path.push(segment);
        }
        assert_eq!(read_file(&path), *bytes, "content of {relative}");
    }
}

// ---------------------------------------------------------------------------
// 扫描 / 清单 / 打包
// ---------------------------------------------------------------------------

#[test]
fn snapshot_roundtrip_two_files_totals_3072_bytes() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let first = pattern(1024, 3);
    let second = pattern(2048, 7);
    write_file(&source.join("slot.dat"), &first);
    write_file(&source.join("sub").join("profile.bin"), &second);
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();

    let scanned = scan_roots(&roots, &limits).unwrap();
    assert_eq!(scanned.files.len(), 2);
    assert_eq!(scanned.total_bytes, 3072);

    let pkg = snap(base, "snap-2", &roots, &limits);
    assert_eq!(pkg.manifest.files.len(), 2);
    assert_eq!(pkg.manifest.total_bytes(), Some(3072));
    assert_eq!(pkg.manifest.schema_version, "1.0");
    assert_eq!(pkg.manifest.archive.path, "save.zip");
    assert!(is_sha256_hex(&pkg.manifest_sha256));
    assert!(is_sha256_hex(&pkg.archive_sha256));
    assert_eq!(pkg.manifest.roots[0].path, "root-a");

    let manifest_text = String::from_utf8(pkg.manifest_bytes.clone()).unwrap();
    assert!(
        !manifest_text.contains(&base.to_string_lossy().replace('\\', "\\\\")),
        "manifest must not contain the original absolute path"
    );
    assert!(!manifest_text.contains("source"));

    let verified = verify_package(
        &pkg.manifest_bytes,
        &pkg.archive_path,
        &pkg.manifest_sha256,
        &limits,
    )
    .unwrap();
    assert_eq!(verified.file_count, 2);
    assert_eq!(verified.total_bytes, 3072);
    assert_eq!(verified.archive_sha256, pkg.manifest.archive.sha256);

    let staged = staged_of(base, "snap-2", &pkg, &limits);
    verify_staged(&staged).unwrap();
    let target = base.join("target-2");
    let targets = vec![RestoreTarget::new("root-a", &target)];
    let plan = preview_restore(&staged, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(plan.create_files, 2);
    assert_eq!(plan.replace_files, 0);
    assert_eq!(plan.delete_files, 0);
    assert_eq!(plan.restore_bytes, 3072);
    let outcome = execute_restore(&plan, &staged, &base.join("rb-2")).unwrap();
    assert_eq!(outcome.restored_files, 2);
    assert_eq!(outcome.restored_bytes, 3072);
    assert_eq!(read_file(&target.join("slot.dat")), first);
    assert_eq!(read_file(&target.join("sub").join("profile.bin")), second);
    assert_targets_equal(
        &target,
        &[("slot.dat", &first), ("sub/profile.bin", &second)],
    );
}

#[test]
fn snapshot_roundtrip_three_files_totals_3584_bytes() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let files = [
        ("one.bin", pattern(512, 1)),
        ("two.bin", pattern(1024, 2)),
        ("three.bin", pattern(2048, 3)),
    ];
    for (name, bytes) in &files {
        write_file(&source.join(name), bytes);
    }
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-3", &roots, &limits);
    assert_eq!(pkg.manifest.files.len(), 3);
    assert_eq!(pkg.manifest.total_bytes(), Some(3584));
    verify_package(
        &pkg.manifest_bytes,
        &pkg.archive_path,
        &pkg.manifest_sha256,
        &limits,
    )
    .unwrap();
    let staged = staged_of(base, "snap-3", &pkg, &limits);
    let target = base.join("target-3");
    let plan = preview_restore(
        &staged,
        &[RestoreTarget::new("root-a", &target)],
        DirectoryStrategy::Replace,
    )
    .unwrap();
    assert_eq!(plan.create_files, 3);
    assert_eq!(plan.restore_bytes, 3584);
    execute_restore(&plan, &staged, &base.join("rb-3")).unwrap();
    for (name, bytes) in &files {
        assert_eq!(read_file(&target.join(name)), *bytes);
    }
}

#[test]
fn empty_save_is_rejected_but_zero_byte_files_are_kept() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let empty_dir = base.join("empty");
    fs::create_dir(&empty_dir).unwrap();
    let limits = SaveLimits::default();
    let roots = vec![dir_root("root-a", &empty_dir)];
    assert_eq!(error_code(scan_roots(&roots, &limits)), codes::SAVE_EMPTY);
    assert_eq!(
        error_code(create_snapshot(
            &roots,
            &meta("snap-empty"),
            &base.join("snap-empty"),
            &limits
        )),
        codes::SAVE_EMPTY
    );
    assert_eq!(error_code(scan_roots(&[], &limits)), codes::SAVE_EMPTY);

    write_file(&empty_dir.join("zero.sav"), b"");
    let scanned = scan_roots(&roots, &limits).unwrap();
    assert_eq!(scanned.files.len(), 1);
    assert_eq!(scanned.files[0].size, 0);
    assert_eq!(
        scanned.files[0].sha256,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let pkg = snap(base, "snap-zero", &roots, &limits);
    assert_eq!(pkg.manifest.files[0].size, 0);
    let staged = staged_of(base, "snap-zero", &pkg, &limits);
    let target = base.join("target-zero");
    let plan = preview_restore(
        &staged,
        &[RestoreTarget::new("root-a", &target)],
        DirectoryStrategy::Replace,
    )
    .unwrap();
    assert_eq!(plan.create_files, 1);
    execute_restore(&plan, &staged, &base.join("rb-zero")).unwrap();
    assert_eq!(read_file(&target.join("zero.sav")), Vec::<u8>::new());
}

#[test]
fn chinese_paths_roundtrip_and_do_not_touch_siblings() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("中文目录");
    let bytes = pattern(777, 9);
    write_file(&source.join("存档").join("进度 一.dat"), &bytes);
    write_file(&source.join("根文件.txt"), b"root file");
    let roots = vec![dir_root("根一", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-cn", &roots, &limits);
    assert!(pkg
        .manifest
        .files
        .iter()
        .any(|file| file.path == "存档/进度 一.dat"));
    let staged = staged_of(base, "snap-cn", &pkg, &limits);
    let target = base.join("目标 目录");
    let outside = base.join("outside.txt");
    write_file(&outside, b"do not touch");
    let plan = preview_restore(
        &staged,
        &[RestoreTarget::new("根一", &target)],
        DirectoryStrategy::Replace,
    )
    .unwrap();
    execute_restore(&plan, &staged, &base.join("rb-cn")).unwrap();
    assert_eq!(read_file(&target.join("存档").join("进度 一.dat")), bytes);
    assert_eq!(read_file(&outside), b"do not touch");
}

#[test]
fn overlapping_duplicate_missing_and_mismatched_roots_are_rejected() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let outer = base.join("outer");
    let inner = outer.join("inner");
    fs::create_dir_all(&inner).unwrap();
    write_file(&outer.join("a.txt"), b"a");
    write_file(&inner.join("b.txt"), b"b");
    let limits = SaveLimits::default();

    assert_eq!(
        error_code(scan_roots(
            &[dir_root("a", &outer), dir_root("b", &inner)],
            &limits
        )),
        codes::SAVE_ROOT_OVERLAP
    );
    assert_eq!(
        error_code(scan_roots(
            &[dir_root("a", &outer), dir_root("b", &outer)],
            &limits
        )),
        codes::SAVE_ROOT_OVERLAP
    );
    assert_eq!(
        error_code(scan_roots(
            &[dir_root("a", &outer), dir_root("a", &inner)],
            &limits
        )),
        codes::SAVE_ROOT_DUPLICATE_ID
    );
    assert_eq!(
        error_code(scan_roots(
            &[dir_root("a", &outer), file_root("b", &outer.join("a.txt"))],
            &limits
        )),
        codes::SAVE_ROOT_OVERLAP
    );
    assert_eq!(
        error_code(scan_roots(&[dir_root("a", &base.join("missing"))], &limits)),
        codes::SAVE_ROOT_NOT_FOUND
    );
    assert_eq!(
        error_code(scan_roots(&[dir_root("a", &outer.join("a.txt"))], &limits)),
        codes::SAVE_ROOT_KIND_MISMATCH
    );
    assert_eq!(
        error_code(scan_roots(&[dir_root("bad/id", &outer)], &limits)),
        codes::SAVE_ROOT_ID_INVALID
    );
}

#[test]
fn single_file_root_maps_to_content_and_only_replaces_registered_file() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source_file = base.join("source").join("game.sav");
    let bytes = pattern(640, 5);
    write_file(&source_file, &bytes);
    let roots = vec![file_root("slot", &source_file)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-file", &roots, &limits);
    assert_eq!(pkg.manifest.files.len(), 1);
    assert_eq!(pkg.manifest.files[0].path, "content");
    assert_eq!(pkg.manifest.files[0].archive_path(), "slot/content");
    assert_eq!(pkg.manifest.roots[0].kind, ManifestRootKind::File);
    let staged = staged_of(base, "snap-file", &pkg, &limits);
    assert!(staged.staging_dir.join("slot").join("content").is_file());

    let target_dir = base.join("target");
    fs::create_dir_all(&target_dir).unwrap();
    let target = target_dir.join("renamed.sav");
    let sibling = target_dir.join("sibling.sav");
    write_file(&sibling, b"unrelated sibling");
    let targets = vec![RestoreTarget::new("slot", &target)];
    let plan = preview_restore(&staged, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(plan.create_files, 1);
    assert_eq!(plan.delete_files, 0, "file roots never touch siblings");
    execute_restore(&plan, &staged, &base.join("rb-file")).unwrap();
    assert_eq!(read_file(&target), bytes);
    assert_eq!(read_file(&sibling), b"unrelated sibling");

    // 再次修改后恢复：只替换登记文件，仍不碰同级文件。
    write_file(&target, b"local newer progress");
    let staged2 = stage_package(
        &pkg.manifest_bytes,
        &pkg.archive_path,
        &pkg.manifest_sha256,
        &base.join("stage-file-2"),
        &limits,
    )
    .unwrap();
    let plan2 = preview_restore(&staged2, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(
        plan2.replace_files, 1,
        "file root mapped to exact path replaces 1"
    );
    assert_eq!(plan2.delete_files, 0);
    execute_restore(&plan2, &staged2, &base.join("rb-file-2")).unwrap();
    assert_eq!(read_file(&target), bytes);
    assert_eq!(read_file(&sibling), b"unrelated sibling");
}

#[test]
fn source_change_during_packing_discards_output() {
    struct Mutator {
        path: PathBuf,
        replacement: Vec<u8>,
    }
    impl SnapshotObserver for Mutator {
        fn after_archive_written(&mut self) {
            fs::write(&self.path, &self.replacement).unwrap();
        }
    }
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let file = source.join("slot.dat");
    write_file(&file, b"before packing");
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let out = base.join("snap-changed");
    let mut observer = Mutator {
        path: file.clone(),
        replacement: b"after archive written".to_vec(),
    };
    let result =
        create_snapshot_with_observer(&roots, &meta("snap-changed"), &out, &limits, &mut observer);
    assert_eq!(error_code(result), codes::SNAPSHOT_SOURCE_CHANGED);
    assert!(!out.join("save.zip").exists(), "no published archive");
    assert!(!out.join("manifest.json").exists(), "no published manifest");
    assert!(
        !out.join("save.zip.partial").exists(),
        "no leftover partial archive"
    );
    assert!(!out.join("manifest.json.partial").exists());
    assert_eq!(read_file(&file), b"after archive written");
}

// ---------------------------------------------------------------------------
// 归档校验 / 恶意归档
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// 极简 Stored ZIP 写入器：允许重复条目名/任意路径名，用于构造恶意归档测试夹具。
fn raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// 用新归档的 size/sha256 重新签发清单（模拟攻击者同时改了归档与清单摘要）。
fn resign_manifest(mut manifest: SnapshotManifest, archive: &Path) -> (Vec<u8>, String) {
    let bytes = fs::read(archive).unwrap();
    manifest.archive = ArchiveRef {
        path: "save.zip".to_owned(),
        size: bytes.len() as u64,
        sha256: sha256_bytes(&bytes),
    };
    let manifest_bytes = manifest_to_bytes(&manifest).unwrap();
    let digest = sha256_bytes(&manifest_bytes);
    (manifest_bytes, digest)
}

#[test]
fn tampered_archive_manifest_and_entry_digest_are_rejected() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let content = pattern(256, 11);
    write_file(&source.join("a.bin"), &content);
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-tamper", &roots, &limits);

    // 1) 归档字节被篡改（大小变了）→ 摘要/大小错误。
    let mut archive_bytes = read_file(&pkg.archive_path);
    archive_bytes.push(0);
    let bad_archive = base.join("bad-archive.zip");
    fs::write(&bad_archive, &archive_bytes).unwrap();
    let code = error_code(verify_package(
        &pkg.manifest_bytes,
        &bad_archive,
        &pkg.manifest_sha256,
        &limits,
    ));
    assert!(
        code == codes::ARCHIVE_SIZE_MISMATCH || code == codes::ARCHIVE_DIGEST_MISMATCH,
        "unexpected code {code}"
    );

    // 2) 清单被篡改但没有对应的受信摘要 → MANIFEST_DIGEST_MISMATCH。
    let mut manifest_text = String::from_utf8(pkg.manifest_bytes.clone()).unwrap();
    manifest_text = manifest_text.replace("测试游戏", "被篡改");
    let bad_manifest = manifest_text.into_bytes();
    assert_eq!(
        error_code(verify_package(
            &bad_manifest,
            &pkg.archive_path,
            &pkg.manifest_sha256,
            &limits
        )),
        codes::MANIFEST_DIGEST_MISMATCH
    );

    // 3) 重签清单但把某文件的 sha 改掉 → 归档条目摘要不匹配。
    let mut altered = pkg.manifest.clone();
    altered.files[0].sha256 = "0".repeat(64);
    let altered_bytes = manifest_to_bytes(&altered).unwrap();
    let altered_digest = sha256_bytes(&altered_bytes);
    assert_eq!(
        error_code(verify_package(
            &altered_bytes,
            &pkg.archive_path,
            &altered_digest,
            &limits
        )),
        codes::ARCHIVE_FILE_DIGEST_MISMATCH
    );

    // 4) 重写归档内容并同时重签 archive 摘要 → 逐条目 SHA 仍须拒绝。
    let bad_entry_zip = base.join("bad-entry.zip");
    let bad_content = vec![0u8; content.len()];
    fs::write(
        &bad_entry_zip,
        raw_stored_zip(&[("root-a/a.bin", &bad_content)]),
    )
    .unwrap();
    let (bytes, digest) = resign_manifest(pkg.manifest.clone(), &bad_entry_zip);
    assert_eq!(
        error_code(verify_package(&bytes, &bad_entry_zip, &digest, &limits)),
        codes::ARCHIVE_FILE_DIGEST_MISMATCH
    );

    // 5) 重签清单 + 篡改文件大小 → 大小不匹配。
    let mut sized = pkg.manifest.clone();
    sized.files[0].size += 1;
    let sized_bytes = manifest_to_bytes(&sized).unwrap();
    let sized_digest = sha256_bytes(&sized_bytes);
    assert_eq!(
        error_code(verify_package(
            &sized_bytes,
            &pkg.archive_path,
            &sized_digest,
            &limits
        )),
        codes::ARCHIVE_FILE_SIZE_MISMATCH
    );
}

#[test]
fn zip_slip_absolute_backslash_and_duplicate_entries_are_rejected_without_touching_targets() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let content = pattern(64, 5);
    write_file(&source.join("a.bin"), &content);
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-evil", &roots, &limits);
    let sentinel_target = base.join("target-sentinel");
    write_file(&sentinel_target.join("keep.txt"), b"keep me");

    let malicious_names = [
        "../escape.txt",
        "/absolute.txt",
        "C:/windows/evil.txt",
        "root-a\\..\\escape.txt",
        "root-a/../../escape.txt",
        "root-a//double.txt",
        "./root-a/a.bin",
    ];
    for (index, name) in malicious_names.iter().enumerate() {
        let archive = base.join(format!("evil-{index}.zip"));
        fs::write(&archive, raw_stored_zip(&[(name, b"payload")])).unwrap();
        let (bytes, digest) = resign_manifest(pkg.manifest.clone(), &archive);
        let staging = base.join(format!("stage-evil-{index}"));
        let code = error_code(stage_package(&bytes, &archive, &digest, &staging, &limits));
        assert_eq!(code, codes::ARCHIVE_UNSAFE_PATH, "name {name}");
        assert!(!base.join("escape.txt").exists());
        assert!(!base.join("absolute.txt").exists());
        assert_eq!(read_file(&sentinel_target.join("keep.txt")), b"keep me");
        // staging 失败后被清空，不留下任何文件。
        assert_eq!(
            fs::read_dir(&staging).unwrap().count(),
            0,
            "staging cleaned for {name}"
        );
    }

    // 重复条目：清单有 2 个不同文件，归档却两次给同一个条目名。
    let archive = base.join("evil-duplicate.zip");
    let entry = raw_stored_zip(&[("root-a/a.bin", &content), ("root-a/a.bin", &content)]);
    fs::write(&archive, &entry).unwrap();
    let mut duplicate_manifest = pkg.manifest.clone();
    duplicate_manifest.files.push(SnapshotFile {
        root_id: "root-a".to_owned(),
        path: "b.bin".to_owned(),
        size: content.len() as u64,
        sha256: sha256_bytes(&content),
    });
    let (bytes, digest) = resign_manifest(duplicate_manifest, &archive);
    let staging = base.join("stage-duplicate");
    match stage_package(&bytes, &archive, &digest, &staging, &limits) {
        Ok(_) => panic!("duplicate entries must be rejected"),
        Err(error) => assert_eq!(
            error.code,
            codes::ARCHIVE_DUPLICATE_ENTRY,
            "message: {}",
            error.message
        ),
    }
    if staging.exists() {
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    }
}

#[test]
fn file_count_and_expansion_limits_are_enforced() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    for index in 0..3 {
        write_file(
            &source.join(format!("f{index}.bin")),
            &pattern(1024, index as u8),
        );
    }
    let roots = vec![dir_root("root-a", &source)];
    let default_limits = SaveLimits::default();
    let pkg = snap(base, "snap-limits", &roots, &default_limits);
    let staged_ok = staged_of(base, "snap-limits", &pkg, &default_limits);

    assert_eq!(
        error_code(scan_roots(&roots, &SaveLimits::new(2, 1024 * 1024))),
        codes::SAVE_LIMIT_EXCEEDED
    );
    assert_eq!(
        error_code(scan_roots(&roots, &SaveLimits::new(100, 3071))),
        codes::SAVE_LIMIT_EXCEEDED
    );
    assert_eq!(
        error_code(verify_package(
            &pkg.manifest_bytes,
            &pkg.archive_path,
            &pkg.manifest_sha256,
            &SaveLimits::new(2, 1024 * 1024)
        )),
        codes::MANIFEST_LIMIT_EXCEEDED
    );
    assert_eq!(
        error_code(verify_package(
            &pkg.manifest_bytes,
            &pkg.archive_path,
            &pkg.manifest_sha256,
            &SaveLimits::new(100, 1024)
        )),
        codes::MANIFEST_LIMIT_EXCEEDED
    );
    assert_eq!(
        error_code(verify_package(
            &pkg.manifest_bytes,
            &pkg.archive_path,
            &pkg.manifest_sha256,
            &SaveLimits::default().with_manifest_bytes(16)
        )),
        codes::MANIFEST_TOO_LARGE
    );
    let staging = base.join("stage-over-limit");
    assert_eq!(
        error_code(stage_package(
            &pkg.manifest_bytes,
            &pkg.archive_path,
            &pkg.manifest_sha256,
            &staging,
            &SaveLimits::new(2, 1024 * 1024)
        )),
        codes::MANIFEST_LIMIT_EXCEEDED
    );
    if staging.exists() {
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    }

    // 正常上限下 stage 结果文件指纹全部匹配。
    assert_eq!(staged_ok.manifest.files.len(), 3);
}

#[test]
fn forged_manifest_structures_are_rejected() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    write_file(&source.join("a.bin"), b"abc");
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-forge", &roots, &limits);

    let mut manifest = pkg.manifest.clone();
    manifest.archive.path = "../save.zip".to_owned();
    let bytes = manifest_to_bytes(&manifest).unwrap();
    assert_eq!(
        error_code(parse_manifest(&bytes, &limits)),
        codes::MANIFEST_INVALID
    );

    let mut manifest = pkg.manifest.clone();
    manifest.files[0].path = "../escape.txt".to_owned();
    let bytes = manifest_to_bytes(&manifest).unwrap();
    assert_eq!(
        error_code(parse_manifest(&bytes, &limits)),
        codes::MANIFEST_INVALID
    );

    let mut manifest = pkg.manifest.clone();
    manifest.files.push(manifest.files[0].clone());
    let bytes = manifest_to_bytes(&manifest).unwrap();
    assert_eq!(
        error_code(parse_manifest(&bytes, &limits)),
        codes::MANIFEST_DUPLICATE_ENTRY
    );

    let mut manifest = pkg.manifest.clone();
    manifest.schema_version = "2.0".to_owned();
    let bytes = manifest_to_bytes(&manifest).unwrap();
    assert_eq!(
        error_code(parse_manifest(&bytes, &limits)),
        codes::MANIFEST_SCHEMA_UNSUPPORTED
    );

    let mut manifest = pkg.manifest.clone();
    manifest.files[0].sha256 = "ABC".to_owned();
    let bytes = manifest_to_bytes(&manifest).unwrap();
    assert_eq!(
        error_code(parse_manifest(&bytes, &limits)),
        codes::MANIFEST_INVALID
    );

    // 未知字段也不接受（防止伪造扩展绕过）。
    let json = String::from_utf8(pkg.manifest_bytes.clone()).unwrap();
    let forged = json.replacen("{", "{\"absolutePath\":\"C:/secret\",", 1);
    assert_eq!(
        error_code(parse_manifest(forged.as_bytes(), &limits)),
        codes::MANIFEST_INVALID
    );
}

#[test]
fn archives_are_written_with_zip64_extra_fields() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    write_file(&source.join("a.bin"), &pattern(100, 4));
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-zip64", &roots, &limits);
    // 直接读第一个本地文件头：extra 里应包含 ZIP64 扩展字段 id 0x0001。
    let bytes = fs::read(&pkg.archive_path).unwrap();
    assert_eq!(&bytes[0..4], &[0x50, 0x4b, 0x03, 0x04]);
    let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
    let extra_len = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
    let extra = &bytes[30 + name_len..30 + name_len + extra_len];
    assert!(extra.windows(2).any(|pair| pair == [0x01, 0x00]));
    assert!(extra_len >= 20);
    let file = fs::File::open(&pkg.archive_path).unwrap();
    let archive = zip::ZipArchive::new(file).unwrap();
    assert_eq!(archive.len(), 1);
    verify_package(
        &pkg.manifest_bytes,
        &pkg.archive_path,
        &pkg.manifest_sha256,
        &limits,
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// 恢复事务
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TestHooks {
    fail_checkpoint: Option<(RestoreCheckpoint, usize)>,
    panic_checkpoint: Option<(RestoreCheckpoint, usize)>,
    fail_rollback_at: Option<usize>,
    events: Vec<String>,
}

impl RestoreHooks for TestHooks {
    fn checkpoint(&mut self, stage: RestoreCheckpoint, item: &RestoreItem) -> AppResult<()> {
        self.events.push(format!("{stage:?}:{}", item.index));
        if self.panic_checkpoint == Some((stage, item.index)) {
            panic!("simulated crash at {stage:?}:{}", item.index);
        }
        if self.fail_checkpoint == Some((stage, item.index)) {
            return Err(ApiError::new(
                "INJECTED_FAILURE",
                "injected checkpoint failure",
                "RETRY",
            ));
        }
        Ok(())
    }

    fn rollback_checkpoint(&mut self, index: usize) -> AppResult<()> {
        self.events.push(format!("Rollback:{index}"));
        if self.fail_rollback_at == Some(index) {
            return Err(ApiError::new(
                "INJECTED_ROLLBACK_FAILURE",
                "injected rollback interruption",
                "RETRY",
            ));
        }
        Ok(())
    }
}

struct RestoreFixture {
    fixture: TempDir,
    staged: StagedSnapshot,
    target: PathBuf,
    old_a: Vec<u8>,
    old_b: Vec<u8>,
    new_a: Vec<u8>,
    new_b: Vec<u8>,
    new_c: Vec<u8>,
}

fn restore_fixture(name: &str) -> RestoreFixture {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    let new_a = pattern(300, 1);
    let new_b = pattern(400, 2);
    let new_c = pattern(500, 3);
    write_file(&source.join("a.txt"), &new_a);
    write_file(&source.join("b.txt"), &new_b);
    write_file(&source.join("c.txt"), &new_c);
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, &format!("snap-{name}"), &roots, &limits);
    let staged = staged_of(base, &format!("snap-{name}"), &pkg, &limits);
    let target = base.join("target");
    let old_a = pattern(310, 21);
    let old_b = pattern(410, 22);
    write_file(&target.join("a.txt"), &old_a);
    write_file(&target.join("b.txt"), &old_b);
    write_file(&target.join("obsolete.txt"), b"obsolete local file");
    RestoreFixture {
        fixture,
        staged,
        target,
        old_a,
        old_b,
        new_a,
        new_b,
        new_c,
    }
}

#[test]
fn preview_shows_diff_and_execute_replaces_only_the_registered_root() {
    let case = restore_fixture("diff");
    let base = case.fixture.path();
    let outside = base.join("outside.txt");
    write_file(&outside, b"not inside the registered root");
    let targets = vec![RestoreTarget::new("root-a", &case.target)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(plan.create_files, 1, "c.txt");
    assert_eq!(plan.replace_files, 2, "a.txt, b.txt");
    assert_eq!(plan.delete_files, 1, "obsolete.txt");
    assert_eq!(plan.unchanged_files, 0);
    assert_eq!(plan.restore_bytes, 1200);
    let actions: Vec<(String, RestoreAction)> = plan
        .items
        .iter()
        .map(|item| (item.path.clone(), item.action))
        .collect();
    assert!(actions.contains(&("c.txt".to_owned(), RestoreAction::Create)));
    assert!(actions.contains(&("a.txt".to_owned(), RestoreAction::Replace)));
    assert!(actions.contains(&("obsolete.txt".to_owned(), RestoreAction::Delete)));

    // 预览后目标没变，执行成功。
    let outcome = execute_restore(&plan, &case.staged, &base.join("rollback")).unwrap();
    assert_eq!(outcome.restored_files, 3);
    assert_eq!(outcome.created_files, 1);
    assert_eq!(outcome.replaced_files, 2);
    assert_eq!(outcome.deleted_files, 1);
    assert_eq!(outcome.restored_bytes, 1200);
    assert_eq!(read_file(&case.target.join("a.txt")), case.new_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.new_b);
    assert_eq!(read_file(&case.target.join("c.txt")), case.new_c);
    assert!(!case.target.join("obsolete.txt").exists());
    assert_eq!(read_file(&outside), b"not inside the registered root");
    assert_eq!(outcome.backups.len(), 3);
    for backup in &outcome.backups {
        assert!(backup.backup.is_file());
        let kept = read_file(&backup.backup);
        assert!(kept == case.old_a || kept == case.old_b || kept == b"obsolete local file");
    }
    assert_eq!(
        inspect_restore_journal(&base.join("rollback"))
            .unwrap()
            .state,
        RestoreJournalState::Committed
    );
}

#[test]
fn stale_plan_is_rejected_without_touching_targets() {
    let case = restore_fixture("stale");
    let base = case.fixture.path();
    let targets = vec![RestoreTarget::new("root-a", &case.target)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    let changed = b"changed after preview";
    write_file(&case.target.join("a.txt"), changed);
    let code = error_code(execute_restore(&plan, &case.staged, &base.join("rb-stale")));
    assert_eq!(code, codes::RESTORE_PLAN_STALE);
    assert_eq!(read_file(&case.target.join("a.txt")), changed);
    assert_eq!(read_file(&case.target.join("b.txt")), case.old_b);
    assert!(case.target.join("obsolete.txt").exists());
    assert!(!case.target.join("c.txt").exists());
}

#[test]
fn failure_midway_rolls_back_in_reverse_and_restores_original_bytes() {
    let case = restore_fixture("rollback");
    let base = case.fixture.path();
    let targets = vec![RestoreTarget::new("root-a", &case.target)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    // 顺序：a(Replace,0) b(Replace,1) c(Create,2) obsolete(Delete,3)
    let by_path: Vec<&str> = plan.items.iter().map(|item| item.path.as_str()).collect();
    assert_eq!(by_path, ["a.txt", "b.txt", "c.txt", "obsolete.txt"]);
    let mut hooks = TestHooks {
        fail_checkpoint: Some((RestoreCheckpoint::AfterApplied, 1)),
        ..Default::default()
    };
    let result = execute_restore_with_hooks(&plan, &case.staged, &base.join("rb"), &mut hooks);
    let error = match result {
        Ok(_) => panic!("expected injected failure"),
        Err(error) => error,
    };
    assert_eq!(error.code, "INJECTED_FAILURE");
    assert!(error.message.contains("回滚"));
    // 逆序回滚日志：b(1) 再 a(0)；c(2) 未执行，不出现回滚。
    let rollback_events: Vec<&String> = hooks
        .events
        .iter()
        .filter(|event| event.starts_with("Rollback:"))
        .collect();
    assert_eq!(rollback_events, ["Rollback:1", "Rollback:0"]);
    // 原文件字节恢复；第三个文件未创建；多余文件也恢复。
    assert_eq!(read_file(&case.target.join("a.txt")), case.old_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.old_b);
    assert!(!case.target.join("c.txt").exists());
    assert_eq!(
        read_file(&case.target.join("obsolete.txt")),
        b"obsolete local file"
    );
    let summary = inspect_restore_journal(&base.join("rb")).unwrap();
    assert_eq!(summary.state, RestoreJournalState::RolledBack);
    assert!(!summary.committed);
    // 旧内容副本保留在回滚区。
    let backups = fs::read_dir(base.join("rb").join("backup"))
        .unwrap()
        .count();
    assert!(
        backups >= 2,
        "backup copies kept for the two replaced originals"
    );
    // 无临时文件残留。
    let leftovers: Vec<String> = fs::read_dir(&case.target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".ghr-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary files must be cleaned: {leftovers:?}"
    );
}

#[test]
fn multi_root_failure_rolls_back_earlier_roots_too() {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let first_fixture = TempDir::new().unwrap();
    let second_fixture = TempDir::new().unwrap();
    let source_one = first_fixture.path().join("source");
    let source_two = second_fixture.path().join("source");
    write_file(&source_one.join("one.txt"), b"new root one");
    write_file(&source_two.join("two.txt"), b"new root two");
    let roots = vec![
        dir_root("root-one", &source_one),
        dir_root("root-two", &source_two),
    ];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-multi", &roots, &limits);
    let staged = staged_of(base, "snap-multi", &pkg, &limits);
    let target_one = first_fixture.path().join("target");
    let target_two = second_fixture.path().join("target");
    write_file(&target_one.join("one.txt"), b"old root one");
    write_file(&target_two.join("two.txt"), b"old root two");
    let targets = vec![
        RestoreTarget::new("root-one", &target_one),
        RestoreTarget::new("root-two", &target_two),
    ];
    let plan = preview_restore(&staged, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(plan.replace_files, 2);
    let mut hooks = TestHooks {
        fail_checkpoint: Some((RestoreCheckpoint::AfterApplied, 1)),
        ..Default::default()
    };
    let result = execute_restore_with_hooks(&plan, &staged, &base.join("rb-multi"), &mut hooks);
    assert!(result.is_err());
    // 两个根（模拟两卷/两目录）都恢复原字节。
    assert_eq!(read_file(&target_one.join("one.txt")), b"old root one");
    assert_eq!(read_file(&target_two.join("two.txt")), b"old root two");
    let rollback_events: Vec<&String> = hooks
        .events
        .iter()
        .filter(|event| event.starts_with("Rollback:"))
        .collect();
    assert_eq!(rollback_events, ["Rollback:1", "Rollback:0"]);
}

#[test]
fn interrupted_rollback_is_recoverable_and_recover_restores_original_bytes() {
    let case = restore_fixture("interrupted");
    let base = case.fixture.path();
    let targets = vec![RestoreTarget::new("root-a", &case.target)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    let mut hooks = TestHooks {
        fail_checkpoint: Some((RestoreCheckpoint::AfterApplied, 1)),
        fail_rollback_at: Some(1),
        ..Default::default()
    };
    let rollback_dir = base.join("rb-interrupted");
    let error = match execute_restore_with_hooks(&plan, &case.staged, &rollback_dir, &mut hooks) {
        Ok(_) => panic!("expected rollback failure"),
        Err(error) => error,
    };
    assert_eq!(error.code, codes::RESTORE_ROLLBACK_FAILED);
    assert!(error.message.contains("recover_restore"));
    // 回滚被中断：文件仍是新内容（未被悄悄标记为成功），日志与备份保留。
    assert_eq!(read_file(&case.target.join("a.txt")), case.new_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.new_b);
    assert_eq!(
        inspect_restore_journal(&rollback_dir).unwrap().state,
        RestoreJournalState::RollbackIncomplete
    );
    assert!(rollback_dir.join("restore-journal.jsonl").is_file());
    assert!(rb_backup_exists(&rollback_dir));

    // 重启后的恢复入口：继续逆序回滚。
    let recovery = recover_restore(&rollback_dir).unwrap();
    assert!(recovery.rollback_complete);
    assert!(!recovery.already_committed);
    assert_eq!(read_file(&case.target.join("a.txt")), case.old_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.old_b);
    assert!(!case.target.join("c.txt").exists());
    assert_eq!(
        read_file(&case.target.join("obsolete.txt")),
        b"obsolete local file"
    );
    assert_eq!(
        inspect_restore_journal(&rollback_dir).unwrap().state,
        RestoreJournalState::RolledBack
    );
    let second = recover_restore(&rollback_dir).unwrap();
    assert!(second.already_rolled_back);
}

fn rb_backup_exists(rollback_dir: &Path) -> bool {
    fs::read_dir(rollback_dir.join("backup"))
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

#[test]
fn simulated_crash_after_apply_is_recovered_from_journal() {
    let case = restore_fixture("crash");
    let base = case.fixture.path();
    let targets = vec![RestoreTarget::new("root-a", &case.target)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    let rollback_dir = base.join("rb-crash");
    let mut hooks = TestHooks {
        panic_checkpoint: Some((RestoreCheckpoint::AfterApplied, 0)),
        ..Default::default()
    };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        execute_restore_with_hooks(&plan, &case.staged, &rollback_dir, &mut hooks)
    }));
    assert!(outcome.is_err(), "simulated crash must panic");
    // 崩溃时第一条已替换为快照内容，第二条未动；没有提交标记。
    assert_eq!(read_file(&case.target.join("a.txt")), case.new_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.old_b);
    assert_eq!(
        inspect_restore_journal(&rollback_dir).unwrap().state,
        RestoreJournalState::Applying
    );
    let recovery = recover_restore(&rollback_dir).unwrap();
    assert!(recovery.rollback_complete);
    assert_eq!(read_file(&case.target.join("a.txt")), case.old_a);
    assert_eq!(read_file(&case.target.join("b.txt")), case.old_b);
    assert!(!case.target.join("c.txt").exists());
    assert_eq!(
        read_file(&case.target.join("obsolete.txt")),
        b"obsolete local file"
    );
}

#[test]
fn merge_strategy_leaves_unregistered_files_alone() {
    let case = restore_fixture("merge");
    let base = case.fixture.path();
    let targets = vec![RestoreTarget::new("root-a", &case.target)
        .with_directory_strategy(DirectoryStrategy::Merge)];
    let plan = preview_restore(&case.staged, &targets, DirectoryStrategy::Replace).unwrap();
    assert_eq!(plan.delete_files, 0, "merge never deletes extras");
    assert_eq!(plan.replace_files, 2);
    assert_eq!(plan.create_files, 1);
    execute_restore(&plan, &case.staged, &base.join("rb-merge")).unwrap();
    assert_eq!(
        read_file(&case.target.join("obsolete.txt")),
        b"obsolete local file"
    );
    assert_eq!(read_file(&case.target.join("a.txt")), case.new_a);
    assert_eq!(read_file(&case.target.join("c.txt")), case.new_c);
}

// ---------------------------------------------------------------------------
// 清空 / 撤销 / 验证后释放
// ---------------------------------------------------------------------------

fn clear_fixture() -> (TempDir, PathBuf, Vec<SaveRoot>) {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    write_file(&source.join("one.sav"), b"first save bytes");
    write_file(&source.join("存档").join("二.dat"), b"second save bytes");
    write_file(&source.join("empty.sav"), b"");
    let roots = vec![dir_root("root-a", &source)];
    (fixture, source, roots)
}

#[test]
fn clear_local_backs_up_then_undo_clear_restores_exact_bytes() {
    let (fixture, source, roots) = clear_fixture();
    let base = fixture.path();
    let recovery_root = base.join("recovery");
    let limits = SaveLimits::default();
    let result = clear_local(&roots, &recovery_root, &limits, &mut AllowProbe).unwrap();
    assert!(result.token.as_str().starts_with("ghrec-"));
    assert_eq!(result.cleared_files, 3);
    assert_eq!(result.cleared_bytes, 16 + 17);
    assert!(!source.join("one.sav").exists());
    assert!(!source.join("存档").join("二.dat").exists());
    assert!(result.backup_dir.join("recovery.json").is_file());

    let undo = undo_clear(&recovery_root, &result.token).unwrap();
    assert_eq!(undo.restored_files, 3);
    assert_eq!(undo.restored_bytes, result.cleared_bytes);
    assert_eq!(undo.already_present_files, 0);
    assert_eq!(read_file(&source.join("one.sav")), b"first save bytes");
    assert_eq!(
        read_file(&source.join("存档").join("二.dat")),
        b"second save bytes"
    );
    assert_eq!(read_file(&source.join("empty.sav")), Vec::<u8>::new());

    // 幂等：再次撤销只统计已存在文件，不重复写入。
    let again = undo_clear(&recovery_root, &result.token).unwrap();
    assert_eq!(again.restored_files, 0);
    assert_eq!(again.already_present_files, 3);
}

#[test]
fn undo_clear_rejects_foreign_token_and_never_overwrites_new_progress() {
    let (fixture, source, roots) = clear_fixture();
    let base = fixture.path();
    let recovery_root = base.join("recovery");
    let limits = SaveLimits::default();
    let result = clear_local(&roots, &recovery_root, &limits, &mut AllowProbe).unwrap();

    // 格式合法但不是本包的令牌：找不到恢复包。
    let foreign = RecoveryToken::generate();
    assert_eq!(
        error_code(undo_clear(&recovery_root, &foreign)),
        codes::RECOVERY_BUNDLE_NOT_FOUND
    );
    assert!(matches!(RecoveryToken::parse("ghrec-not-a-token"), Err(_)));
    assert!(matches!(
        RecoveryToken::parse("../ghrec-00000000-0000-4000-8000-000000000000"),
        Err(_)
    ));

    // 清空后出现新进度：整体拒绝，新内容与已清空状态都不被改动。
    write_file(&source.join("one.sav"), b"brand new progress");
    let code = error_code(undo_clear(&recovery_root, &result.token));
    assert_eq!(code, codes::UNDO_CLEAR_TARGET_CHANGED);
    assert_eq!(read_file(&source.join("one.sav")), b"brand new progress");
    assert!(
        !source.join("存档").join("二.dat").exists(),
        "prevalidation prevents partial undo"
    );
}

#[test]
fn clear_local_keeps_originals_when_occupied() {
    let (fixture, source, roots) = clear_fixture();
    let base = fixture.path();
    let recovery_root = base.join("recovery");
    let limits = SaveLimits::default();
    let error =
        clear_local(&roots, &recovery_root, &limits, &mut DenyAllOccupancyProbe).unwrap_err();
    assert_eq!(error.code, codes::CLEAR_FILE_OCCUPIED);
    assert_eq!(read_file(&source.join("one.sav")), b"first save bytes");
    assert_eq!(
        read_file(&source.join("存档").join("二.dat")),
        b"second save bytes"
    );
    // 预检失败清理掉未使用的恢复包。
    assert_eq!(fs::read_dir(&recovery_root).unwrap().count(), 0);
}

fn evidence_for(pkg: &SnapshotPackage) -> VerifiedRemoteEvidence {
    VerifiedRemoteEvidence::from_external_readback(ExternalReadback {
        snapshot_id: pkg.manifest.snapshot_id.clone(),
        manifest_sha256: pkg.manifest_sha256.clone(),
        archive_sha256: pkg.archive_sha256.clone(),
        verified_at: "2026-12-25T12:30:00+08:00".to_owned(),
        total_bytes: pkg.manifest.total_bytes().unwrap(),
        files: pkg.manifest.files.clone(),
    })
    .unwrap()
}

fn release_fixture() -> (TempDir, Vec<SaveRoot>, SnapshotPackage) {
    let fixture = TempDir::new().unwrap();
    let base = fixture.path();
    let source = base.join("source");
    write_file(&source.join("a.sav"), &pattern(512, 1));
    write_file(&source.join("sub").join("b.sav"), &pattern(1024, 2));
    let roots = vec![dir_root("root-a", &source)];
    let limits = SaveLimits::default();
    let pkg = snap(base, "snap-release", &roots, &limits);
    (fixture, roots, pkg)
}

#[test]
fn remove_local_after_verified_deletes_only_when_evidence_and_fingerprints_match() {
    let (fixture, roots, pkg) = release_fixture();
    let source = fixture.path().join("source");
    let evidence = evidence_for(&pkg);
    let limits = SaveLimits::default();
    let result = remove_local_after_verified(&roots, &evidence, &limits, &mut AllowProbe).unwrap();
    assert_eq!(result.removed_files, 2);
    assert_eq!(result.removed_bytes, 1536);
    assert_eq!(result.matched_files, 2);
    assert!(!source.join("a.sav").exists());
    assert!(!source.join("sub").join("b.sav").exists());
}

#[test]
fn remove_local_after_verified_deletes_nothing_when_evidence_or_probe_is_untrusted() {
    let (fixture, roots, pkg) = release_fixture();
    let base = fixture.path();
    let source = base.join("source");
    let limits = SaveLimits::default();

    // 证据里某个文件摘要不对（结构仍合法）→ 逐项比对失败，删除数为 0。
    let mut bad = ExternalReadback {
        snapshot_id: pkg.manifest.snapshot_id.clone(),
        manifest_sha256: pkg.manifest_sha256.clone(),
        archive_sha256: pkg.archive_sha256.clone(),
        verified_at: "2026-12-25T12:30:00+08:00".to_owned(),
        total_bytes: pkg.manifest.total_bytes().unwrap(),
        files: pkg.manifest.files.clone(),
    };
    bad.files[0].sha256 = "0".repeat(64);
    let bad_evidence = VerifiedRemoteEvidence::from_external_readback(bad).unwrap();
    assert_eq!(
        error_code(remove_local_after_verified(
            &roots,
            &bad_evidence,
            &limits,
            &mut AllowProbe
        )),
        codes::REMOVE_EVIDENCE_MISMATCH
    );
    assert!(source.join("a.sav").is_file());
    assert!(source.join("sub").join("b.sav").is_file());

    // 证据结构不合法（摘要不是 64 位小写）在构造时即拒绝。
    let mut malformed = ExternalReadback {
        snapshot_id: pkg.manifest.snapshot_id.clone(),
        manifest_sha256: pkg.manifest_sha256.clone(),
        archive_sha256: "XYZ".to_owned(),
        verified_at: "2026-12-25T12:30:00+08:00".to_owned(),
        total_bytes: pkg.manifest.total_bytes().unwrap(),
        files: pkg.manifest.files.clone(),
    };
    malformed.total_bytes = 999_999;
    assert!(VerifiedRemoteEvidence::from_external_readback(malformed).is_err());

    // 证据正确但本地源已变化（新进度）→ 保留，删除数为 0。
    let evidence = evidence_for(&pkg);
    write_file(&source.join("a.sav"), b"new local progress");
    assert_eq!(
        error_code(remove_local_after_verified(
            &roots,
            &evidence,
            &limits,
            &mut AllowProbe
        )),
        codes::REMOVE_EVIDENCE_MISMATCH
    );
    assert_eq!(read_file(&source.join("a.sav")), b"new local progress");
    assert!(source.join("sub").join("b.sav").is_file());

    // 恢复原内容后，占用假设为假 → 仍然一个也不删。
    write_file(&source.join("a.sav"), &pattern(512, 1));
    assert_eq!(
        error_code(remove_local_after_verified(
            &roots,
            &evidence,
            &limits,
            &mut DenyAllOccupancyProbe
        )),
        codes::REMOVE_FILE_OCCUPIED
    );
    assert!(source.join("a.sav").is_file());
    assert!(source.join("sub").join("b.sav").is_file());

    // 证据缺少一个文件（结构自洽）→ 文件数不一致，删除数为 0。
    let mut fewer = ExternalReadback {
        snapshot_id: pkg.manifest.snapshot_id.clone(),
        manifest_sha256: pkg.manifest_sha256.clone(),
        archive_sha256: pkg.archive_sha256.clone(),
        verified_at: "2026-12-25T12:30:00+08:00".to_owned(),
        total_bytes: pkg.manifest.files[0].size,
        files: vec![pkg.manifest.files[0].clone()],
    };
    fewer.files[0] = pkg.manifest.files[0].clone();
    let fewer_evidence = VerifiedRemoteEvidence::from_external_readback(fewer).unwrap();
    assert_eq!(
        error_code(remove_local_after_verified(
            &roots,
            &fewer_evidence,
            &limits,
            &mut AllowProbe
        )),
        codes::REMOVE_EVIDENCE_MISMATCH
    );
    assert!(source.join("a.sav").is_file());
    assert!(source.join("sub").join("b.sav").is_file());
}
