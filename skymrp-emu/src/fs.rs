/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug)]
enum FileLocation {
    Path(PathBuf),
}

#[derive(Debug)]
pub enum FsError {
    AccessDenied,
    AlreadyExist,
    DirectoryNotEmpty,
    DoesNotExist,
    InvalidParentDir,
    NonexistentParentDir,
    ReadonlyParentDir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsNodeType {
    File,
    Directory,
}

pub(crate) fn encode_guest_dir_entries<'a>(
    iter: impl Iterator<Item = (&'a str, FsNodeType)>,
) -> Vec<(Box<[u8]>, FsNodeType)> {
    let mut list: Vec<(Box<[u8]>, FsNodeType)> = iter
        .filter_map(|(name, kind)| {
            let (encoded, unmappable) = crate::encoding::utf8_to_gb_bytes_checked(name);
            if unmappable || encoded.len() >= crate::libc::dirent::MAXPATHLEN {
                log!("readdir: skipped name not representable in guest buffer: {name:?}");
                return None;
            }
            Some((encoded.into_owned().into_boxed_slice(), kind))
        })
        .collect();
    list.sort_by(|(a, _), (b, _)| {
        a.iter()
            .map(u8::to_ascii_lowercase)
            .cmp(b.iter().map(u8::to_ascii_lowercase))
            .then_with(|| a.cmp(b))
    });
    list
}

fn lookup_canonical_key<'a>(
    lower_index: &'a HashMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    let bytes = name.as_bytes();
    if bytes.len() <= 128 {
        let mut buf = [0u8; 128];
        for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
            *dst = b.to_ascii_lowercase();
        }
        // ASCII lowercasing only maps 0x41..=0x5A -> 0x61..=0x7A, preserving UTF-8 validity.
        let lower = unsafe { std::str::from_utf8_unchecked(&buf[..bytes.len()]) };
        return lower_index.get(lower).map(String::as_str);
    }
    let lower = name.to_ascii_lowercase();
    lower_index.get(&lower).map(String::as_str)
}

#[derive(Debug, Default)]
struct DirChildren {
    entries: HashMap<String, FsNode>,
    /// ASCII-lowercased name -> canonical key in `entries` for O(1) case-insensitive lookups.
    lower_index: HashMap<String, String>,
    /// Lazily cached, deterministically sorted GBK directory listing for `opendir`/`mr_findStart`.
    gbk_listing_cache: OnceLock<std::sync::Arc<[(Box<[u8]>, FsNodeType)]>>,
}

impl DirChildren {
    fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, name: String, node: FsNode) -> Option<FsNode> {
        self.gbk_listing_cache = OnceLock::new();
        let lower = name.to_ascii_lowercase();
        self.lower_index.entry(lower).or_insert_with(|| name.clone());
        self.entries.insert(name, node)
    }

    fn get_ci(&self, name: &str) -> Option<&FsNode> {
        if let Some(node) = self.entries.get(name) {
            return Some(node);
        }
        let canon = lookup_canonical_key(&self.lower_index, name)?;
        self.entries.get(canon)
    }

    fn get_ci_mut(&mut self, name: &str) -> Option<&mut FsNode> {
        if self.entries.contains_key(name) {
            return self.entries.get_mut(name);
        }
        let canon = lookup_canonical_key(&self.lower_index, name)?;
        self.entries.get_mut(canon)
    }

    fn remove_ci(&mut self, name: &str) -> Option<FsNode> {
        let key = if self.entries.contains_key(name) {
            name.to_owned()
        } else {
            lookup_canonical_key(&self.lower_index, name)?.to_owned()
        };
        let removed = self.entries.remove(&key);
        self.gbk_listing_cache = OnceLock::new();
        let lower = key.to_ascii_lowercase();
        if self.lower_index.get(&lower).is_some_and(|v| v == &key) {
            self.lower_index.remove(&lower);
            if let Some(alt) = self
                .entries
                .keys()
                .find(|k| k.eq_ignore_ascii_case(&key))
                .cloned()
            {
                self.lower_index.insert(lower, alt);
            }
        }
        removed
    }

    #[cfg(test)]
    fn contains_key(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    #[cfg(test)]
    fn get(&self, name: &str) -> Option<&FsNode> {
        self.entries.get(name)
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn keys(&self) -> std::collections::hash_map::Keys<'_, String, FsNode> {
        self.entries.keys()
    }

    fn iter(&self) -> std::collections::hash_map::Iter<'_, String, FsNode> {
        self.entries.iter()
    }

    fn gbk_listing(&self) -> std::sync::Arc<[(Box<[u8]>, FsNodeType)]> {
        std::sync::Arc::clone(self.gbk_listing_cache.get_or_init(|| {
            let list = encode_guest_dir_entries(self.entries.iter().map(|(name, node)| {
                (
                    name.as_str(),
                    match node {
                        FsNode::File { .. } => FsNodeType::File,
                        FsNode::Directory { .. } => FsNodeType::Directory,
                    },
                )
            }));
            std::sync::Arc::from(list)
        }))
    }
}

#[derive(Clone)]
struct ShallowDirSnapshot {
    modified: Option<std::time::SystemTime>,
    entries: std::sync::Arc<[(String, bool)]>,
    gbk_listing: std::sync::Arc<OnceLock<std::sync::Arc<[(Box<[u8]>, FsNodeType)]>>>,
}

static SHALLOW_DIR_CACHE: OnceLock<std::sync::Mutex<HashMap<PathBuf, ShallowDirSnapshot>>> =
    OnceLock::new();

fn normalize_host_cache_key(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix("ux0:data/") {
            return PathBuf::from(format!("ux0:/data/{rest}"));
        }
        let trimmed = s.trim_end_matches(['/', '\\']);
        if trimmed.len() != s.len() && !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    path.to_path_buf()
}

fn invalidate_shallow_dir_cache(host_dir: &Path) {
    let Some(lock) = SHALLOW_DIR_CACHE.get() else {
        return;
    };
    let key = normalize_host_cache_key(host_dir);
    let mut map = lock.lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&key);
}

/// Pre-populate the shallow host directory listing cache in the background so
/// launchers like `dsm_gm.mrp` open `/mythroad` in `<1 ms` on first run.
pub fn warm_host_dir_cache(host_dir: &Path) {
    let children = FsNode::load_host_dir_shallow(host_dir, true);
    let _ = children.gbk_listing();
}

/// Invalidate any cached shallow host directory snapshot (and optionally a removed/renamed
/// `.mrp` header entry) when the host UI mutates the games directory.
pub fn invalidate_host_dir_cache(host_dir: &Path, invalidated_mrp_name: Option<&str>) {
    invalidate_shallow_dir_cache(host_dir);
    if let Some(name) = invalidated_mrp_name {
        let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(global) = GLOBAL_MRP_HEADERS.get() {
            let key = normalize_host_cache_key(&mrp_header_cache_dir(host_dir));
            let mut map = global.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap_arc) = map.get_mut(&key) {
                std::sync::Arc::make_mut(snap_arc).remove_ci(name);
            }
        }
    }
}

#[derive(Debug)]
enum FsNode {
    File {
        location: FileLocation,
        writeable: bool,
    },
    Directory {
        children: OnceLock<DirChildren>,
        /// When `Some`, children are populated lazily from this host path on first
        /// access instead of crawling the entire `mythroad/` tree at game launch.
        lazy_source: Option<(PathBuf, bool)>,
        writeable: Option<PathBuf>,
    },
}
impl FsNode {
    fn build_children_from_snapshot(
        host_path: &Path,
        writeable: bool,
        entries: &[(String, bool)],
        shared_gbk: &OnceLock<std::sync::Arc<[(Box<[u8]>, FsNodeType)]>>,
    ) -> DirChildren {
        let mut children = DirChildren::new();
        children.entries.reserve(entries.len());
        children.lower_index.reserve(entries.len());
        for (name, is_dir) in entries {
            let child_path = host_path.join(name);
            let node = if *is_dir {
                FsNode::lazy_host_dir(child_path, writeable)
            } else {
                FsNode::File {
                    location: FileLocation::Path(child_path),
                    writeable,
                }
            };
            children.insert(name.clone(), node);
        }
        let gbk = shared_gbk.get_or_init(|| {
            let list = encode_guest_dir_entries(entries.iter().map(|(name, is_dir)| {
                (
                    name.as_str(),
                    if *is_dir {
                        FsNodeType::Directory
                    } else {
                        FsNodeType::File
                    },
                )
            }));
            std::sync::Arc::from(list)
        });
        let _ = children.gbk_listing_cache.set(std::sync::Arc::clone(gbk));
        children
    }

    fn load_host_dir_shallow(
        host_path: &Path,
        writeable: bool,
    ) -> DirChildren {
        let dir_mtime = std::fs::metadata(host_path).and_then(|m| m.modified()).ok();
        let cache_key = normalize_host_cache_key(host_path);
        if dir_mtime.is_some() {
            let cache = SHALLOW_DIR_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap) = guard.get(&cache_key) {
                if snap.modified == dir_mtime {
                    let entries = std::sync::Arc::clone(&snap.entries);
                    let shared_gbk = std::sync::Arc::clone(&snap.gbk_listing);
                    drop(guard);
                    return Self::build_children_from_snapshot(
                        host_path,
                        writeable,
                        &entries,
                        &shared_gbk,
                    );
                }
            }
        }

        let mut children = DirChildren::new();
        let entries = match std::fs::read_dir(host_path) {
            Ok(entries) => entries,
            Err(e) => {
                log!("FS: failed to read directory {host_path:?}: {e}");
                return children;
            }
        };
        let mut raw_snapshot: Vec<(String, bool)> = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    log!("FS: skipped unreadable directory entry in {host_path:?}: {e}");
                    continue;
                }
            };
            let raw_name = entry.file_name();
            let name = match raw_name.into_string() {
                Ok(name) => name,
                // A lossy replacement name cannot round-trip to this file and
                // may collide with a different real name. Do not invent aliases.
                Err(name) => {
                    log!("FS: skipped non-UTF-8 filename: {name:?}");
                    continue;
                }
            };

            // Hide emulator-internal catalog/header metadata from guest directory listings.
            if name == ".catalog_cache.json" || name == MRP_HEADER_CACHE_FILE {
                continue;
            }

            let child_path = entry.path();

            // Fast path for `.mrp` packages: Vita newlib's `dirent` has no `d_type`,
            // so `entry.file_type()` issues a slow `sceIoGetstat` per entry. Register
            // `.mrp` entries directly as files without stat'ing so launch stays instant
            // with 1,000+ games while launchers like `dsm_gm.mrp` still see every MRP.
            if name.len() >= 4
                && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".mrp")
            {
                raw_snapshot.push((name.clone(), false));
                children.insert(
                    name,
                    FsNode::File {
                        location: FileLocation::Path(child_path),
                        writeable,
                    },
                );
                continue;
            }

            let kind = match entry.file_type() {
                Ok(k) => k,
                Err(e) => {
                    log!("FS: skipped entry with unreadable file type {:?}: {e}", entry.path());
                    continue;
                }
            };

            // There is no support for symlinks within the virtual filesystem,
            // we treat a symlink as if it were a copy of the file it points to.
            let kind = if kind.is_symlink() {
                match std::fs::metadata(&child_path) {
                    Ok(m) => m.file_type(),
                    Err(_) => continue,
                }
            } else {
                kind
            };

            if kind.is_file() {
                raw_snapshot.push((name.clone(), false));
                children.insert(
                    name,
                    FsNode::File {
                        location: FileLocation::Path(child_path),
                        writeable,
                    },
                );
            } else if kind.is_dir() {
                raw_snapshot.push((name.clone(), true));
                // Subdirectories materialize lazily on first access so unpacked data
                // folders belonging to other games are never crawled on startup.
                children.insert(name, FsNode::lazy_host_dir(child_path, writeable));
            } else {
                log!("FS: skipped unsupported special file {:?}", child_path);
            }
        }

        if dir_mtime.is_some() {
            let shared_gbk = std::sync::Arc::new(OnceLock::new());
            if let Some(existing) = children.gbk_listing_cache.get() {
                let _ = shared_gbk.set(std::sync::Arc::clone(existing));
            }
            let cache = SHALLOW_DIR_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= 8 && !guard.contains_key(&cache_key) {
                guard.clear();
            }
            guard.insert(
                cache_key,
                ShallowDirSnapshot {
                    modified: dir_mtime,
                    entries: std::sync::Arc::from(raw_snapshot),
                    gbk_listing: shared_gbk,
                },
            );
        }
        children
    }

    fn lazy_host_dir(host_path: PathBuf, writeable: bool) -> Self {
        FsNode::Directory {
            children: OnceLock::new(),
            lazy_source: Some((host_path.clone(), writeable)),
            writeable: writeable.then_some(host_path),
        }
    }

    #[allow(dead_code)]
    fn from_host_dir(host_path: &Path, writeable: bool) -> Self {
        let map = OnceLock::new();
        let _ = map.set(Self::load_host_dir_shallow(host_path, writeable));
        FsNode::Directory {
            children: map,
            lazy_source: None,
            writeable: match writeable {
                true => Some(host_path.to_owned()),
                false => None,
            },
        }
    }

    fn dir() -> Self {
        let map = OnceLock::new();
        let _ = map.set(DirChildren::new());
        FsNode::Directory {
            children: map,
            lazy_source: None,
            writeable: None,
        }
    }

    fn dir_children(&self) -> Option<&DirChildren> {
        match self {
            FsNode::Directory {
                children,
                lazy_source,
                ..
            } => Some(children.get_or_init(|| {
                if let Some((path, writeable)) = lazy_source {
                    Self::load_host_dir_shallow(path, *writeable)
                } else {
                    DirChildren::new()
                }
            })),
            FsNode::File { .. } => None,
        }
    }

    fn dir_children_mut(&mut self) -> Option<(&mut DirChildren, &Option<PathBuf>)> {
        match self {
            FsNode::Directory {
                children,
                lazy_source,
                writeable,
            } => {
                if children.get().is_none() {
                    let loaded = if let Some((path, w)) = lazy_source {
                        Self::load_host_dir_shallow(path, *w)
                    } else {
                        DirChildren::new()
                    };
                    let _ = children.set(loaded);
                }
                Some((
                    children.get_mut().expect("directory children initialized"),
                    writeable,
                ))
            }
            FsNode::File { .. } => None,
        }
    }

    #[allow(dead_code)]
    fn with_child(mut self, name: &str, child: FsNode) -> Self {
        let (children, _) = self.dir_children_mut().expect("FsNode::with_child requires a directory");
        assert!(children.insert(String::from(name), child).is_none());
        self
    }
    #[allow(dead_code)]
    fn host_file(location: PathBuf) -> Self {
        FsNode::File {
            location: FileLocation::Path(location),
            writeable: false,
        }
    }
}

// Keep lookup names literal. Guessing that a valid Unicode filename is
// mojibake can select a different existing file, and cannot be made consistent
// with writes/deletes. Encoding belongs at the guest byte-string boundary.
fn find_child<'a>(children: &'a DirChildren, name: &str) -> Option<&'a FsNode> {
    children.get_ci(name)
}

