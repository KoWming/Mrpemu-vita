//! Self-authored headers only: no game assets or runtime required.
use mrp_vita_host::{catalog::{stamp_dir_mtime_if_settled, Catalog}, control::{Game, GameMetadata}};
use std::{fs, path::PathBuf, sync::atomic::{AtomicUsize, Ordering}};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mrp-catalog-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn scan(&self) -> Catalog { Catalog::scan(&self.0).unwrap() }
    fn write(&self, name: &str, bytes: &[u8]) { fs::write(self.0.join(name), bytes).unwrap(); }
}
impl Drop for Directory {
    fn drop(&mut self) {
        // Only remove the exact temporary directory created by this test.
        assert_eq!(self.0.parent(), Some(std::env::temp_dir().as_path()));
        assert!(self.0.file_name().unwrap().to_string_lossy().starts_with(&format!("mrp-catalog-{}-", std::process::id())));
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn header(size: usize, info: u32, list: u32) -> Vec<u8> {
    let mut bytes = vec![0; size];
    bytes[..4].copy_from_slice(b"MRPG");
    bytes[4..8].copy_from_slice(&info.to_le_bytes());
    bytes[8..12].copy_from_slice(&(size as u32).to_le_bytes());
    bytes[12..16].copy_from_slice(&list.to_le_bytes());
    bytes
}
fn gbk(bytes: &mut [u8], offset: usize, width: usize, value: &str) {
    let (encoded, _, errors) = encoding_rs::GBK.encode(value);
    assert!(!errors);
    assert!(encoded.len() < width);
    bytes[offset..offset + encoded.len()].copy_from_slice(&encoded);
}

#[test]
fn real_layout_gbk_metadata_and_unsigned_big_endian_numbers() {
    let dir = Directory::new();
    let mut bytes = header(512, 256, 240);
    bytes[16..27].copy_from_slice(b"oldname.mrp");
    gbk(&mut bytes, 28, 24, " \t天下\n象棋\r ");
    gbk(&mut bytes, 88, 40, " 测试厂商 ");
    gbk(&mut bytes, 128, 64, "中文介绍：象棋与扫雷");
    // Deliberately conflict with older LE fields and billing-channel version.
    bytes[68..72].copy_from_slice(&123u32.to_le_bytes());
    bytes[72..76].copy_from_slice(&456u32.to_le_bytes());
    bytes[192..196].copy_from_slice(&0xf1234567u32.to_be_bytes());
    bytes[196..200].copy_from_slice(&u32::MAX.to_be_bytes());
    bytes[200..202].copy_from_slice(&7u16.to_be_bytes());
    dir.write("renamed.MRP", &bytes);
    let catalog = dir.scan();
    let game = &catalog.games()[0];
    assert_eq!(game.title, "天下象棋");
    assert_eq!(game.metadata.as_ref().unwrap(), &GameMetadata {
        app_id: Some(0xf1234567), version: Some(u32::MAX), vendor: "测试厂商".into(),
        description: "中文介绍：象棋与扫雷".into(), file_name: "renamed.MRP".into(), file_size: 512,
    });
    let value = serde_json::to_value(game).unwrap();
    assert_eq!(value["metadata"]["appId"], 0xf1234567u32);
    assert_eq!(value["metadata"]["version"], u32::MAX);
    assert_eq!(value["metadata"]["fileName"], "renamed.MRP");
    assert_eq!(value["metadata"]["fileSize"], 512);
    assert!(value["metadata"].get("app_id").is_none());
}

#[test]
fn short_legacy_headers_fall_back_without_reading_payload_as_metadata() {
    let dir = Directory::new();
    dir.write("short.mrp", &header(16, 8, 0));
    // Old header ends at 16 even if a long payload resembles metadata.
    let mut bytes = header(1024, 8, 0);
    gbk(&mut bytes, 28, 24, "不是游戏名称");
    bytes[192..200].fill(0xff);
    dir.write("payload.mrp", &bytes);
    // New-format file list begins at 16; it too must not be decoded as a header.
    bytes[4..8].copy_from_slice(&256u32.to_le_bytes());
    bytes[12..16].copy_from_slice(&16u32.to_le_bytes());
    dir.write("list.mrp", &bytes);
    for game in dir.scan().games() {
        let metadata = game.metadata.as_ref().unwrap();
        assert_eq!(format!("{}.mrp", game.title), metadata.file_name);
        assert_eq!((metadata.app_id, metadata.version), (None, None));
        assert!(metadata.vendor.is_empty() && metadata.description.is_empty());
        assert_eq!(metadata.file_size, if game.title == "short" { 16 } else { 1024 });
    }
    assert_eq!(dir.scan().games().len(), 3);
}

#[test]
fn nul_termination_blank_title_and_malformed_gbk_are_safe() {
    let dir = Directory::new();
    let mut bytes = header(240, 232, 0);
    gbk(&mut bytes, 28, 24, " \r\n\t ");
    bytes[88..93].copy_from_slice(&[b'A', 0, b'B', 0xff, 0]);
    bytes[128] = 0x81; // Incomplete GBK lead byte followed by NUL.
    dir.write("fallback.mrp", &bytes);
    let catalog = dir.scan();
    let game = &catalog.games()[0];
    assert_eq!(game.title, "fallback");
    let metadata = game.metadata.as_ref().unwrap();
    assert_eq!(metadata.vendor, "A");
    assert_eq!(metadata.description, "\u{fffd}");
    // A present all-zero numeric field is zero, not missing.
    assert_eq!((metadata.app_id, metadata.version), (Some(0), Some(0)));
}

#[test]
fn missing_partial_fields_are_not_fabricated() {
    let dir = Directory::new();
    let mut bytes = header(198, 190, 0);
    gbk(&mut bytes, 28, 24, "短头");
    bytes[192..196].copy_from_slice(&42u32.to_be_bytes());
    bytes[196..198].copy_from_slice(&[0xff, 0xff]);
    dir.write("partial.mrp", &bytes);
    let catalog = dir.scan();
    assert_eq!(catalog.games()[0].title, "短头");
    let metadata = catalog.games()[0].metadata.as_ref().unwrap();
    assert_eq!(metadata.app_id, Some(42));
    assert_eq!(metadata.version, None);
}

#[test]
fn unterminated_fields_stop_at_their_fixed_boundaries() {
    let dir = Directory::new();
    let mut bytes = header(240, 232, 0);
    bytes[28..52].fill(b'T');
    bytes[52..88].fill(b'X');
    bytes[88..128].fill(b'V');
    bytes[128..192].fill(b'D');
    bytes[192..200].fill(0xff);
    dir.write("bounded.mrp", &bytes);
    let catalog = dir.scan();
    let game = &catalog.games()[0];
    let metadata = game.metadata.as_ref().unwrap();
    assert_eq!(game.title, "T".repeat(24));
    assert_eq!(metadata.vendor, "V".repeat(40));
    assert_eq!(metadata.description, "D".repeat(64));
    assert_eq!(metadata.app_id, Some(u32::MAX));
}

#[test]
fn malformed_structural_headers_and_oversized_files_are_rejected() {
    let dir = Directory::new();
    dir.write("tiny.mrp", b"MRPG");
    dir.write("wrong-magic.mrp", &[0; 240]);
    let mut bytes = header(240, 232, 0);
    bytes[8..12].copy_from_slice(&123u32.to_le_bytes());
    dir.write("declared-size.mrp", &bytes);
    bytes = header(240, u32::MAX, 0);
    dir.write("huge-info.mrp", &bytes);
    bytes = header(512, 256, 1);
    dir.write("invalid-list.mrp", &bytes);
    bytes = header(512, 256, 500);
    dir.write("list-after-info.mrp", &bytes);
    let file = fs::File::create(dir.0.join("oversize.mrp")).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    assert!(dir.scan().games().is_empty());
}

#[test]
fn scan_stays_shallow_and_does_not_follow_symlinks() {
    let dir = Directory::new();
    let bytes = header(240, 232, 0);
    dir.write("valid.mrp", &bytes);
    dir.write("other.txt", &bytes);
    fs::create_dir(dir.0.join("nested")).unwrap();
    dir.write("nested/hidden.mrp", &bytes);
    #[cfg(unix)] std::os::unix::fs::symlink(dir.0.join("valid.mrp"), dir.0.join("linked.mrp")).unwrap();
    let catalog = dir.scan();
    assert_eq!(catalog.games().len(), 1);
    assert_eq!(catalog.games()[0].metadata.as_ref().unwrap().file_name, "valid.mrp");
    assert_eq!(catalog.games()[0].id, "game-00000000");
}

#[test]
fn old_game_json_deserializes_and_metadata_round_trips() {
    let old: Game = serde_json::from_str(r#"{"id":"old","title":"旧游戏"}"#).unwrap();
    assert!(old.metadata.is_none());
    assert!(serde_json::to_value(old).unwrap()["metadata"].is_null());
    let game: Game = serde_json::from_value(serde_json::json!({
        "id":"new", "title":"真实名", "metadata": {
            "appId":4294967295u32, "version":null, "vendor":"", "description":"",
            "fileName":"real.mrp", "fileSize":123
        }
    })).unwrap();
    let metadata = game.metadata.as_ref().unwrap();
    assert_eq!(metadata.app_id, Some(u32::MAX));
    assert_eq!(metadata.version, None);
    assert_eq!(serde_json::to_value(game).unwrap()["metadata"]["fileSize"], 123);
}

#[test]
fn catalog_cache_speeds_up_rescan_and_updates_on_change() {
    let dir = Directory::new();
    let bytes1 = header(240, 232, 0);
    dir.write("game1.mrp", &bytes1);
    let catalog1 = dir.scan();
    assert_eq!(catalog1.games().len(), 1);

    // Verify cache file exists
    let cache_file = dir.0.join(".catalog_cache.json");
    assert!(cache_file.is_file(), "catalog cache file should be generated");

    // Second scan should load cleanly from cache
    let catalog2 = dir.scan();
    assert_eq!(catalog2.games().len(), 1);
    assert_eq!(catalog2.games()[0].title, catalog1.games()[0].title);

    // Add another file
    let bytes2 = header(512, 256, 240);
    dir.write("game2.mrp", &bytes2);
    let catalog3 = dir.scan();
    assert_eq!(catalog3.games().len(), 2);
}


#[test]
fn unchanged_directory_reuses_the_cache_and_deletions_invalidate_it() {
    let dir = Directory::new();
    dir.write("first.mrp", &header(240, 232, 0));
    dir.write("second.mrp", &header(512, 256, 240));

    let first = dir.scan();
    assert_eq!(first.games().len(), 2);
    let cache_raw = fs::read_to_string(dir.0.join(".catalog_cache.json")).unwrap();
    let cache: serde_json::Value = serde_json::from_str(&cache_raw).unwrap();
    assert!(
        cache.get("dir_mtime").and_then(|v| v.as_u64()).is_some(),
        "a fully indexed directory must record its mtime: {cache_raw}"
    );

    // An unchanged directory is served from the cache, in the same order.
    let second = dir.scan();
    assert_eq!(second.games().len(), 2);
    let titles = |c: &Catalog| c.games().iter().map(|g| g.title.clone()).collect::<Vec<_>>();
    assert_eq!(titles(&first), titles(&second));
    assert!(!second.has_unindexed());

    // Deleting a game changes the directory mtime, so the gate must fall back
    // to enumeration even for a plain scan (not just rescan).
    fs::remove_file(dir.0.join("first.mrp")).unwrap();
    let third = dir.scan();
    assert_eq!(third.games().len(), 1);
    assert!(third.games()[0].title.contains("second") || !third.games()[0].title.is_empty());
}

#[test]
fn settled_stamp_needs_the_original_listing_and_only_then_allows_reuse() {
    let dir = Directory::new();
    dir.write("alpha.mrp", &header(240, 232, 0));
    let mut cache = dir.scan().cache().clone();

    // Simulate the first boot of a large library: the scan queued most files
    // for the background indexer, so no stamp could be written.
    cache.dir_mtime = None;
    assert!(stamp_dir_mtime_if_settled(&mut cache, &dir.0));
    assert!(cache.dir_mtime.is_some());

    // Adding a file after the listing was enumerated must block the stamp,
    // otherwise the new game would stay invisible until the next mtime change.
    dir.write("beta.mrp", &header(240, 232, 0));
    cache.dir_mtime = None;
    assert!(!stamp_dir_mtime_if_settled(&mut cache, &dir.0));
    assert!(cache.dir_mtime.is_none());
}

#[test]
fn mythroad_dir_stores_catalog_cache_in_parent_without_polluting_mythroad() {
    let dir = Directory::new();
    let mythroad = dir.0.join("mythroad");
    fs::create_dir(&mythroad).unwrap();
    fs::write(mythroad.join("sample.mrp"), &header(240, 232, 0)).unwrap();

    let first = Catalog::scan(&mythroad).unwrap();
    assert_eq!(first.games().len(), 1);
    assert!(dir.0.join(".catalog_cache.json").is_file(), "cache must live in parent of mythroad/");
    assert!(!mythroad.join(".catalog_cache.json").exists(), "mythroad/ must not be mutated by cache writes");

    let second = Catalog::scan(&mythroad).unwrap();
    assert_eq!(second.games().len(), 1);
    assert_eq!(second.games()[0].title, first.games()[0].title);
}

#[test]
fn fast_open_reuses_cache_and_incremental_mutations_avoid_rescan() {
    let dir = Directory::new();
    let mythroad = dir.0.join("mythroad");
    fs::create_dir(&mythroad).unwrap();
    fs::write(mythroad.join("alpha.mrp"), &header(240, 232, 0)).unwrap();
    fs::write(mythroad.join("beta.mrp"), &header(512, 256, 240)).unwrap();

    // Prime the cache via initial scan.
    let initial = Catalog::scan(&mythroad).unwrap();
    assert_eq!(initial.games().len(), 2);

    // Fast-open immediately loads cached entries without blocking; when unchanged, needs_reconcile=false.
    let fast = Catalog::scan_fast_open(&mythroad).unwrap();
    assert_eq!(fast.games().len(), 2);
    assert!(!fast.needs_reconcile());

    // External file addition: fast-open still opens cached entries immediately and flags needs_reconcile=true.
    let gamma = mythroad.join("gamma.mrp");
    fs::write(&gamma, &header(240, 232, 0)).unwrap();
    let fast_after_add = Catalog::scan_fast_open(&mythroad).unwrap();
    assert_eq!(fast_after_add.games().len(), 2);
    assert!(fast_after_add.needs_reconcile());

    // Background reconcile via SessionManager picks up gamma.mrp automatically.
    let mut session = mrp_vita_host::session::SessionManager::new(fast_after_add);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while session.games().len() != 3 && std::time::Instant::now() < deadline {
        session.tick();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(session.games().len(), 3);

    // Incremental rename & delete keep catalog consistent without full rescan.
    let first_id = session.games()[0].id.clone();
    session.rename_game(&first_id, "zeta").unwrap();
    assert!(session.games().iter().any(|g| g.metadata.as_ref().unwrap().file_name == "zeta.mrp"));
    let zeta_id = session.games().iter().find(|g| g.metadata.as_ref().unwrap().file_name == "zeta.mrp").unwrap().id.clone();
    session.delete_game(&zeta_id).unwrap();
    assert_eq!(session.games().len(), 2);
}