#[cfg(test)]
mod literal_name_tests {
    use super::*;
    #[test] fn lookup_never_reinterprets_valid_unicode_as_other_filename() {
        let mut children = DirChildren::new();
        children.insert("中文".into(), FsNode::dir());
        let mojibake = crate::encoding::gb_to_utf8_string("中文".as_bytes()).into_owned();
        assert_ne!(mojibake, "中文");
        assert!(find_child(&children, &mojibake).is_none());
        assert!(find_child(&children, "中文").is_some());
        children.insert("Tank.nes".into(), FsNode::dir());
        assert!(find_child(&children, "tank.nes").is_some());
        assert!(find_child(&children, "TANK.NES").is_some());
        assert!(remove_child(&mut children, "TANK.NES").is_some());
        assert!(find_child(&children, "tank.nes").is_none());
    }

    #[test] fn lazy_host_subdirectories_only_load_on_access() {
        let base = std::env::temp_dir().join(format!("skymrp-lazy-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        let touched = mythroad.join("game_a");
        let untouched = mythroad.join("other_game");
        std::fs::create_dir_all(&touched).unwrap();
        std::fs::create_dir_all(&untouched).unwrap();
        std::fs::write(mythroad.join("active.mrp"), b"MRPG").unwrap();
        std::fs::write(mythroad.join("inactive.mrp"), b"MRPG").unwrap();
        std::fs::write(mythroad.join(".catalog_cache.json"), b"{}").unwrap();
        std::fs::write(mythroad.join(".mrp_headers.bin"), b"MRPHDR01\0\0\0\0").unwrap();
        std::fs::write(touched.join("Data.BIN"), b"hello").unwrap();
        std::fs::write(untouched.join("unused.dat"), b"world").unwrap();

        let (mut fs, _) = Fs::new(&mythroad.join("active.mrp"));

        // Verify sibling MRPs stay visible (for launchers like dsm_gm.mrp),
        // internal cache files stay hidden, and subdirectories start unmaterialized.
        let mr_node = fs.lookup_node(GuestPath::new("/mythroad")).unwrap();
        let mr_children = mr_node.dir_children().unwrap();
        assert!(mr_children.contains_key("active.mrp"));
        assert!(mr_children.contains_key("inactive.mrp"));
        assert!(!mr_children.contains_key(".catalog_cache.json"));
        assert!(!mr_children.contains_key(".mrp_headers.bin"));
        if let FsNode::Directory { children, .. } = mr_children.get("other_game").unwrap() {
            assert!(children.get().is_none(), "untouched sibling dir must stay lazy");
        } else {
            panic!("expected directory");
        }

        // Accessing a file inside game_a materializes game_a case-insensitively
        // while keeping other_game untouched.
        assert_eq!(fs.read(GuestPath::new("/mythroad/game_a/data.bin")).unwrap(), b"hello");
        if let FsNode::Directory { children, .. } = mr_children.get("other_game").unwrap() {
            assert!(children.get().is_none(), "sibling dir must remain unmaterialized");
        }

        // Removing a non-empty lazy dir must still detect its host contents.
        assert!(matches!(
            fs.remove(GuestPath::new("/mythroad/other_game")),
            Err(FsError::DirectoryNotEmpty)
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test] fn mythroad_root_stays_unmaterialized_until_enumeration() {
        let base = std::env::temp_dir().join(format!("skymrp-lazy-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        let subdir = mythroad.join("subdir");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::write(mythroad.join("active.mrp"), b"MRPGactive").unwrap();
        for i in 0..32 {
            std::fs::write(mythroad.join(format!("game_{i:03}.mrp")), b"MRPGother").unwrap();
        }
        std::fs::write(subdir.join("data.bin"), b"payload123").unwrap();
        std::fs::write(mythroad.join(".mrp_headers.bin"), b"MRPHDR01\0\0\0\0").unwrap();

        let (mut fs, guest_path) = Fs::new(&mythroad.join("active.mrp"));

        // Helper to inspect whether `/mythroad`'s OnceLock is still unmaterialized
        // without triggering `dir_children()`.
        let root_is_materialized = |fs: &Fs| -> bool {
            if let FsNode::Directory { children, .. } = &fs.root {
                let root_map = children.get().expect("top root dir is initialized");
                if let Some(FsNode::Directory { children: mr_children, .. }) = root_map.get("mythroad") {
                    return mr_children.get().is_some();
                }
            }
            panic!("missing /mythroad node");
        };

        assert!(!root_is_materialized(&fs), "Fs::new must NOT materialize /mythroad root");
        assert!(
            fs.mrp_header_cache.borrow().is_none(),
            "Fs::new must NOT eagerly load .mrp_headers.bin"
        );

        // Direct open/read/stat/write/mkdir/remove on exact-case paths keep /mythroad lazy!
        assert!(fs.exists(GuestPath::new("/mythroad/subdir/data.bin")));
        assert!(fs.is_file(GuestPath::new("active.mrp")));
        assert!(fs.is_dir(GuestPath::new("subdir")));
        assert_eq!(fs.read(GuestPath::new("subdir/data.bin")).unwrap(), b"payload123");
        assert!(
            fs.mrp_header_cache.borrow().is_none(),
            "non-.mrp reads must NOT load .mrp_headers.bin"
        );
        assert_eq!(fs.read(&guest_path).unwrap(), b"MRPGactive");
        assert!(
            fs.mrp_header_cache.borrow().is_some(),
            ".mrp read lazily loads .mrp_headers.bin"
        );
        assert!(
            !root_is_materialized(&fs),
            "direct open/read on active.mrp & subdir/data.bin must NOT materialize /mythroad"
        );

        // Creating a save file and subdir directly also keeps /mythroad lazy.
        fs.create_dir(GuestPath::new("save_dir")).unwrap();
        let mut wopts = GuestOpenOptions::new();
        wopts.write().create().truncate();
        let mut sf = fs.open_with_options(GuestPath::new("save_dir/slot0.sav"), wopts).unwrap();
        sf.write_all(b"save").unwrap();
        drop(sf);
        assert!(!root_is_materialized(&fs), "create_dir + create file must NOT materialize /mythroad");
        assert_eq!(fs.read(GuestPath::new("save_dir/slot0.sav")).unwrap(), b"save");
        fs.remove(GuestPath::new("save_dir/slot0.sav")).unwrap();
        fs.remove(GuestPath::new("save_dir")).unwrap();
        assert!(!root_is_materialized(&fs), "remove must NOT materialize /mythroad");

        // Enumeration (`opendir("")` -> `enumerate_with_types`) DOES materialize /mythroad
        // and lists all `.mrp` files identically while hiding internal metadata files.
        let names: HashSet<String> = fs
            .enumerate_with_types(GuestPath::new(""))
            .unwrap()
            .map(|(n, _)| n.to_owned())
            .collect();
        assert!(root_is_materialized(&fs), "enumeration must materialize /mythroad");
        assert!(names.contains("active.mrp"));
        assert!(names.contains("game_000.mrp"));
        assert!(names.contains("game_031.mrp"));
        assert!(names.contains("subdir"));
        assert!(!names.contains(".mrp_headers.bin"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test] fn case_insensitive_host_negative_lookup_keeps_mythroad_lazy() {
        let base = std::env::temp_dir().join(format!("skymrp-neg-lookup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        std::fs::create_dir_all(&mythroad).unwrap();
        std::fs::write(mythroad.join("active.mrp"), b"MRPGactive").unwrap();

        let (mut fs, _) = Fs::new(&mythroad.join("active.mrp"));
        fs.host_case_insensitive = true;

        let root_is_materialized = |fs: &Fs| -> bool {
            if let FsNode::Directory { children, .. } = &fs.root {
                let root_map = children.get().expect("top root dir is initialized");
                if let Some(FsNode::Directory { children: mr_children, .. }) = root_map.get("mythroad") {
                    return mr_children.get().is_some();
                }
            }
            panic!("missing /mythroad node");
        };

        assert!(!fs.exists(GuestPath::new("/mythroad/system/gb12.uc2")));
        assert!(!fs.is_file(GuestPath::new("nonexistent.sav")));
        assert!(fs.size(GuestPath::new("missing.dat")).is_err());
        let mut ro = GuestOpenOptions::new();
        ro.read().write();
        assert!(fs.open_with_options(GuestPath::new("missing_rw.dat"), ro).is_err());
        assert!(matches!(
            fs.remove(GuestPath::new("missing_rm.dat")),
            Err(FsError::DoesNotExist)
        ));
        assert!(
            !root_is_materialized(&fs),
            "missing-file probes on case-insensitive host FS must NOT materialize /mythroad"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test] fn mrp_header_cache_serves_prefix_without_reopen_and_streams_past_240() {
        let base = std::env::temp_dir().join(format!("skymrp-mrp-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        std::fs::create_dir_all(&mythroad).unwrap();
        let mut payload = vec![0u8; 512];
        payload[..4].copy_from_slice(b"MRPG");
        for (i, b) in payload.iter_mut().enumerate().skip(4) {
            *b = (i as u8).wrapping_mul(37).wrapping_add(11);
        }
        let mrp_path = mythroad.join("sample.mrp");
        std::fs::write(&mrp_path, &payload).unwrap();

        let (mut fs, guest_path) = Fs::new(&mrp_path);

        // 1st read-only open populates the 240-byte header cache.
        let mut ro = GuestOpenOptions::new();
        ro.read();
        let mut f1 = fs.open_with_options(&guest_path, ro).unwrap();
        let mut hdr1 = [0u8; MRP_HEADER_CACHE_LEN];
        f1.read_exact(&mut hdr1).unwrap();
        assert_eq!(&hdr1[..], &payload[..MRP_HEADER_CACHE_LEN]);
        drop(f1);

        // 2nd read-only open hits RAM cache: file handle stays None across header seek/End & read!
        let mut ro2 = GuestOpenOptions::new();
        ro2.read();
        let mut f2 = fs.open_with_options(&guest_path, ro2).unwrap();
        match &f2 {
            GuestFile::CachedPrefix(c) => assert!(c.file.is_none(), "cached hit must not open host file"),
            other => panic!("expected CachedPrefix, got {other:?}"),
        }
        assert_eq!(fs.size(&guest_path).unwrap(), 512);
        assert_eq!(f2.seek(SeekFrom::End(0)).unwrap(), 512);
        f2.seek(SeekFrom::Start(16)).unwrap();
        let mut slice = [0u8; 32];
        f2.read_exact(&mut slice).unwrap();
        assert_eq!(&slice[..], &payload[16..48]);
        match &f2 {
            GuestFile::CachedPrefix(c) => assert!(c.file.is_none(), "prefix seek+End+read must stay zero-syscall"),
            _ => unreachable!(),
        }

        // Reading past 240 bytes lazily opens the real host file and streams exact tail bytes.
        f2.seek(SeekFrom::Start(0)).unwrap();
        let mut full = Vec::new();
        f2.read_to_end(&mut full).unwrap();
        assert_eq!(full, payload);
        drop(f2);

        // Dropping Fs flushes `.mrp_headers.bin` into the parent directory of
        // `mythroad/` (avoiding bumping `mythroad/` mtime); a brand-new Fs
        // instance loads it on startup so even the VERY FIRST open & size() hit
        // RAM with zero individual `.mrp` opens!
        drop(fs);
        assert!(base.join(".mrp_headers.bin").is_file());
        assert!(!mythroad.join(".mrp_headers.bin").exists());
        let (mut fs_reloaded, _) = Fs::new(&mrp_path);
        let mut ro_reloaded = GuestOpenOptions::new();
        ro_reloaded.read();
        let f_pre = fs_reloaded.open_with_options(&guest_path, ro_reloaded).unwrap();
        match &f_pre {
            GuestFile::CachedPrefix(c) => {
                assert!(c.file.is_none(), "persisted .mrp_headers.bin must avoid host open on fresh Fs");
                assert_eq!(c.entry.file_size, 512);
            }
            other => panic!("expected CachedPrefix, got {other:?}"),
        }
        assert_eq!(fs_reloaded.size(&guest_path).unwrap(), 512);
        drop(f_pre);

        // Writing invalidates the cached header so subsequent reads observe updated bytes.
        let mut rw = GuestOpenOptions::new();
        rw.read().write();
        let mut wf = fs_reloaded.open_with_options(&guest_path, rw).unwrap();
        wf.write_all(b"NEW!").unwrap();
        drop(wf);
        let mut f3 = fs_reloaded.open(&guest_path).unwrap();
        let mut magic = [0u8; 4];
        f3.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"NEW!");
        drop(f3);
        drop(fs_reloaded);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_nested_parent_and_interleaved_mrp_headers_avoid_root_scan_and_midscan_flush() {
        let base = std::env::temp_dir().join(format!("skymrp-v115-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        std::fs::create_dir_all(&mythroad).unwrap();

        let mut hdr = vec![0u8; 300];
        hdr[..4].copy_from_slice(b"MRPG");
        std::fs::write(mythroad.join("cached.mrp"), &hdr).unwrap();
        std::fs::write(mythroad.join("uncached.mrp"), &hdr).unwrap();

        // Seed `.mrp_headers.bin` with ONLY `cached.mrp` to simulate partial cache coverage.
        let mut raw = [0u8; MRP_HEADER_CACHE_LEN];
        raw.copy_from_slice(&hdr[..MRP_HEADER_CACHE_LEN]);
        merge_mrp_header_cache_entries(&mythroad, &[("cached.mrp".to_owned(), 300, raw, MRP_HEADER_CACHE_LEN)]);
        let cache_file = base.join(MRP_HEADER_CACHE_FILE);
        assert!(cache_file.is_file());
        let initial_cache_len = std::fs::metadata(&cache_file).unwrap().len();

        let (mut fs, _) = Fs::new(&mythroad.join("cached.mrp"));
        fs.host_case_insensitive = true;

        let root_is_materialized = |fs: &Fs| -> bool {
            if let FsNode::Directory { children, .. } = &fs.root {
                let root_map = children.get().unwrap();
                if let Some(FsNode::Directory { children: mr_children, .. }) = root_map.get("mythroad") {
                    return mr_children.get().is_some();
                }
            }
            panic!("missing /mythroad node");
        };

        // 1. Nested missing-parent probes (`system/ntp/hide.sys0`, `plugins/dump0`) must fail fast
        // without materializing `/mythroad`.
        assert!(matches!(
            fs.remove(GuestPath::new("system/ntp/hide.sys0")),
            Err(FsError::NonexistentParentDir)
        ));
        assert!(matches!(
            fs.remove(GuestPath::new("plugins/dump0")),
            Err(FsError::NonexistentParentDir)
        ));
        assert!(matches!(
            fs.remove(GuestPath::new("cached.mrp/child")),
            Err(FsError::InvalidParentDir)
        ));
        assert!(matches!(
            fs.create_dir(GuestPath::new("system/ntp/sub")),
            Err(FsError::NonexistentParentDir)
        ));
        let mut wc = GuestOpenOptions::new();
        wc.write().create().truncate();
        assert!(fs.open_with_options(GuestPath::new("system/ntp/out.dat"), wc).is_err());
        assert!(
            !root_is_materialized(&fs),
            "missing nested parent probes on Vita FS must NOT materialize /mythroad"
        );

        // 2. Interleaved miss (`uncached.mrp`) followed by hit (`cached.mrp`) must NOT rewrite
        // `.mrp_headers.bin` mid-scan, while `drop(fs)` persists the new entry cleanly once.
        let _u = fs.open(GuestPath::new("uncached.mrp")).unwrap();
        let _c = fs.open(GuestPath::new("cached.mrp")).unwrap();
        assert_eq!(
            std::fs::metadata(&cache_file).unwrap().len(),
            initial_cache_len,
            "interleaved cache hit must not flush .mrp_headers.bin mid-scan"
        );
        drop(_u);
        drop(_c);
        drop(fs);
        assert!(
            std::fs::metadata(&cache_file).unwrap().len() > initial_cache_len,
            "dropping Fs must persist newly discovered .mrp headers once"
        );
        assert!(mrp_header_cache_known_names(&mythroad).contains("uncached.mrp"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn readonly_ram_file_cache_and_poisoned_sky_bmp_self_heal() {
        let base = std::env::temp_dir().join(format!("skymrp-v116-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        let plugins = mythroad.join("plugins");
        let dota_cache = mythroad.join("cache").join("DOTA三国_1002");
        let fireman_cache = mythroad.join("cache").join("Fireman_1000");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(&dota_cache).unwrap();
        std::fs::create_dir_all(&fireman_cache).unwrap();

        let game_bytes: Vec<u8> = (0..1024).map(|i| (i * 13 + 7) as u8).collect();
        let plugin_bytes: Vec<u8> = (0..600).map(|i| (i * 29 + 3) as u8).collect();
        let game_host = mythroad.join("game.mrp");
        std::fs::write(&game_host, &game_bytes).unwrap();
        std::fs::write(plugins.join("flaengine.mrp"), &plugin_bytes).unwrap();

        // 1. Seed a poisoned all-zero SkyEngine `sky.bmp` (4-byte timestamp + zeroes) and a valid one.
        let mut poisoned_bmp = vec![0u8; 4096];
        poisoned_bmp[..4].copy_from_slice(b">'`P");
        std::fs::write(dota_cache.join("sky.bmp"), &poisoned_bmp).unwrap();

        let mut valid_bmp = vec![0u8; 4096];
        valid_bmp[..4].copy_from_slice(b"H%2O");
        valid_bmp[304] = 0x5a;
        std::fs::write(fireman_cache.join("sky.bmp"), &valid_bmp).unwrap();

        let (mut fs, guest_game) = Fs::new(&game_host);
        fs.cache_readonly_file(&guest_game, game_bytes.clone().into());

        // Active `.mrp` opens as `GuestFile::Memory`, serves `size` and arbitrary seeks from RAM,
        // and invalidates automatically on writable open.
        let mut gf = fs.open(&guest_game).unwrap();
        assert!(matches!(gf, GuestFile::Memory { .. }));
        assert_eq!(fs.size(&guest_game).unwrap(), 1024);
        assert_eq!(gf.seek(SeekFrom::End(-16)).unwrap(), 1008);
        let mut tail = [0u8; 16];
        gf.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, &game_bytes[1008..1024]);
        drop(gf);

        // Plugin `.mrp` under `/mythroad/plugins/` auto-caches into `GuestFile::Memory`.
        let pf = fs.open(GuestPath::new("plugins/flaengine.mrp")).unwrap();
        assert!(matches!(pf, GuestFile::Memory { .. }));
        drop(pf);

        // Writable open invalidates `ram_file_cache` so subsequent reads observe updated disk data.
        let mut rw = GuestOpenOptions::new();
        rw.read().write();
        let mut wf = fs.open_with_options(&guest_game, rw).unwrap();
        wf.write_all(b"UPDT").unwrap();
        drop(wf);
        let mut gf2 = fs.open(&guest_game).unwrap();
        assert!(!matches!(gf2, GuestFile::Memory { .. }));
        let mut head4 = [0u8; 4];
        gf2.read_exact(&mut head4).unwrap();
        assert_eq!(&head4, b"UPDT");
        drop(gf2);

        // Poisoned `cache/DOTA三国_1002/sky.bmp` is purged on first lookup, while valid
        // `cache/Fireman_1000/sky.bmp` and newly created session `sky.bmp` stay intact!
        assert!(
            !fs.exists(GuestPath::new("cache/DOTA三国_1002/sky.bmp")),
            "poisoned all-zero sky.bmp must self-heal on first lookup"
        );
        assert!(!dota_cache.join("sky.bmp").exists());
        assert!(
            fs.exists(GuestPath::new("cache/Fireman_1000/sky.bmp")),
            "valid non-zero sky.bmp must be preserved"
        );

        let mut create_opts = GuestOpenOptions::new();
        create_opts.read().write().create().truncate();
        let mut new_bmp = fs
            .open_with_options(GuestPath::new("cache/DOTA三国_1002/sky.bmp"), create_opts)
            .unwrap();
        new_bmp.write_all(&poisoned_bmp).unwrap();
        drop(new_bmp);
        assert!(
            fs.exists(GuestPath::new("cache/DOTA三国_1002/sky.bmp")),
            "sky.bmp created during the active session must never be purged mid-unpack"
        );

        drop(fs);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn v19_buffered_readonly_window_straddle_and_zero_copy_arc_mrp_headers() {
        let base = std::env::temp_dir().join(format!("skymrp-v119-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        std::fs::create_dir_all(&mythroad).unwrap();

        // 1. 40 KiB asset file (> 2 * 16 KiB windows) exercising random seeks, SEEK_END,
        // and reads straddling both 16384 and 32768 boundaries without short reads.
        let pak_len = 40 * 1024usize;
        let pak_bytes: Vec<u8> = (0..pak_len)
            .map(|i| ((i.wrapping_mul(73) ^ (i >> 7)) & 0xff) as u8)
            .collect();
        std::fs::write(mythroad.join("assets.pak"), &pak_bytes).unwrap();

        let mut mrp_bytes = vec![0u8; 512];
        mrp_bytes[..4].copy_from_slice(b"MRPG");
        for (i, b) in mrp_bytes.iter_mut().enumerate().skip(4) {
            *b = (i as u8).wrapping_mul(19).wrapping_add(5);
        }
        let mrp_host = mythroad.join("demo.mrp");
        std::fs::write(&mrp_host, &mrp_bytes).unwrap();

        let (fs1, guest_mrp) = Fs::new(&mrp_host);
        let mut pak = fs1.open(GuestPath::new("assets.pak")).unwrap();
        assert!(matches!(pak, GuestFile::BufferedRead(_)));

        // SEEK_END before any read, then small window hit + backwards seek + boundary straddles.
        assert_eq!(pak.seek(SeekFrom::End(-32)).unwrap(), (pak_len - 32) as u64);
        let mut tail = [0u8; 32];
        assert_eq!(pak.read(&mut tail).unwrap(), 32);
        assert_eq!(&tail[..], &pak_bytes[pak_len - 32..]);

        assert_eq!(pak.seek(SeekFrom::Start(200)).unwrap(), 200);
        let mut s1 = [0u8; 64];
        assert_eq!(pak.read(&mut s1).unwrap(), 64);
        assert_eq!(&s1[..], &pak_bytes[200..264]);

        // Backwards seek within the same [200..16584) window!
        assert_eq!(pak.seek(SeekFrom::Current(-40)).unwrap(), 224);
        let mut s2 = [0u8; 32];
        assert_eq!(pak.read(&mut s2).unwrap(), 32);
        assert_eq!(&s2[..], &pak_bytes[224..256]);

        // Straddle boundary #1 (`16350..16478`) in a single `read()` call (as `posix_io::read` does!).
        assert_eq!(pak.seek(SeekFrom::Start(16350)).unwrap(), 16350);
        let mut straddle1 = [0u8; 128];
        assert_eq!(
            pak.read(&mut straddle1).unwrap(),
            128,
            "single read() straddling 16 KiB window boundary must fill full request"
        );
        assert_eq!(&straddle1[..], &pak_bytes[16350..16478]);

        // Straddle boundary #2 (`32750..32878`).
        assert_eq!(pak.seek(SeekFrom::Start(32750)).unwrap(), 32750);
        let mut straddle2 = [0u8; 128];
        assert_eq!(pak.read(&mut straddle2).unwrap(), 128);
        assert_eq!(&straddle2[..], &pak_bytes[32750..32878]);
        drop(pak);

        // 2. Populate `.mrp` header cache and verify zero-copy `Arc<SharedMrpHeaderSnapshot>` sharing
        // across independent `Fs` sessions + CachedPrefix read straddling byte 240!
        let _ = fs1.open(&guest_mrp).unwrap();
        drop(fs1);

        let (fs_a, _) = Fs::new(&mrp_host);
        let (mut fs_b, _) = Fs::new(&mrp_host);
        let ptr_a = fs_a.with_mrp_header_cache(|c| std::sync::Arc::as_ptr(&c.shared));
        let ptr_b = fs_b.with_mrp_header_cache(|c| std::sync::Arc::as_ptr(&c.shared));
        assert_eq!(
            ptr_a, ptr_b,
            "independent Fs sessions must share the global SharedMrpHeaderSnapshot zero-copy"
        );

        // Read straddling byte 240 (`200..300`) on `CachedPrefixFile`.
        let mut cf = fs_b.open(&guest_mrp).unwrap();
        assert_eq!(cf.seek(SeekFrom::Start(200)).unwrap(), 200);
        let mut cross240 = [0u8; 100];
        assert_eq!(cf.read(&mut cross240).unwrap(), 100);
        assert_eq!(&cross240[..], &mrp_bytes[200..300]);
        drop(cf);

        // Mutating `demo.mrp` in `fs_b` invalidates `fs_b`'s view without corrupting `fs_a`'s Arc.
        let mut rw = GuestOpenOptions::new();
        rw.read().write();
        let mut wf = fs_b.open_with_options(&guest_mrp, rw).unwrap();
        wf.write_all(b"MOD!").unwrap();
        drop(wf);
        let mut cf_after = fs_b.open(&guest_mrp).unwrap();
        let mut m4 = [0u8; 4];
        cf_after.read_exact(&mut m4).unwrap();
        assert_eq!(&m4, b"MOD!");
        drop(cf_after);
        drop(fs_a);
        drop(fs_b);

        let _ = std::fs::remove_dir_all(&base);
    }
}

fn find_child_mut<'a>(
    children: &'a mut DirChildren,
    name: &str,
) -> Option<&'a mut FsNode> {
    children.get_ci_mut(name)
}

fn remove_child(children: &mut DirChildren, name: &str) -> Option<FsNode> {
    children.remove_ci(name)
}

/// Path of the applications directory in the guest filesystem.
pub const MYTHROAD: &GuestPath = GuestPath::new_const("/mythroad");

/// Like [Path] but for the virtual filesystem.
#[repr(transparent)]
#[derive(Debug)]
pub struct GuestPath(str);
impl GuestPath {
    const fn new_const(s: &str) -> &GuestPath {
        unsafe { &*(s as *const str as *const GuestPath) }
    }

    pub fn new<S: AsRef<str> + ?Sized>(s: &S) -> &GuestPath {
        unsafe { &*(s.as_ref() as *const str as *const GuestPath) }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Join a path component.
    pub fn join<P: AsRef<str>>(&self, path: P) -> GuestPathBuf {
        GuestPathBuf::from(format!("{}/{}", self.as_str(), path.as_ref()))
    }

    /// Splits the path into a parent path and a file name.
    pub fn parent_and_file_name(&self) -> Option<(&GuestPath, &str)> {
        let path = self.as_str();
        let separator_idx = path.rfind(|c| c == '/' || c == '\\')?;
        let (parent_name, file_name) = path.split_at(separator_idx);
        Some((GuestPath::new(parent_name), &file_name[1..]))
    }

    /// Get the final component of the path.
    pub fn file_name(&self) -> Option<&str> {
        let (_, file_name) = self.parent_and_file_name()?;
        Some(file_name)
    }

    /// Get the parent directory of the path.
    pub fn parent(&self) -> Option<&GuestPath> {
        let (parent_name, _) = self.parent_and_file_name()?;
        Some(parent_name)
    }
}
impl AsRef<GuestPath> for GuestPath {
    fn as_ref(&self) -> &Self {
        self
    }
}
impl AsRef<str> for GuestPath {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl AsRef<GuestPath> for str {
    fn as_ref(&self) -> &GuestPath {
        unsafe { &*(self as *const str as *const GuestPath) }
    }
}
impl ToOwned for GuestPath {
    type Owned = GuestPathBuf;

    fn to_owned(&self) -> GuestPathBuf {
        GuestPathBuf::from(self)
    }
}

const MRP_HEADER_CACHE_LEN: usize = 240;
const MRP_HEADER_CACHE_MAX_ENTRIES: usize = 4096;
const MRP_HEADER_CACHE_FILE: &str = ".mrp_headers.bin";
const MRP_HEADER_CACHE_MAGIC: &[u8; 8] = b"MRPHDR01";
const READ_BUF_SIZE: usize = 16 * 1024;

#[derive(Clone, Debug, Default)]
struct SharedMrpHeaderSnapshot {
    by_name: HashMap<Box<str>, std::sync::Arc<CachedMrpHeader>>,
    lower_index: HashMap<Box<str>, Box<str>>,
}

impl SharedMrpHeaderSnapshot {
    #[inline]
    fn get_ci(&self, name: &str) -> Option<&std::sync::Arc<CachedMrpHeader>> {
        if let Some(entry) = self.by_name.get(name) {
            return Some(entry);
        }
        let bytes = name.as_bytes();
        if bytes.len() <= 128 {
            let mut buf = [0u8; 128];
            for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
                *dst = b.to_ascii_lowercase();
            }
            let lower = unsafe { std::str::from_utf8_unchecked(&buf[..bytes.len()]) };
            if let Some(canon) = self.lower_index.get(lower) {
                return self.by_name.get(canon.as_ref());
            }
        } else if let Some(canon) = self.lower_index.get(name.to_ascii_lowercase().as_str()) {
            return self.by_name.get(canon.as_ref());
        }
        None
    }

    fn insert_str(&mut self, name: &str, entry: std::sync::Arc<CachedMrpHeader>) {
        let lower = name.to_ascii_lowercase();
        if !self.by_name.contains_key(name) {
            if let Some(old_canon) = self.lower_index.remove(lower.as_str()) {
                self.by_name.remove(old_canon.as_ref());
            }
        }
        let boxed: Box<str> = name.into();
        self.lower_index.insert(lower.into_boxed_str(), boxed.clone());
        self.by_name.insert(boxed, entry);
    }

    fn remove_ci(&mut self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        let target_key = if self.by_name.contains_key(name) {
            Some(Box::<str>::from(name))
        } else {
            self.lower_index.get(lower.as_str()).cloned()
        };
        self.lower_index.remove(lower.as_str());
        target_key
            .and_then(|k| self.by_name.remove(k.as_ref()))
            .is_some()
    }
}

static MRP_HEADER_CACHE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_MRP_HEADERS: OnceLock<
    std::sync::Mutex<HashMap<PathBuf, std::sync::Arc<SharedMrpHeaderSnapshot>>>,
> = OnceLock::new();

fn global_mrp_headers(
) -> &'static std::sync::Mutex<HashMap<PathBuf, std::sync::Arc<SharedMrpHeaderSnapshot>>> {
    GLOBAL_MRP_HEADERS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn load_or_get_global_headers<'a>(
    global: &'a mut HashMap<PathBuf, std::sync::Arc<SharedMrpHeaderSnapshot>>,
    dir: &Path,
) -> &'a mut std::sync::Arc<SharedMrpHeaderSnapshot> {
    let key = normalize_host_cache_key(&mrp_header_cache_dir(dir));
    global.entry(key).or_insert_with(|| {
        let mut loaded = SharedMrpHeaderSnapshot::default();
        if let Some(bytes) = read_mrp_header_cache_bytes(dir) {
            parse_mrp_header_cache_bytes(&bytes, |name, entry| {
                loaded.insert_str(name, std::sync::Arc::new(entry));
            });
        }
        std::sync::Arc::new(loaded)
    })
}

/// Store host-owned `.mrp_headers.bin` beside `mythroad/` (e.g. `ux0:data/Mrpemu/`)
/// rather than inside the writable guest directory so host writes neither perturb
/// `mythroad` directory mtime nor appear to guest `opendir("")`.
fn mrp_header_cache_dir(dir: &Path) -> PathBuf {
    let is_mythroad = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("mythroad"));
    if is_mythroad {
        if let Some(parent) = dir.parent() {
            if !parent.as_os_str().is_empty() && parent != std::env::temp_dir() {
                return parent.to_path_buf();
            }
        }
    }
    dir.to_path_buf()
}

fn read_mrp_header_cache_bytes(dir: &Path) -> Option<Vec<u8>> {
    let cache_dir = mrp_header_cache_dir(dir);
    let primary = cache_dir.join(MRP_HEADER_CACHE_FILE);
    let tmp = cache_dir.join(format!("{MRP_HEADER_CACHE_FILE}.tmp"));
    for candidate in [Some(primary), Some(tmp), (cache_dir != dir).then(|| dir.join(MRP_HEADER_CACHE_FILE))]
        .into_iter()
        .flatten()
    {
        if let Ok(bytes) = fs::read(&candidate) {
            if bytes.len() >= 12 && &bytes[..8] == MRP_HEADER_CACHE_MAGIC {
                return Some(bytes);
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug)]
struct CachedMrpHeader {
    header: [u8; MRP_HEADER_CACHE_LEN],
    header_len: usize,
    file_size: u64,
}

/// Read the cached `.mrp` filenames from `.mrp_headers.bin` (if present).
pub fn mrp_header_cache_known_names(dir: &Path) -> HashSet<String> {
    let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
    let snap = load_or_get_global_headers(&mut global, dir);
    snap.by_name.keys().map(|k| (&**k).to_owned()).collect()
}

/// Insert `(file_name, file_size, header_bytes, header_len)` into the process-wide
/// RAM header cache immediately without performing a disk write/`sync_all`.
pub fn warm_mrp_header_cache_ram_only(
    dir: &Path,
    new_entries: &[(String, u64, [u8; MRP_HEADER_CACHE_LEN], usize)],
) {
    if new_entries.is_empty() {
        return;
    }
    let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
    let snap_arc = load_or_get_global_headers(&mut global, dir);
    let snap = std::sync::Arc::make_mut(snap_arc);
    for (name, file_size, header, header_len) in new_entries {
        if snap.by_name.len() >= MRP_HEADER_CACHE_MAX_ENTRIES && !snap.by_name.contains_key(name.as_str()) {
            break;
        }
        snap.insert_str(
            name,
            std::sync::Arc::new(CachedMrpHeader {
                header: *header,
                header_len: (*header_len).min(MRP_HEADER_CACHE_LEN),
                file_size: *file_size,
            }),
        );
    }
}

/// Merge new `(file_name, file_size, header_bytes, header_len)` entries into RAM and `.mrp_headers.bin`.
/// Used by background host indexers so launchers like `dsm_gm.mrp` open instantly on first run.
pub fn merge_mrp_header_cache_entries(
    dir: &Path,
    new_entries: &[(String, u64, [u8; MRP_HEADER_CACHE_LEN], usize)],
) {
    if new_entries.is_empty() {
        return;
    }
    let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let snapshot = {
        let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
        let snap_arc = load_or_get_global_headers(&mut global, dir);
        let snap = std::sync::Arc::make_mut(snap_arc);
        for (name, file_size, header, header_len) in new_entries {
            if snap.by_name.len() >= MRP_HEADER_CACHE_MAX_ENTRIES && !snap.by_name.contains_key(name.as_str()) {
                break;
            }
            snap.insert_str(
                name,
                std::sync::Arc::new(CachedMrpHeader {
                    header: *header,
                    header_len: (*header_len).min(MRP_HEADER_CACHE_LEN),
                    file_size: *file_size,
                }),
            );
        }
        std::sync::Arc::clone(snap_arc)
    };
    write_mrp_header_cache_snapshot_locked(dir, &snapshot);
}

fn parse_mrp_header_cache_bytes(bytes: &[u8], mut on_entry: impl FnMut(&str, CachedMrpHeader)) {
    if bytes.len() < 12 || &bytes[..8] != MRP_HEADER_CACHE_MAGIC {
        return;
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let count = count.min(MRP_HEADER_CACHE_MAX_ENTRIES);
    let mut pos = 12usize;
    for _ in 0..count {
        if pos + 2 > bytes.len() {
            break;
        }
        let name_len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2;
        if pos + name_len + 10 > bytes.len() {
            break;
        }
        let name_bytes = &bytes[pos..pos + name_len];
        pos += name_len;
        let file_size = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let hdr_len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2;
        if hdr_len > MRP_HEADER_CACHE_LEN || pos + hdr_len > bytes.len() {
            break;
        }
        let mut header = [0u8; MRP_HEADER_CACHE_LEN];
        header[..hdr_len].copy_from_slice(&bytes[pos..pos + hdr_len]);
        pos += hdr_len;
        if let Ok(name) = std::str::from_utf8(name_bytes) {
            on_entry(
                name,
                CachedMrpHeader {
                    header,
                    header_len: hdr_len,
                    file_size,
                },
            );
        }
    }
}

fn write_mrp_header_cache_snapshot_locked(dir: &Path, snap: &SharedMrpHeaderSnapshot) {
    let entries = &snap.by_name;
    let mut out = Vec::with_capacity(12 + entries.len() * (2 + 24 + 8 + 2 + MRP_HEADER_CACHE_LEN));
    out.extend_from_slice(MRP_HEADER_CACHE_MAGIC);
    let count = entries.len().min(MRP_HEADER_CACHE_MAX_ENTRIES) as u32;
    out.extend_from_slice(&count.to_le_bytes());
    let mut written = 0u32;
    for (name, entry) in entries {
        if written >= count {
            break;
        }
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            continue;
        }
        let hdr_len = entry.header_len.min(MRP_HEADER_CACHE_LEN);
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&entry.file_size.to_le_bytes());
        out.extend_from_slice(&(hdr_len as u16).to_le_bytes());
        out.extend_from_slice(&entry.header[..hdr_len]);
        written += 1;
    }
    out[8..12].copy_from_slice(&written.to_le_bytes());
    let cache_dir = mrp_header_cache_dir(dir);
    let dst = cache_dir.join(MRP_HEADER_CACHE_FILE);
    let tmp = cache_dir.join(format!("{MRP_HEADER_CACHE_FILE}.tmp"));
    if let Ok(mut f) = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp) {
        let _ = f.set_len(0);
        if f.write_all(&out).is_ok() && f.flush().is_ok() {
            let _ = f.sync_all();
            drop(f);
            let _ = fs::rename(&tmp, &dst);
        }
    }
}

fn is_mrp_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mrp"))
}

/// 16 KiB user-space sliding read buffer for read-only guest files.
/// Absorbs small sequential and random `mr_seek` + `mr_read` calls (`.dat`/`.pak`/`.skf`/`.zip`)
/// without issuing `sceIoLseek`/`sceIoRead` kernel syscalls on window hits, while lazily
/// allocating its 16 KiB buffer only if a small read (`< 16 KiB`) actually occurs.
pub struct BufferedReadFile {
    file: File,
    file_len: Option<u64>,
    pos: u64,
    buf: Option<Box<[u8; READ_BUF_SIZE]>>,
    buf_start: u64,
    buf_len: usize,
    buf_eof: bool,
    raw_pos: u64,
}

impl std::fmt::Debug for BufferedReadFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufferedReadFile")
            .field("pos", &self.pos)
            .field("buf_start", &self.buf_start)
            .field("buf_len", &self.buf_len)
            .field("raw_pos", &self.raw_pos)
            .finish()
    }
}

impl BufferedReadFile {
    fn new(file: File, raw_pos: u64, file_len: Option<u64>) -> Self {
        Self {
            file,
            file_len,
            pos: 0,
            buf: None,
            buf_start: 0,
            buf_len: 0,
            buf_eof: false,
            raw_pos,
        }
    }

    fn read_inner(&mut self, mut dst: &mut [u8]) -> std::io::Result<usize> {
        let mut total = 0usize;
        while !dst.is_empty() {
            if self.buf_len > 0
                && self.pos >= self.buf_start
                && self.pos < self.buf_start + self.buf_len as u64
            {
                let offset = (self.pos - self.buf_start) as usize;
                let avail = self.buf_len - offset;
                let n = dst.len().min(avail);
                let buf = self.buf.as_ref().unwrap();
                dst[..n].copy_from_slice(&buf[offset..offset + n]);
                self.pos += n as u64;
                total += n;
                dst = &mut dst[n..];
                if dst.is_empty() || (self.buf_eof && offset + n == self.buf_len) {
                    break;
                }
            } else if self.buf_eof
                && self.buf_len > 0
                && self.pos >= self.buf_start + self.buf_len as u64
            {
                break;
            }

            if dst.len() >= READ_BUF_SIZE {
                if self.raw_pos != self.pos {
                    self.file.seek(SeekFrom::Start(self.pos))?;
                    self.raw_pos = self.pos;
                }
                match self.file.read(dst) {
                    Ok(0) => {
                        self.file_len = Some(self.pos);
                        break;
                    }
                    Ok(n) => {
                        self.pos += n as u64;
                        self.raw_pos = self.pos;
                        total += n;
                        dst = &mut dst[n..];
                        continue;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return if total > 0 { Ok(total) } else { Err(e) },
                }
            }

            if self.raw_pos != self.pos {
                self.file.seek(SeekFrom::Start(self.pos))?;
                self.raw_pos = self.pos;
            }
            let buf = self.buf.get_or_insert_with(|| Box::new([0u8; READ_BUF_SIZE]));
            let mut filled = 0usize;
            let mut hit_eof = false;
            while filled < READ_BUF_SIZE {
                match self.file.read(&mut buf[filled..]) {
                    Ok(0) => {
                        hit_eof = true;
                        break;
                    }
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        if filled > 0 {
                            break;
                        }
                        return if total > 0 { Ok(total) } else { Err(e) };
                    }
                }
            }
            self.buf_start = self.pos;
            self.buf_len = filled;
            self.buf_eof = hit_eof;
            self.raw_pos = self.pos + filled as u64;
            if hit_eof {
                self.file_len = Some(self.raw_pos);
            }
            if filled == 0 {
                break;
            }
        }
        Ok(total)
    }

    fn seek_inner(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos = match pos {
            SeekFrom::Start(off) => Some(off),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let len = match self.file_len {
                    Some(len) => len,
                    None => {
                        let len = self.file.metadata()?.len();
                        self.file_len = Some(len);
                        len
                    }
                };
                len.checked_add_signed(delta)
            }
        }
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            )
        })?;
        self.pos = new_pos;
        Ok(new_pos)
    }
}

/// Read-only `.mrp` file backed by a zero-copy `Arc<CachedMrpHeader>` 240-byte prefix
/// and a lazy 16 KiB `BufferedReadFile` if the guest seeks or reads past 240 bytes.
#[derive(Debug)]
pub struct CachedPrefixFile {
    host_path: PathBuf,
    entry: std::sync::Arc<CachedMrpHeader>,
    pos: u64,
    file: Option<BufferedReadFile>,
}

impl CachedPrefixFile {
    fn ensure_file(&mut self) -> std::io::Result<&mut BufferedReadFile> {
        if self.file.is_none() {
            let f = File::open(&self.host_path)?;
            self.file = Some(BufferedReadFile::new(f, 0, Some(self.entry.file_size)));
        }
        Ok(self.file.as_mut().unwrap())
    }
}

/// Like [File] but for the guest filesystem.
#[derive(Debug)]
pub enum GuestFile {
    File(File),
    BufferedRead(BufferedReadFile),
    CachedPrefix(CachedPrefixFile),
    Memory {
        data: std::sync::Arc<[u8]>,
        pos: u64,
    },
    Directory,
    Socket,
}

impl GuestFile {
    fn from_host_file(file: File) -> GuestFile {
        GuestFile::File(file)
    }

    fn from_readonly_host_file(file: File) -> GuestFile {
        GuestFile::BufferedRead(BufferedReadFile::new(file, 0, None))
    }

    fn from_memory(data: std::sync::Arc<[u8]>) -> GuestFile {
        GuestFile::Memory { data, pos: 0 }
    }

    fn from_cached_prefix(
        host_path: PathBuf,
        entry: std::sync::Arc<CachedMrpHeader>,
        file: Option<BufferedReadFile>,
    ) -> GuestFile {
        GuestFile::CachedPrefix(CachedPrefixFile {
            host_path,
            entry,
            pos: 0,
            file,
        })
    }

    fn from_directory() -> GuestFile {
        GuestFile::Directory
    }

    pub fn sync_all(&self) -> std::io::Result<()> {
        match self {
            GuestFile::File(file) => file.sync_all(),
            GuestFile::BufferedRead(_) | GuestFile::CachedPrefix(_) | GuestFile::Memory { .. } => {
                Ok(())
            }
            GuestFile::Directory => Err(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "Attempt to sync a directory as a guest file",
            )),
            GuestFile::Socket => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Attempt to sync a socket as a guest file",
            )),
        }
    }
}

impl Read for GuestFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            GuestFile::File(file) => file.read(buf),
            GuestFile::BufferedRead(reader) => reader.read_inner(buf),
            GuestFile::Memory { data, pos } => {
                if buf.is_empty() || *pos >= data.len() as u64 {
                    return Ok(0);
                }
                let start = *pos as usize;
                let n = buf.len().min(data.len() - start);
                buf[..n].copy_from_slice(&data[start..start + n]);
                *pos += n as u64;
                Ok(n)
            }
            GuestFile::CachedPrefix(cached) => {
                if buf.is_empty() {
                    return Ok(0);
                }
                let hdr_len = cached.entry.header_len;
                if hdr_len < MRP_HEADER_CACHE_LEN && (cached.pos as usize) >= hdr_len {
                    return Ok(0);
                }
                let mut copied_prefix = 0usize;
                if (cached.pos as usize) < hdr_len {
                    let start = cached.pos as usize;
                    let n = buf.len().min(hdr_len - start);
                    buf[..n].copy_from_slice(&cached.entry.header[start..start + n]);
                    cached.pos += n as u64;
                    if n == buf.len() || hdr_len < MRP_HEADER_CACHE_LEN {
                        return Ok(n);
                    }
                    copied_prefix = n;
                }
                let target_pos = cached.pos;
                let file = match cached.ensure_file() {
                    Ok(f) => f,
                    Err(e) => return if copied_prefix > 0 { Ok(copied_prefix) } else { Err(e) },
                };
                file.pos = target_pos;
                match file.read_inner(&mut buf[copied_prefix..]) {
                    Ok(n) => {
                        cached.pos = target_pos + n as u64;
                        Ok(copied_prefix + n)
                    }
                    Err(e) => {
                        if copied_prefix > 0 {
                            Ok(copied_prefix)
                        } else {
                            Err(e)
                        }
                    }
                }
            }
            GuestFile::Directory => Err(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "Attempt to read from a directory as a guest file",
            )),
            GuestFile::Socket => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Attempt to read from a socket as a guest file",
            )),
        }
    }
}

impl Write for GuestFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            GuestFile::File(file) => file.write(buf),
            GuestFile::BufferedRead(_) | GuestFile::CachedPrefix(_) | GuestFile::Memory { .. } => {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Attempt to write to a read-only cached guest file",
                ))
            }
            GuestFile::Directory => Err(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "Attempt to write to a directory as a guest file",
            )),
            GuestFile::Socket => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Attempt to write to a socket as a guest file",
            )),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            GuestFile::File(file) => file.flush(),
            GuestFile::BufferedRead(_) | GuestFile::CachedPrefix(_) | GuestFile::Memory { .. } => {
                Ok(())
            }
            GuestFile::Directory => Err(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "Attempt to flush a directory as a guest file",
            )),
            GuestFile::Socket => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Attempt to flush a socket as a guest file",
            )),
        }
    }
}

impl Seek for GuestFile {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            GuestFile::File(file) => file.seek(pos),
            GuestFile::BufferedRead(reader) => reader.seek_inner(pos),
            GuestFile::Memory { data, pos: cur } => {
                let new_pos = match pos {
                    SeekFrom::Start(off) => Some(off),
                    SeekFrom::Current(delta) => cur.checked_add_signed(delta),
                    SeekFrom::End(delta) => (data.len() as u64).checked_add_signed(delta),
                }
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "invalid seek to a negative or overflowing position",
                    )
                })?;
                *cur = new_pos;
                Ok(new_pos)
            }
            GuestFile::CachedPrefix(cached) => {
                let new_pos = match pos {
                    SeekFrom::Start(off) => Some(off),
                    SeekFrom::Current(delta) => cached.pos.checked_add_signed(delta),
                    SeekFrom::End(delta) => cached.entry.file_size.checked_add_signed(delta),
                }
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "invalid seek to a negative or overflowing position",
                    )
                })?;
                cached.pos = new_pos;
                Ok(new_pos)
            }
            GuestFile::Directory => {
                log!("Warning: Seeking a directory as a guest file!");
                Err(std::io::Error::new(
                    std::io::ErrorKind::IsADirectory,
                    "Attempt to seek a directory as a guest file",
                ))
            }
            GuestFile::Socket => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Attempt to seek a socket as a guest file",
            )),
        }
    }
}

/// Like [PathBuf] but for the virtual filesystem.
#[derive(Debug, Clone)]
pub struct GuestPathBuf(String);
impl From<String> for GuestPathBuf {
    fn from(string: String) -> GuestPathBuf {
        GuestPathBuf(string)
    }
}
impl From<&GuestPath> for GuestPathBuf {
    fn from(guest_path: &GuestPath) -> GuestPathBuf {
        guest_path.as_str().to_string().into()
    }
}
impl From<GuestPathBuf> for String {
    fn from(guest_path: GuestPathBuf) -> String {
        guest_path.0
    }
}
impl std::ops::Deref for GuestPathBuf {
    type Target = GuestPath;

    fn deref(&self) -> &GuestPath {
        let s: &str = &self.0;
        s.as_ref()
    }
}
impl AsRef<GuestPath> for GuestPathBuf {
    fn as_ref(&self) -> &GuestPath {
        self
    }
}
impl std::borrow::Borrow<GuestPath> for GuestPathBuf {
    fn borrow(&self) -> &GuestPath {
        self
    }
}

fn find_mythroad_mount(mrp_host_path: &Path) -> (PathBuf, GuestPathBuf) {
    let parent = mrp_host_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    if let Some(mythroad_root) = parent.ancestors().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("mythroad"))
    }) {
        let relative_host_path = mrp_host_path
            .strip_prefix(mythroad_root)
            .expect("Selected Mythroad root must be an ancestor of the MRP path");

        let relative_guest_path = relative_host_path
            .to_str()
            .expect("MRP path under mythroad must be valid UTF-8")
            .replace(std::path::MAIN_SEPARATOR, "/");

        return (
            mythroad_root.to_path_buf(),
            MYTHROAD.join(relative_guest_path),
        );
    }

    // Fallback for ad-hoc launches outside a real Mythroad directory tree.
    // The MRP parent becomes Guest /mythroad, so only files under that
    // directory are visible in the Mythroad filesystem.
    let mrp_guest_path = GuestPathBuf::from(format!(
        "/mythroad/{}",
        mrp_host_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
    ));

    (parent, mrp_guest_path)
}

fn apply_path_component<'a>(components: &mut Vec<&'a str>, component: &'a str) {
    match component {
        "" => (),
        "." => (),
        ".." => {
            components.pop();
        }
        _ => components.push(component),
    }
}

/// Resolve a path so that it is absolute and has no `.`, `..` or empty
/// components. The result is a series of zero or more path components forming
/// an absolute path (e.g. `["foo", "bar"]` means `/foo/bar`).
///
/// `relative_to` is the starting point for resolving a relative path, e.g. the
/// current directory. It must be an absolute path. It is optional if `path`
/// is absolute.
fn resolve_path<'a>(path: &'a GuestPath, relative_to: Option<&'a GuestPath>) -> Vec<&'a str> {
    let mut components = resolve_path_raw(path, relative_to);
    collapse_emulated_drive(&mut components);
    components
}

/// Absolute, normalised components with no emulated-drive rewriting. Used where
/// the literal path has to be preserved (the working directory the guest reads
/// back), even though later lookups collapse it onto the library root.
fn resolve_path_raw<'a>(path: &'a GuestPath, relative_to: Option<&'a GuestPath>) -> Vec<&'a str> {
    let mut components = Vec::new();

    if !path.as_str().starts_with('/') && !path.as_str().starts_with('\\') {
        let relative_to = relative_to.unwrap().as_str();
        assert!(relative_to.starts_with('/') || relative_to.starts_with('\\'));
        for component in relative_to.split(['/', '\\']) {
            apply_path_component(&mut components, component);
        }
    }

    for component in path.as_str().split(['/', '\\']) {
        apply_path_component(&mut components, component);
    }

    components
}

/// Emulated drives (`a:`, `b:`, ...) are exposed as `/mythroad/.disk/<letter>/`
/// with a `mythroad` folder inside, mirroring how MRP loaders address the
/// storage they run from. Point that folder (and the drive root itself) at the
/// real library directory, otherwise applications that enumerate their own
/// directory through the drive see an empty folder and report zero games.
fn collapse_emulated_drive(components: &mut Vec<&str>) {
    if let Some(idx) = components.iter().position(|c| {
        c.len() == 2 && c.as_bytes()[0].is_ascii_alphabetic() && c.as_bytes()[1] == b':'
    }) {
        let drive = components[idx].as_bytes()[0].to_ascii_lowercase();
        if idx + 1 == components.len() {
            if matches!(drive, b'a' | b'b') {
                components.splice(..=idx, ["mythroad"]);
            } else {
                components.clear();
            }
            return;
        }
        if drive == b'c' || components[idx + 1].eq_ignore_ascii_case("mythroad") {
            components.drain(..=idx);
        } else {
            components.splice(..=idx, ["mythroad"]);
        }
        return;
    }

    let Some(index) = components
        .windows(3)
        .position(|w| w[0] == ".disk" && w[1].len() == 1 && w[2] == "mythroad")
    else {
        if let Some(index) = components
            .windows(2)
            .position(|w| w[0] == ".disk" && w[1].len() == 1)
        {
            components.drain(index..index + 2);
        }
        return;
    };

    components.drain(index..index + 3);
}

/// Like [std::fs::OpenOptions] but for the guest filesystem.
/// TODO: `create_new`.
#[derive(Debug)]
pub struct GuestOpenOptions {
    read: bool,
    write: bool,
    append: bool,
    create: bool,
    truncate: bool,
}
impl GuestOpenOptions {
    pub fn new() -> GuestOpenOptions {
        GuestOpenOptions {
            read: false,
            write: false,
            append: false,
            create: false,
            truncate: false,
        }
    }
    pub fn read(&mut self) -> &mut Self {
        self.read = true;
        self
    }
    pub fn write(&mut self) -> &mut Self {
        self.write = true;
        self
    }
    pub fn append(&mut self) -> &mut Self {
        self.append = true;
        self
    }
    pub fn create(&mut self) -> &mut Self {
        self.create = true;
        self
    }
    pub fn truncate(&mut self) -> &mut Self {
        self.truncate = true;
        self
    }
}

/// Logs host I/O errors and returns an error instead of aborting under `panic = "abort"`.
fn log_host_io_err<T>(open_result: std::io::Result<T>, host_path: &Path) -> Result<T, ()> {
    match open_result {
        Ok(ok) => Ok(ok),
        Err(e) => {
            log!("FS: I/O failure accessing real path {:?}: {}", host_path, e);
            Err(())
        }
    }
}

fn is_hidden_internal_name(name: &str) -> bool {
    name == ".catalog_cache.json" || name == MRP_HEADER_CACHE_FILE
}

fn is_unsafe_component(name: &str) -> bool {
    name.is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(std::path::is_separator)
}

#[derive(Debug)]
enum ResolvedNode<'a> {
    Tree(&'a FsNode),
    DirectFile {
        host_path: PathBuf,
        writeable: bool,
        meta_info: Option<(u64, Option<std::time::SystemTime>)>,
    },
    DirectDir {
        #[allow(dead_code)]
        host_path: PathBuf,
        #[allow(dead_code)]
        writeable: bool,
    },
}

#[derive(Debug)]
enum DirectParent {
    Exists {
        parent_host: PathBuf,
        writeable: bool,
        final_component: String,
    },
    MissingParentDir,
    InvalidParentDir,
}

#[derive(Debug)]
struct DirMrpHeaderCache {
    /// Zero-copy process-wide snapshot (`Arc::clone` on session init: 0 allocations).
    shared: std::sync::Arc<SharedMrpHeaderSnapshot>,
    /// Per-session copy-on-write overlay (`Some` = added/updated, `None` = invalidated).
    overrides_by_name: HashMap<Box<str>, Option<std::sync::Arc<CachedMrpHeader>>>,
    overrides_lower: HashMap<Box<str>, Box<str>>,
    /// Fallback for `.mrp` files located in subdirectories.
    by_subpath: HashMap<PathBuf, std::sync::Arc<CachedMrpHeader>>,
}

impl DirMrpHeaderCache {
    fn from_shared(shared: std::sync::Arc<SharedMrpHeaderSnapshot>) -> Self {
        Self {
            shared,
            overrides_by_name: HashMap::new(),
            overrides_lower: HashMap::new(),
            by_subpath: HashMap::new(),
        }
    }

    #[inline]
    fn get(&self, mythroad_root: &Path, host_path: &Path) -> Option<std::sync::Arc<CachedMrpHeader>> {
        if host_path.parent() == Some(mythroad_root) {
            if let Some(name) = host_path.file_name().and_then(|n| n.to_str()) {
                if !self.overrides_by_name.is_empty() {
                    if let Some(ov) = self.overrides_by_name.get(name) {
                        return ov.as_ref().map(std::sync::Arc::clone);
                    }
                    let lower = name.to_ascii_lowercase();
                    if let Some(canon) = self.overrides_lower.get(lower.as_str()) {
                        if let Some(ov) = self.overrides_by_name.get(canon.as_ref()) {
                            return ov.as_ref().map(std::sync::Arc::clone);
                        }
                    }
                }
                return self.shared.get_ci(name).map(std::sync::Arc::clone);
            }
        }
        self.by_subpath.get(host_path).map(std::sync::Arc::clone)
    }

    #[inline]
    fn len(&self) -> usize {
        self.shared.by_name.len() + self.overrides_by_name.len() + self.by_subpath.len()
    }

    fn insert(
        &mut self,
        mythroad_root: &Path,
        host_path: &Path,
        entry: std::sync::Arc<CachedMrpHeader>,
    ) -> Option<String> {
        if host_path.parent() == Some(mythroad_root) {
            if let Some(name) = host_path.file_name().and_then(|n| n.to_str()) {
                let boxed: Box<str> = name.into();
                self.overrides_lower
                    .insert(name.to_ascii_lowercase().into_boxed_str(), boxed.clone());
                self.overrides_by_name.insert(boxed, Some(entry));
                return Some(name.to_owned());
            }
        }
        self.by_subpath.insert(host_path.to_path_buf(), entry);
        None
    }

    fn remove(&mut self, mythroad_root: &Path, host_path: &Path) -> (bool, Option<String>) {
        if host_path.parent() == Some(mythroad_root) {
            if let Some(name) = host_path.file_name().and_then(|n| n.to_str()) {
                let lower = name.to_ascii_lowercase();
                let existed_in_ov = if let Some(canon) = self.overrides_lower.get(lower.as_str()).cloned() {
                    self.overrides_by_name
                        .get(&canon)
                        .is_some_and(|v| v.is_some())
                } else {
                    false
                };
                let existed_in_shared = self.shared.get_ci(name).is_some();
                let canon_box: Box<str> = if let Some(c) = self.overrides_lower.get(lower.as_str()) {
                    c.clone()
                } else if let Some(c) = self.shared.lower_index.get(lower.as_str()) {
                    c.clone()
                } else {
                    name.into()
                };
                let removed_name = (&*canon_box).to_owned();
                self.overrides_lower
                    .insert(lower.into_boxed_str(), canon_box.clone());
                self.overrides_by_name.insert(canon_box, None);
                return (existed_in_ov || existed_in_shared, Some(removed_name));
            }
        }
        (self.by_subpath.remove(host_path).is_some(), None)
    }
}

const MAX_PINNED_RAM_FILES: usize = 4;
const MAX_PLUGIN_MRP_RAM_CACHE_BYTES: u64 = 512 * 1024;

fn paths_eq_ascii_ci(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.to_str(), b.to_str()) {
            (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
            _ => false,
        }
}

/// The type that owns the guest filesystem and provides accessors for it.
#[derive(Debug)]
pub struct Fs {
    root: FsNode,
    working_directory: GuestPathBuf,
    home_directory: GuestPathBuf,
    mythroad_host_path: PathBuf,
    /// True on ASCII-case-insensitive host filesystems (PS Vita `ux0:` exFAT/FAT32, Windows)
    /// where a direct `NotFound` metadata probe guarantees no case-variant exists, avoiding
    /// costly `read_dir` materialization of 1,000+ entries on every missing-file probe.
    host_case_insensitive: bool,
    mrp_header_cache: RefCell<Option<DirMrpHeaderCache>>,
    mrp_header_cache_dirty: Cell<usize>,
    /// Bounded read-only full-file RAM cache for the active `.mrp` package(s) and
    /// small `/mythroad/plugins/*.mrp` modules, eliminating repeated host `open`/`seek`/`read`
    /// syscalls during `mrc_readFileFromMrpEx`. Automatically invalidated on write/remove/rename.
    ram_file_cache: RefCell<Vec<(PathBuf, std::sync::Arc<[u8]>)>>,
    /// Host paths of `cache/<dir>/sky.bmp` already verified healthy (or created in this session).
    verified_sky_bmps: RefCell<HashSet<PathBuf>>,
}
impl Drop for Fs {
    fn drop(&mut self) {
        if self.mrp_header_cache_dirty.get() > 0 {
            self.flush_mrp_header_cache();
        }
    }
}
impl Fs {
    pub fn new(mrp_host_path: &Path) -> (Fs, GuestPathBuf) {
        let home_directory = GuestPathBuf::from(MYTHROAD);
        let (mythroad_host_path, mrp_guest_path) = find_mythroad_mount(mrp_host_path);
        let working_directory = home_directory.clone();

        if !mythroad_host_path.is_dir() {
            panic!(
                "Mythroad directory does not exist: {:?}",
                mythroad_host_path
            );
        }

        log!(
            "MYTHROAD mount {:?} at {:?} (lazy root)",
            mythroad_host_path,
            home_directory,
        );

        // Map guest `/` (`c:/` outside `/mythroad`, e.g. `c:/RX/syspath.dat`, `c:/RX/reload`)
        // to an isolated writable sandbox under `mythroad/.disk/c_root` created lazily on first
        // write, keeping host `ux0:/data/Mrpemu/` (`config.json`, `logs/`) completely isolated.
        let c_root_host = mythroad_host_path.join(".disk").join("c_root");
        let mut root_children = if c_root_host.is_dir() {
            FsNode::load_host_dir_shallow(&c_root_host, true)
        } else {
            DirChildren::new()
        };
        let _ = root_children.remove_ci("mythroad");
        root_children.insert(
            "mythroad".to_string(),
            FsNode::lazy_host_dir(mythroad_host_path.clone(), true),
        );
        let root_lock = OnceLock::new();
        let _ = root_lock.set(root_children);
        let root = FsNode::Directory {
            children: root_lock,
            lazy_source: None,
            writeable: Some(c_root_host),
        };

        log_dbg!("Initial filesystem layout: {:#?}", root);

        (
            Fs {
                root,
                working_directory,
                home_directory,
                mythroad_host_path,
                host_case_insensitive: cfg!(any(target_os = "vita", target_os = "windows")),
                mrp_header_cache: RefCell::new(None),
                mrp_header_cache_dirty: Cell::new(0),
                ram_file_cache: RefCell::new(Vec::with_capacity(MAX_PINNED_RAM_FILES)),
                verified_sky_bmps: RefCell::new(HashSet::new()),
            },
            mrp_guest_path,
        )
    }

    /// Pin an already-loaded read-only file's bytes in RAM so subsequent guest
    /// `mr_open`/`mr_seek`/`mr_read`/`mr_getLen` calls on `path` avoid host storage I/O.
    pub fn cache_readonly_file(&self, path: &GuestPath, data: std::sync::Arc<[u8]>) {
        if let Some(host_path) = self.host_file_path(path) {
            self.cache_readonly_host_file(host_path, data);
        }
    }

    fn cache_readonly_host_file(&self, host_path: PathBuf, data: std::sync::Arc<[u8]>) {
        let mut cache = self.ram_file_cache.borrow_mut();
        if let Some(pos) = cache.iter().position(|(p, _)| paths_eq_ascii_ci(p, &host_path)) {
            let (_, slot) = &mut cache[pos];
            *slot = data;
            return;
        }
        if cache.len() >= MAX_PINNED_RAM_FILES {
            cache.remove(0);
        }
        cache.push((host_path, data));
    }

    #[inline]
    fn get_cached_readonly_file(&self, host_path: &Path) -> Option<std::sync::Arc<[u8]>> {
        let cache = self.ram_file_cache.borrow();
        cache
            .iter()
            .find(|(p, _)| {
                p == host_path || (self.host_case_insensitive && paths_eq_ascii_ci(p, host_path))
            })
            .map(|(_, data)| std::sync::Arc::clone(data))
    }

    #[inline]
    fn has_cached_readonly_file(&self, host_path: &Path) -> bool {
        let cache = self.ram_file_cache.borrow();
        cache.iter().any(|(p, _)| {
            p == host_path || (self.host_case_insensitive && paths_eq_ascii_ci(p, host_path))
        })
    }

    fn invalidate_cached_readonly_file(&self, host_path: &Path) {
        self.ram_file_cache
            .borrow_mut()
            .retain(|(p, _)| !paths_eq_ascii_ci(p, host_path));
    }

    fn note_writable_open(&self, host_path: &Path) {
        self.invalidate_mrp_header_cache(host_path);
        if host_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("sky.bmp"))
        {
            self.verified_sky_bmps
                .borrow_mut()
                .insert(host_path.to_path_buf());
        }
    }

    /// Detect and remove an aborted all-zero `cache/<dir>/sky.bmp` left behind by an
    /// interrupted SkyEngine unpack (where bytes `0..4` hold the `sky.skf` timestamp
    /// and bytes `4..EOF` are 100% zero), allowing `flaengine.mrp` to unpack cleanly.
    fn purge_poisoned_sky_bmp_if_needed(
        &self,
        resolved_components: &[&str],
        host_path: &Path,
    ) -> bool {
        if resolved_components.len() != 4
            || resolved_components[0] != "mythroad"
            || !resolved_components[1].eq_ignore_ascii_case("cache")
            || !resolved_components[3].eq_ignore_ascii_case("sky.bmp")
        {
            return false;
        }
        if self.verified_sky_bmps.borrow().contains(host_path) {
            return false;
        }
        let Ok(mut file) = File::open(host_path) else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if meta.len() <= 64 {
            self.verified_sky_bmps
                .borrow_mut()
                .insert(host_path.to_path_buf());
            return false;
        }
        if file.seek(SeekFrom::Start(4)).is_err() {
            return false;
        }
        let mut buf = [0u8; 4096];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if buf[..n].iter().any(|&b| b != 0) {
                        self.verified_sky_bmps
                            .borrow_mut()
                            .insert(host_path.to_path_buf());
                        return false;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        drop(file);
        if std::fs::remove_file(host_path).is_ok() {
            if let Some(parent) = host_path.parent() {
                invalidate_shallow_dir_cache(parent);
            }
            log!(
                "FS: removed corrupted all-zero SkyEngine cache file {:?}",
                host_path
            );
            return true;
        }
        false
    }

    /// Lazily share `.mrp_headers.bin` (via the zero-copy process-wide `Arc` snapshot)
    /// on first `.mrp` header access, avoiding both disk I/O and HashMap cloning at game launch.
    fn with_mrp_header_cache<R>(
        &self,
        f: impl FnOnce(&mut DirMrpHeaderCache) -> R,
    ) -> R {
        let mut guard = self.mrp_header_cache.borrow_mut();
        let cache = guard.get_or_insert_with(|| {
            let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
            let shared = load_or_get_global_headers(&mut global, &self.mythroad_host_path);
            DirMrpHeaderCache::from_shared(std::sync::Arc::clone(shared))
        });
        f(cache)
    }

    pub fn flush_mrp_header_cache(&self) {
        let dirty = self.mrp_header_cache_dirty.replace(0);
        if dirty == 0 {
            return;
        }
        let overrides: Vec<(Box<str>, Option<std::sync::Arc<CachedMrpHeader>>)> = {
            let guard = self.mrp_header_cache.borrow();
            let Some(cache) = guard.as_ref() else {
                return;
            };
            cache
                .overrides_by_name
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = {
            let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
            let snap_arc = load_or_get_global_headers(&mut global, &self.mythroad_host_path);
            if !overrides.is_empty() {
                let snap = std::sync::Arc::make_mut(snap_arc);
                for (name, ov) in overrides {
                    match ov {
                        Some(entry) => snap.insert_str(&name, entry),
                        None => {
                            snap.remove_ci(&name);
                        }
                    }
                }
            }
            std::sync::Arc::clone(snap_arc)
        };
        if !snapshot.by_name.is_empty()
            || mrp_header_cache_dir(&self.mythroad_host_path)
                .join(MRP_HEADER_CACHE_FILE)
                .is_file()
        {
            write_mrp_header_cache_snapshot_locked(&self.mythroad_host_path, &snapshot);
        }
    }

    fn open_host_readonly(&self, host_path: &Path) -> Result<GuestFile, ()> {
        if let Some(data) = self.get_cached_readonly_file(host_path) {
            return Ok(GuestFile::from_memory(data));
        }
        if is_mrp_path(host_path) {
            let is_small_plugin_mrp = host_path
                .parent()
                .and_then(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| n.eq_ignore_ascii_case("plugins"))
                        .zip(p.parent())
                })
                .is_some_and(|(_, gp)| gp == self.mythroad_host_path);
            if is_small_plugin_mrp {
                if let Ok(meta) = fs::metadata(host_path) {
                    if meta.is_file() && meta.len() <= MAX_PLUGIN_MRP_RAM_CACHE_BYTES {
                        if let Ok(bytes) = fs::read(host_path) {
                            let arc: std::sync::Arc<[u8]> = bytes.into();
                            self.cache_readonly_host_file(
                                host_path.to_path_buf(),
                                std::sync::Arc::clone(&arc),
                            );
                            return Ok(GuestFile::from_memory(arc));
                        }
                    }
                }
            }
            if let Some(entry) =
                self.with_mrp_header_cache(|cache| cache.get(&self.mythroad_host_path, host_path))
            {
                return Ok(GuestFile::from_cached_prefix(
                    host_path.to_path_buf(),
                    entry,
                    None,
                ));
            }
            let mut file = log_host_io_err(File::open(host_path), host_path)?;
            let mut header = [0u8; MRP_HEADER_CACHE_LEN];
            let mut filled = 0usize;
            while filled < MRP_HEADER_CACHE_LEN {
                match file.read(&mut header[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        log!("FS: I/O failure reading header of {:?}: {}", host_path, e);
                        return Err(());
                    }
                }
            }
            // Query file size via fstat on the already-open descriptor (zero directory scan).
            let file_size = file.metadata().map(|m| m.len()).unwrap_or(filled as u64);
            let entry = std::sync::Arc::new(CachedMrpHeader {
                header,
                header_len: filled,
                file_size,
            });
            let inserted_root_name = self.with_mrp_header_cache(|cache| {
                if cache.len() < MRP_HEADER_CACHE_MAX_ENTRIES {
                    let root_name = cache.insert(
                        &self.mythroad_host_path,
                        host_path,
                        std::sync::Arc::clone(&entry),
                    );
                    if root_name.is_some() {
                        self.mrp_header_cache_dirty.set(self.mrp_header_cache_dirty.get() + 1);
                    }
                    root_name
                } else {
                    None
                }
            });
            if let Some(name) = inserted_root_name {
                let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
                let snap_arc = load_or_get_global_headers(&mut global, &self.mythroad_host_path);
                let snap = std::sync::Arc::make_mut(snap_arc);
                if snap.by_name.len() < MRP_HEADER_CACHE_MAX_ENTRIES
                    || snap.by_name.contains_key(name.as_str())
                {
                    snap.insert_str(&name, std::sync::Arc::clone(&entry));
                }
            }
            return Ok(GuestFile::from_cached_prefix(
                host_path.to_path_buf(),
                entry,
                Some(BufferedReadFile::new(file, filled as u64, Some(file_size))),
            ));
        }
        let host_file = log_host_io_err(File::open(host_path), host_path)?;
        Ok(GuestFile::from_readonly_host_file(host_file))
    }

    fn invalidate_mrp_header_cache(&self, host_path: &Path) {
        self.invalidate_cached_readonly_file(host_path);
        if is_mrp_path(host_path) {
            let (removed, root_name) = self
                .with_mrp_header_cache(|cache| cache.remove(&self.mythroad_host_path, host_path));
            if removed {
                self.mrp_header_cache_dirty.set(self.mrp_header_cache_dirty.get() + 1);
            }
            if let Some(name) = root_name {
                let _lock = MRP_HEADER_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let mut global = global_mrp_headers().lock().unwrap_or_else(|e| e.into_inner());
                let snap_arc = load_or_get_global_headers(&mut global, &self.mythroad_host_path);
                std::sync::Arc::make_mut(snap_arc).remove_ci(&name);
            }
        }
    }

    /// Get the absolute path of the guest app's (sandboxed) home directory.
    pub fn home_directory(&self) -> &GuestPath {
        &self.home_directory
    }

    pub fn working_directory(&self) -> &GuestPath {
        &self.working_directory
    }

    /// Resolve a file path relative to the current working directory.
    ///
    /// Mythroad treat leading separators as part of a relative path.
    pub fn resolve_from_working_directory<P: AsRef<GuestPath>>(&self, path: P) -> GuestPathBuf {
        let relative_path = path.as_ref().as_str().trim_start_matches(['/', '\\']);
        let components = resolve_path(GuestPath::new(relative_path), Some(&self.working_directory));
        GuestPathBuf::from(format!("/{}", components.join("/")))
    }

    /// Attempts to change the working directory.
    pub fn change_working_directory(&mut self, new_path: &GuestPath) -> Result<&GuestPath, ()> {
        // Resolve into owned components so the lookup below does not keep an
        // immutable borrow of `self` alive across the on-demand `create_dir_all`.
        let resolved_owned: Vec<String> = resolve_path_raw(new_path, Some(&self.working_directory))
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut resolved: Vec<&str> = resolved_owned.iter().map(String::as_str).collect();
        // Emulated drives collapse onto the library root, so a chdir into
        // `<root>/.disk/a/mythroad` must be accepted while the literal path is
        // still what the guest reads back through getcwd.
        let mut collapsed: Vec<&str> = resolved.clone();
        collapse_emulated_drive(&mut collapsed);

        if !matches!(
            self.resolve_direct_components(&collapsed),
            Some(ResolvedNode::Tree(FsNode::Directory { .. }) | ResolvedNode::DirectDir { .. })
        ) {
            // DSM maps drive letters onto `<root>/.disk/<letter>/`, and a real device
            // creates those card directories on demand. Launchers chdir into them
            // before writing, so failing outright here silently breaks every `a:`/`b:`
            // I/O path for the rest of the session.
            let is_dsm_drive_path = resolved
                .windows(2)
                .any(|pair| pair[0] == ".disk" && pair[1].len() == 1);
            if !is_dsm_drive_path || self.create_dir_all(new_path).is_err() {
                return Err(());
            }
            if !matches!(
                self.resolve_direct_components(&collapsed),
                Some(ResolvedNode::Tree(FsNode::Directory { .. }) | ResolvedNode::DirectDir { .. })
            ) {
                return Err(());
            }
        }

        let new_path = if resolved.is_empty() {
            String::from("/")
        } else {
            let mut new_path = String::with_capacity(resolved.iter().map(|c| c.len() + 1).sum());
            for component in resolved.drain(..) {
                new_path.push('/');
                new_path.push_str(component);
            }
            new_path
        };
        self.working_directory = GuestPathBuf::from(new_path);
        Ok(&self.working_directory)
    }

    /// Resolve a path WITHOUT eagerly materializing unmaterialized lazy directories when
    /// exact-case host path components exist. Falls back to materializing `dir_children()`
    /// only when exact lookup misses (preserving case-insensitive lookups on case-sensitive
    /// host filesystems like Linux).
    fn resolve_direct_components(&self, resolved_path_components: &[&str]) -> Option<ResolvedNode<'_>> {
        let mut node = &self.root;
        for (idx, &component) in resolved_path_components.iter().enumerate() {
            match node {
                FsNode::Directory {
                    children,
                    lazy_source,
                    ..
                } => {
                    if let Some(map) = children.get() {
                        node = find_child(map, component)?;
                    } else if let Some((base_host, writeable)) = lazy_source {
                        let remaining = &resolved_path_components[idx..];
                        if remaining
                            .iter()
                            .any(|&c| is_hidden_internal_name(c) || is_unsafe_component(c))
                        {
                            return None;
                        }
                        let mut candidate = base_host.clone();
                        for &seg in remaining {
                            candidate.push(seg);
                        }
                        if self.has_cached_readonly_file(&candidate) {
                            return Some(ResolvedNode::DirectFile {
                                host_path: candidate,
                                writeable: *writeable,
                                meta_info: None,
                            });
                        }
                        match fs::metadata(&candidate) {
                            Ok(meta) => {
                                if meta.is_file() {
                                    if self.purge_poisoned_sky_bmp_if_needed(
                                        resolved_path_components,
                                        &candidate,
                                    ) {
                                        return None;
                                    }
                                    return Some(ResolvedNode::DirectFile {
                                        host_path: candidate,
                                        writeable: *writeable,
                                        meta_info: Some((meta.len(), meta.modified().ok())),
                                    });
                                } else if meta.is_dir() {
                                    return Some(ResolvedNode::DirectDir {
                                        host_path: candidate,
                                        writeable: *writeable,
                                    });
                                }
                                return None;
                            }
                            Err(e)
                                if self.host_case_insensitive
                                    && e.kind() == std::io::ErrorKind::NotFound =>
                            {
                                // On ASCII-case-insensitive storage (Vita exFAT/FAT32), a direct
                                // NotFound means no case-variant exists; avoid materializing the
                                // entire directory just to return None.
                                return None;
                            }
                            Err(_) => {}
                        }
                        // Case-sensitive host FS: materialize the directory for case-insensitive fallback.
                        let map = node.dir_children()?;
                        node = find_child(map, component)?;
                    } else {
                        return None;
                    }
                }
                FsNode::File { .. } => return None,
            }
        }
        if let FsNode::File {
            location: FileLocation::Path(p),
            ..
        } = node
        {
            if self.purge_poisoned_sky_bmp_if_needed(resolved_path_components, p) {
                return None;
            }
        }
        Some(ResolvedNode::Tree(node))
    }

    fn resolve_direct(&self, path: &GuestPath) -> Option<ResolvedNode<'_>> {
        self.resolve_direct_components(&resolve_path(path, Some(&self.working_directory)))
    }

    /// [Self::lookup_node] with a pre-resolved path (always returns a VFS tree node,
    /// materializing intermediate lazy directories along the path).
    fn lookup_node_inner(&self, resolved_path_components: &[&str]) -> Option<&FsNode> {
        let mut node = &self.root;
        for component in resolved_path_components {
            let children = node.dir_children()?;
            node = find_child(children, component)?
        }
        Some(node)
    }

    /// Get the node at a given path, if it exists.
    fn lookup_node(&self, path: &GuestPath) -> Option<&FsNode> {
        self.lookup_node_inner(&resolve_path(path, Some(&self.working_directory)))
    }

    /// Resolve the parent directory of `path` directly on the host filesystem if an
    /// ancestor is an unmaterialized lazy directory, avoiding `read_dir` of large
    /// directories during `open_with_options`, `create_dir`, `remove`, and `rename`.
    /// On case-insensitive host storage (Vita `ux0:`), also reports missing/invalid
    /// parent directories directly so SDK probes like `remove("system/ntp/hide.sys0")`
    /// never trigger a 1,200-entry `read_dir` of `/mythroad`.
    fn resolve_direct_parent(&self, path: &GuestPath) -> Option<DirectParent> {
        let components = resolve_path(path, Some(&self.working_directory));
        let (&final_component, parent_components) = components.split_last()?;
        if is_hidden_internal_name(final_component) || is_unsafe_component(final_component) {
            return None;
        }
        let mut node = &self.root;
        for (idx, &component) in parent_components.iter().enumerate() {
            match node {
                FsNode::Directory {
                    children,
                    lazy_source,
                    ..
                } => {
                    if let Some(map) = children.get() {
                        node = match find_child(map, component) {
                            Some(child) => child,
                            None => return Some(DirectParent::MissingParentDir),
                        };
                    } else if let Some((base_host, writeable)) = lazy_source {
                        let remaining_parent = &parent_components[idx..];
                        if remaining_parent
                            .iter()
                            .any(|&c| is_hidden_internal_name(c) || is_unsafe_component(c))
                        {
                            return Some(DirectParent::MissingParentDir);
                        }
                        let mut parent_host = base_host.clone();
                        for &seg in remaining_parent {
                            parent_host.push(seg);
                        }
                        match fs::metadata(&parent_host) {
                            Ok(meta) if meta.is_dir() => {
                                return Some(DirectParent::Exists {
                                    parent_host,
                                    writeable: *writeable,
                                    final_component: final_component.to_string(),
                                });
                            }
                            Ok(_) => {
                                if self.host_case_insensitive {
                                    return Some(DirectParent::InvalidParentDir);
                                }
                                return None;
                            }
                            Err(_) => {
                                if self.host_case_insensitive {
                                    return Some(DirectParent::MissingParentDir);
                                }
                                return None;
                            }
                        }
                    } else {
                        return Some(DirectParent::MissingParentDir);
                    }
                }
                FsNode::File { .. } => return Some(DirectParent::MissingParentDir),
            }
        }
        // Check if the resolved parent node itself is an unmaterialized lazy dir.
        if let FsNode::Directory {
            children,
            lazy_source: Some((base_host, writeable)),
            ..
        } = node
        {
            if children.get().is_none() {
                return Some(DirectParent::Exists {
                    parent_host: base_host.clone(),
                    writeable: *writeable,
                    final_component: final_component.to_string(),
                });
            }
        }
        None
    }

    /// Get the parent of the node at a given path, if it exists, and return it
    /// together with the final path component. This is an alternative to
    /// [Self::lookup_node] useful when writing to a file, where it might not
    /// exist yet (but its parent directory does).
    fn lookup_parent_node(&mut self, path: &GuestPath) -> Option<(&mut FsNode, String)> {
        let components = resolve_path(path, Some(&self.working_directory));
        let (&final_component, parent_components) = components.split_last()?;

        let mut parent = &mut self.root;
        for &component in parent_components {
            let (children, _) = parent.dir_children_mut()?;
            parent = find_child_mut(children, component)?
        }

        Some((parent, final_component.to_string()))
    }

    pub fn exists(&self, path: &GuestPath) -> bool {
        self.resolve_direct(path).is_some()
    }

    /// Returns access information about the file/directory at the path
    /// (exists, read, write, execute)
    pub fn access(&self, path: &GuestPath) -> (bool, bool, bool, bool) {
        match self.resolve_direct(path) {
            None => (false, false, false, false),
            Some(ResolvedNode::Tree(node)) => match node {
                FsNode::File {
                    location: _,
                    writeable,
                } => (true, true, *writeable, false),
                FsNode::Directory { writeable, .. } => (true, true, writeable.is_some(), true),
            },
            Some(ResolvedNode::DirectFile { writeable, .. }) => (true, true, writeable, false),
            Some(ResolvedNode::DirectDir { writeable, .. }) => (true, true, writeable, true),
        }
    }

    /// Single-lookup classification (`File` / `Directory` / `None`) so `mr_info` avoids
    /// issuing two consecutive `resolve_direct` / `sceIoGetstat` calls on missing paths.
    pub fn node_kind(&self, path: &GuestPath) -> Option<FsNodeType> {
        match self.resolve_direct(path)? {
            ResolvedNode::Tree(FsNode::File { .. }) | ResolvedNode::DirectFile { .. } => {
                Some(FsNodeType::File)
            }
            ResolvedNode::Tree(FsNode::Directory { .. }) | ResolvedNode::DirectDir { .. } => {
                Some(FsNodeType::Directory)
            }
        }
    }

    /// Like [std::path::Path::is_file] but for the guest filesystem.
    pub fn is_file(&self, path: &GuestPath) -> bool {
        self.node_kind(path) == Some(FsNodeType::File)
    }

    /// Like [std::path::Path::is_dir] but for the guest filesystem.
    pub fn is_dir(&self, path: &GuestPath) -> bool {
        self.node_kind(path) == Some(FsNodeType::Directory)
    }

    pub fn size(&self, path: &GuestPath) -> Result<u64, ()> {
        let resolved = self.resolve_direct(path).ok_or(())?;
        let (host_path, cached_len): (&Path, Option<u64>) = match &resolved {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                ..
            }) => (p.as_path(), None),
            ResolvedNode::DirectFile {
                host_path,
                meta_info,
                ..
            } => (host_path.as_path(), meta_info.map(|(len, _)| len)),
            ResolvedNode::Tree(FsNode::Directory { .. }) | ResolvedNode::DirectDir { .. } => {
                return Err(());
            }
        };
        if let Some(data) = self.get_cached_readonly_file(host_path) {
            return Ok(data.len() as u64);
        }
        if is_mrp_path(host_path) {
            if let Some(size) = self.with_mrp_header_cache(|cache| {
                cache
                    .get(&self.mythroad_host_path, host_path)
                    .map(|entry| entry.file_size)
            }) {
                return Ok(size);
            }
        }
        if let Some(len) = cached_len {
            return Ok(len);
        }
        fs::metadata(host_path).map(|meta| meta.len()).map_err(|_| ())
    }

    /// Get the host path of a file if it exists (without materializing lazy parent dirs).
    pub(crate) fn host_file_path(&self, path: &GuestPath) -> Option<PathBuf> {
        match self.resolve_direct(path)? {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                ..
            }) => Some(p.clone()),
            ResolvedNode::DirectFile { host_path, .. } => Some(host_path),
            _ => None,
        }
    }

    /// Resolve a guest file path together with `(normalized_cache_key_path, len, modified)`
    /// using at most a single `fs::metadata` syscall and zero `canonicalize` syscalls.
    pub(crate) fn host_file_path_and_meta(
        &self,
        path: &GuestPath,
    ) -> Option<(PathBuf, PathBuf, u64, Option<std::time::SystemTime>)> {
        match self.resolve_direct(path)? {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                ..
            }) => {
                let meta = fs::metadata(p).ok()?;
                Some((
                    p.clone(),
                    normalize_host_cache_key(p),
                    meta.len(),
                    meta.modified().ok(),
                ))
            }
            ResolvedNode::DirectFile {
                host_path,
                meta_info,
                ..
            } => {
                let (len, modified) = match meta_info {
                    Some(info) => info,
                    None => {
                        let meta = fs::metadata(&host_path).ok()?;
                        (meta.len(), meta.modified().ok())
                    }
                };
                let norm = normalize_host_cache_key(&host_path);
                Some((host_path, norm, len, modified))
            }
            _ => None,
        }
    }

    /// Get an iterator over the names of files/directories in a directory.
    pub fn enumerate<P: AsRef<GuestPath>>(
        &self,
        path: P,
    ) -> Result<impl Iterator<Item = &str>, ()> {
        let Some(children) = self
            .lookup_node(path.as_ref())
            .and_then(FsNode::dir_children)
        else {
            return Err(());
        };
        Ok(children.keys().map(|name| name.as_str()))
    }

    /// Return a cached, deterministically sorted list of pre-encoded GBK entry names
    /// for `path`, avoiding repeated `Vec` / `String` / GBK allocations on directory rescans.
    pub(crate) fn enumerate_gbk_cached(
        &self,
        path: &GuestPath,
    ) -> Result<std::sync::Arc<[(Box<[u8]>, FsNodeType)]>, ()> {
        let children = self
            .lookup_node(path)
            .and_then(FsNode::dir_children)
            .ok_or(())?;
        Ok(children.gbk_listing())
    }

    /// Similar to [Fs::enumerate], but also returns fs node type.
    pub fn enumerate_with_types<P: AsRef<GuestPath>>(
        &self,
        path: P,
    ) -> Result<impl Iterator<Item = (&str, FsNodeType)>, ()> {
        let Some(children) = self
            .lookup_node(path.as_ref())
            .and_then(FsNode::dir_children)
        else {
            return Err(());
        };
        Ok(children.iter().map(|(name, node)| {
            (
                name.as_str(),
                match node {
                    FsNode::File { .. } => FsNodeType::File,
                    FsNode::Directory { .. } => FsNodeType::Directory,
                },
            )
        }))
    }

    /// Recursively list the paths of files/directories in a directory.
    /// The base path (`path`) is not included in the returned paths.
    pub fn enumerate_recursive<P: AsRef<GuestPath>>(
        &self,
        path: P,
    ) -> Result<Vec<GuestPathBuf>, ()> {
        let Some(children) = self
            .lookup_node(path.as_ref())
            .and_then(FsNode::dir_children)
        else {
            return Err(());
        };

        let mut paths = Vec::new();
        let mut component_stack: Vec<&str> = Vec::new();
        let mut iterator_stack = vec![children.iter()];

        loop {
            let current_iterator = iterator_stack.last_mut().unwrap();
            if let Some((next_component, next_node)) = current_iterator.next() {
                component_stack.push(next_component);
                paths.push(GuestPathBuf::from(component_stack.join("/")));
                if let Some(sub_children) = next_node.dir_children() {
                    iterator_stack.push(sub_children.iter());
                } else {
                    component_stack.pop();
                }
            } else {
                iterator_stack.pop();
                if component_stack.pop().is_none() {
                    break;
                }
            }
        }
        assert!(component_stack.is_empty() && iterator_stack.is_empty());

        Ok(paths)
    }

    /// Like [std::fs::read] but for the guest filesystem.
    pub fn read<P: AsRef<GuestPath>>(&self, path: P) -> Result<Vec<u8>, ()> {
        let mut file = self.open(path.as_ref())?;
        let mut result = Vec::new();
        file.read_to_end(&mut result).map_err(|_| ())?;
        Ok(result)
    }

    /// Like [std::fs::File::open] but for the guest filesystem.
    #[allow(dead_code)]
    pub fn open<P: AsRef<GuestPath>>(&self, path: P) -> Result<GuestFile, ()> {
        let host_path = match self.resolve_direct(path.as_ref()).ok_or(())? {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                ..
            }) => p.clone(),
            ResolvedNode::DirectFile { host_path, .. } => host_path,
            ResolvedNode::Tree(FsNode::Directory { .. }) | ResolvedNode::DirectDir { .. } => {
                return Err(());
            }
        };
        self.open_host_readonly(&host_path)
    }

    pub fn rename<P: AsRef<GuestPath> + Copy>(&mut self, from: P, to: P) -> Result<(), ()> {
        let from_host_path = match self.resolve_direct(from.as_ref()).ok_or(())? {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                writeable,
            }) => {
                if !*writeable {
                    return Err(());
                }
                p.clone()
            }
            ResolvedNode::DirectFile {
                host_path,
                writeable,
                ..
            } => {
                if !writeable {
                    return Err(());
                }
                host_path
            }
            _ => return Err(()),
        };

        let from_components = resolve_path(from.as_ref(), Some(&self.working_directory));
        let to_components = resolve_path(to.as_ref(), Some(&self.working_directory));
        // Prevent case-only renames from removing the existing VFS node.
        if from_components.len() == to_components.len()
            && from_components
                .iter()
                .zip(to_components)
                .all(|(from, to)| from.eq_ignore_ascii_case(to))
        {
            return Ok(());
        }

        if self.resolve_direct(to.as_ref()).is_none() {
            // In case target guest node do not exist, we need to create one
            let mut options = GuestOpenOptions::new();
            options.write().create().truncate();
            self.open_with_options(to, options)?;
        }

        let to_host_path_owned = match self.resolve_direct(to.as_ref()).ok_or(())? {
            ResolvedNode::Tree(FsNode::File {
                location: FileLocation::Path(p),
                writeable,
            }) => {
                if !*writeable {
                    return Err(());
                }
                p.clone()
            }
            ResolvedNode::DirectFile {
                host_path,
                writeable,
                ..
            } => {
                if !writeable {
                    return Err(());
                }
                host_path
            }
            _ => return Err(()),
        };

        let res = fs::rename(&from_host_path, &to_host_path_owned);
        if res.is_ok() {
            if let Some(p) = from_host_path.parent() {
                invalidate_shallow_dir_cache(p);
            }
            if let Some(p) = to_host_path_owned.parent() {
                invalidate_shallow_dir_cache(p);
            }
            self.invalidate_mrp_header_cache(&from_host_path);
            self.invalidate_mrp_header_cache(&to_host_path_owned);
            // Remove reference to the old from node only if its parent directory was materialized.
            if self.resolve_direct_parent(from.as_ref()).is_none() {
                if let Some((parent_from, component)) = self.lookup_parent_node(from.as_ref()) {
                    if let Some((children, _)) = parent_from.dir_children_mut() {
                        let _ = remove_child(children, &component);
                    }
                }
            }
        }
        res.map_err(|_| ())
    }

    /// Like [File::options] but for the guest filesystem.
    pub fn open_with_options<P: AsRef<GuestPath>>(
        &mut self,
        path: P,
        options: GuestOpenOptions,
    ) -> Result<GuestFile, ()> {
        let GuestOpenOptions {
            read,
            write,
            append,
            create,
            truncate,
        } = options;
        if !((!truncate && !create) || write || append) {
            return Err(());
        }

        let path = path.as_ref();

        // Read-only fast path: resolves directly on unmaterialized lazy dirs and
        // serves `.mrp` 240-byte headers from RAM cache without host directory scans.
        if read && !write && !append && !truncate && !create {
            if let Some(resolved) = self.resolve_direct(path) {
                return match resolved {
                    ResolvedNode::Tree(FsNode::File {
                        location: FileLocation::Path(host_path),
                        ..
                    }) => self.open_host_readonly(host_path),
                    ResolvedNode::DirectFile { host_path, .. } => {
                        self.open_host_readonly(&host_path)
                    }
                    ResolvedNode::Tree(FsNode::Directory { .. })
                    | ResolvedNode::DirectDir { .. } => Ok(GuestFile::from_directory()),
                };
            }
            return Err(());
        }

        // Direct fast path for write/create/append on unmaterialized lazy directories:
        // operates directly on the host path without scanning 1,000+ sibling entries.
        match self.resolve_direct_parent(path) {
            Some(DirectParent::MissingParentDir | DirectParent::InvalidParentDir) => {
                return Err(());
            }
            Some(DirectParent::Exists {
                parent_host,
                writeable: parent_writeable,
                final_component: new_filename,
            }) => {
                let candidate = parent_host.join(&new_filename);
                if let Ok(meta) = fs::metadata(&candidate) {
                    if meta.is_dir() {
                        return if write {
                            Err(())
                        } else {
                            Ok(GuestFile::from_directory())
                        };
                    }
                    if meta.is_file() {
                        if !parent_writeable && (append || write) {
                            log!("Warning: attempt to write to read-only file {:?}", path);
                            return Err(());
                        }
                        if write || append || truncate {
                            self.note_writable_open(&candidate);
                        }
                        let file = log_host_io_err(
                            File::options()
                                .read(read)
                                .write(write)
                                .append(append)
                                .create(create)
                                .truncate(truncate)
                                .open(&candidate),
                            &candidate,
                        )?;
                        return Ok(GuestFile::from_host_file(file));
                    }
                } else if create {
                    if !parent_writeable {
                        log!(
                            "Warning: attempt to create file at path {:?}, but directory is read-only",
                            path
                        );
                        return Err(());
                    }
                    let file = log_host_io_err(
                        File::options()
                            .read(read)
                            .write(write)
                            .append(append)
                            .create(true)
                            .truncate(truncate)
                            .open(&candidate),
                        &candidate,
                    )?;
                    invalidate_shallow_dir_cache(&parent_host);
                    if write || append || truncate || create {
                        self.note_writable_open(&candidate);
                    }
                    log_dbg!(
                        "Created file at path {:?} (host path: {:?})",
                        path,
                        candidate
                    );
                    return Ok(GuestFile::from_host_file(file));
                }
                // If `!create` and exact-case candidate did not exist, fail fast on case-insensitive
                // host storage (Vita ux0:) instead of materializing 1,000+ sibling entries.
                if self.host_case_insensitive {
                    return Err(());
                }
                // Otherwise fall through to materialized lookup for case-insensitive fallback.
            }
            None => {}
        }

        let (parent_node, new_filename) = self.lookup_parent_node(path).ok_or(())?;
        let (children, dir_host_path) = parent_node.dir_children_mut().ok_or(())?;

        // Open an existing file if possible

        if let Some(existing_file) = find_child(children, &new_filename) {
            match existing_file {
                FsNode::File {
                    ref location,
                    writeable,
                } => {
                    if !writeable && (append || write) {
                        log!("Warning: attempt to write to read-only file {:?}", path);
                        return Err(());
                    }
                    match location {
                        FileLocation::Path(host_path) => {
                            let host_path = host_path.clone();
                            if write || append || truncate || create {
                                self.note_writable_open(&host_path);
                            }
                            let file = log_host_io_err(
                                File::options()
                                    .read(read)
                                    .write(write)
                                    .append(append)
                                    .create(create)
                                    .truncate(truncate)
                                    .open(&host_path),
                                &host_path,
                            )?;
                            return Ok(GuestFile::from_host_file(file));
                        }
                    }
                }
                FsNode::Directory { .. } => {
                    if write {
                        return Err(());
                    } else {
                        return Ok(GuestFile::from_directory());
                    }
                }
            }
        };

        // Create a new file otherwise
        if !create {
            if let Some(ref dir) = dir_host_path {
                let candidate = dir.join(&new_filename);
                if candidate.is_file() {
                    let file = log_host_io_err(
                        File::options()
                            .read(read)
                            .write(write)
                            .append(append)
                            .create(false)
                            .truncate(truncate)
                            .open(&candidate),
                        &candidate,
                    )?;
                    let candidate_for_note = candidate.clone();
                    children.insert(
                        new_filename,
                        FsNode::File {
                            location: FileLocation::Path(candidate),
                            writeable: true,
                        },
                    );
                    if write || append || truncate {
                        self.note_writable_open(&candidate_for_note);
                    }
                    return Ok(GuestFile::from_host_file(file));
                }
            }
            return Err(());
        }

        let Some(dir_host_path) = dir_host_path else {
            log!(
                "Warning: attempt to create file at path {:?}, but directory is read-only",
                path
            );
            return Err(());
        };

        for c in new_filename.chars() {
            if std::path::is_separator(c) {
                log!("FS: refusing to create file at {:?}: filename contains separator {:?}", path, c);
                return Err(());
            }
        }

        let host_path = dir_host_path.join(&new_filename);
        let dir_host_path_owned = dir_host_path.clone();
        let mut created_parent_dir = false;

        let open_attempt = || {
            File::options()
                .read(read)
                .write(write)
                .append(append)
                .create(create)
                .truncate(truncate)
                .open(&host_path)
        };
        let open_res = match open_attempt() {
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::create_dir_all(&dir_host_path_owned).is_ok() {
                    created_parent_dir = true;
                    open_attempt()
                } else {
                    Err(e)
                }
            }
            other => other,
        };
        let file = log_host_io_err(open_res, &host_path)?;
        invalidate_shallow_dir_cache(&dir_host_path_owned);
        let host_path_for_note = host_path.clone();
        children.insert(
            new_filename,
            FsNode::File {
                location: FileLocation::Path(host_path),
                writeable: true,
            },
        );
        if created_parent_dir && dir_host_path_owned.starts_with(&self.mythroad_host_path) {
            invalidate_shallow_dir_cache(&self.mythroad_host_path);
        }
        if write || append || truncate || create {
            self.note_writable_open(&host_path_for_note);
        }
        Ok(GuestFile::from_host_file(file))
    }

    /// Removes a file or a directory. If the node is a directory, it must be
    /// empty.
    pub fn remove<P: AsRef<GuestPath>>(&mut self, path: P) -> Result<(), FsError> {
        let path = path.as_ref();
        {
            let comps = resolve_path(path, Some(&self.working_directory));
            if comps.len() == 1 && comps[0].eq_ignore_ascii_case("mythroad") {
                return Err(FsError::AccessDenied);
            }
        }

        match self.resolve_direct_parent(path) {
            Some(DirectParent::MissingParentDir) => return Err(FsError::NonexistentParentDir),
            Some(DirectParent::InvalidParentDir) => return Err(FsError::InvalidParentDir),
            Some(DirectParent::Exists {
                parent_host,
                writeable: parent_writeable,
                final_component: node_name,
            }) => {
                if !parent_writeable {
                    log!(
                        "Warning: attempt to delete file or directory at path {:?}, but parent directory is read-only",
                        path
                    );
                    return Err(FsError::ReadonlyParentDir);
                }
                let candidate = parent_host.join(&node_name);
                if let Ok(meta) = fs::metadata(&candidate) {
                    if meta.is_file() {
                        log_host_io_err(std::fs::remove_file(&candidate), &candidate)
                            .map_err(|_| FsError::AccessDenied)?;
                        invalidate_shallow_dir_cache(&parent_host);
                        self.invalidate_mrp_header_cache(&candidate);
                        log_dbg!("Deleted file at path {:?} (host path: {:?})", path, candidate);
                        return Ok(());
                    } else if meta.is_dir() {
                        // Check if directory has any entries without materializing sibling dirs.
                        let mut entries = std::fs::read_dir(&candidate)
                            .map_err(|_| FsError::AccessDenied)?;
                        if entries.next().is_some() {
                            return Err(FsError::DirectoryNotEmpty);
                        }
                        log_host_io_err(std::fs::remove_dir(&candidate), &candidate)
                            .map_err(|_| FsError::AccessDenied)?;
                        invalidate_shallow_dir_cache(&parent_host);
                        invalidate_shallow_dir_cache(&candidate);
                        log_dbg!(
                            "Deleted directory at path {:?} (host path: {:?})",
                            path,
                            candidate
                        );
                        return Ok(());
                    }
                }
                if self.host_case_insensitive {
                    return Err(FsError::DoesNotExist);
                }
                // Fall through to materialized lookup for case-insensitive match if needed.
            }
            None => {}
        }

        let (parent_node, node_name) = self
            .lookup_parent_node(path)
            .ok_or(FsError::NonexistentParentDir)?;

        // Parent directory is not a directory
        let (children, dir_writeable) = parent_node
            .dir_children_mut()
            .ok_or(FsError::InvalidParentDir)?;

        if dir_writeable.is_none() {
            log!("Warning: attempt to delete file or directroy at path {:?}, but parent directory is read-only", path);
            return Err(FsError::ReadonlyParentDir);
        };

        let Some(node) = find_child(children, &node_name) else {
            // There is no file/directory with this name
            return Err(FsError::DoesNotExist);
        };

        let mut removed_file_path: Option<PathBuf> = None;
        match node {
            FsNode::File {
                location,
                writeable,
            } => {
                // Read-only files can't be removed. (This is probably not
                // correct, but it is safer for now.)
                if !writeable {
                    return Err(FsError::AccessDenied);
                }

                let host_path = match location {
                    FileLocation::Path(host_path) => host_path,
                };

                log_host_io_err(std::fs::remove_file(host_path), host_path)
                    .map_err(|_| FsError::AccessDenied)?;
                removed_file_path = Some(host_path.clone());
                log_dbg!(
                    "Deleted file at path {:?} (host path: {:?})",
                    path,
                    host_path
                );
            }
            FsNode::Directory { writeable, .. } => {
                // Ensure lazy directory is inspected so non-empty dirs are never deleted.
                let sub_children = node.dir_children().ok_or(FsError::InvalidParentDir)?;
                if !sub_children.is_empty() {
                    return Err(FsError::DirectoryNotEmpty);
                }
                // Read-only directories can't be removed. (This is probably not
                // correct, but it is safer for now.)
                let Some(host_path) = writeable else {
                    return Err(FsError::AccessDenied);
                };

                log_host_io_err(std::fs::remove_dir(host_path), host_path)
                    .map_err(|_| FsError::AccessDenied)?;
                if let Some(p) = host_path.parent() {
                    invalidate_shallow_dir_cache(p);
                }
                invalidate_shallow_dir_cache(host_path);
                log_dbg!(
                    "Deleted directory at path {:?} (host path: {:?})",
                    path,
                    host_path
                );
            }
        }

        let _ = remove_child(children, &node_name);
        if let Some(removed) = removed_file_path {
            if let Some(p) = removed.parent() {
                invalidate_shallow_dir_cache(p);
            }
            self.invalidate_mrp_header_cache(&removed);
        }

        Ok(())
    }

    /// Like [std::fs::create_dir_all] but for the guest filesystem.
    pub fn create_dir_all<P: AsRef<GuestPath>>(&mut self, path: P) -> Result<(), FsError> {
        let path = path.as_ref();
        assert!(path.as_str().starts_with('/'));
        // TODO: use GuestPathBuf push() once implemented
        let mut tmp_vec = vec![""];
        let components = resolve_path(path, None);
        for component in components {
            tmp_vec.push(component);
            let res = self.create_dir(GuestPathBuf::from(tmp_vec.join("/")));
            match res {
                Ok(_) | Err(FsError::AlreadyExist) => {}
                _ => return res,
            }
        }
        Ok(())
    }

    /// Like [std::fs::create_dir] but for the guest filesystem.
    pub fn create_dir<P: AsRef<GuestPath>>(&mut self, path: P) -> Result<(), FsError> {
        let path = path.as_ref();

        match self.resolve_direct_parent(path) {
            Some(DirectParent::MissingParentDir) => return Err(FsError::NonexistentParentDir),
            Some(DirectParent::InvalidParentDir) => return Err(FsError::InvalidParentDir),
            Some(DirectParent::Exists {
                parent_host,
                writeable: parent_writeable,
                final_component: new_dir_name,
            }) => {
                if !parent_writeable {
                    log!("Warning: attempt to create directory at path {:?}, but parent directory is read-only", path);
                    return Err(FsError::ReadonlyParentDir);
                }
                let host_path = parent_host.join(&new_dir_name);
                if host_path.exists() {
                    return Err(FsError::AlreadyExist);
                }
                if let Err(e) = std::fs::create_dir(&host_path) {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        return Err(FsError::AlreadyExist);
                    }
                    log!("FS: failed to create directory {host_path:?}: {e}");
                    return Err(FsError::AccessDenied);
                }
                invalidate_shallow_dir_cache(&parent_host);
                log_dbg!(
                    "Created directory at path {:?} (host path: {:?})",
                    path,
                    host_path
                );
                return Ok(());
            }
            None => {}
        }

        let (parent_node, new_dir_name) = self
            .lookup_parent_node(path)
            .ok_or(FsError::NonexistentParentDir)?;

        // Parent directory is not a directory
        let (children, dir_host_path) = parent_node
            .dir_children_mut()
            .ok_or(FsError::InvalidParentDir)?;

        // There's already a file/directory with this name
        if find_child(children, &new_dir_name).is_some() {
            return Err(FsError::AlreadyExist);
        }

        let Some(dir_host_path) = dir_host_path else {
            log!("Warning: attempt to create directory at path {:?}, but parent directory is read-only", path);
            return Err(FsError::ReadonlyParentDir);
        };

        for c in new_dir_name.chars() {
            if std::path::is_separator(c) {
                log!("FS: refusing to create dir at {path:?}: name contains separator {c:?}");
                return Err(FsError::InvalidParentDir);
            }
        }

        let host_path = dir_host_path.join(&new_dir_name);
        let dir_host_path_owned = dir_host_path.clone();
        let mut created_parent_dir = false;

        let create_res = match std::fs::create_dir(&host_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::create_dir_all(&dir_host_path_owned).is_ok() {
                    created_parent_dir = true;
                    std::fs::create_dir(&host_path)
                } else {
                    Err(e)
                }
            }
            other => other,
        };
        if let Err(e) = create_res {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(FsError::AlreadyExist);
            }
            log!("FS: failed to create directory {host_path:?}: {e}");
            return Err(FsError::AccessDenied);
        }
        invalidate_shallow_dir_cache(&dir_host_path_owned);
        log_dbg!(
            "Created directory at path {:?} (host path: {:?})",
            path,
            host_path
        );
        let empty = OnceLock::new();
        let _ = empty.set(DirChildren::new());
        children.insert(
            new_dir_name,
            FsNode::Directory {
                children: empty,
                lazy_source: None,
                writeable: Some(host_path),
            },
        );
        if created_parent_dir && dir_host_path_owned.starts_with(&self.mythroad_host_path) {
            invalidate_shallow_dir_cache(&self.mythroad_host_path);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "fs_tests.rs"]
mod tests;
