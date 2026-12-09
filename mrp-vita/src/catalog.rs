//! Native-only mapping from opaque UI identifiers to a fixed games directory.
//! Screening is intentionally shallow; the core validates the full package.
use crate::control::{Game, GameMetadata};
use encoding_rs::GBK;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_PACKAGE_SIZE: u64 = 64 * 1024 * 1024;
const FIXED_HEADER_SIZE: usize = 240;
const INITIAL_SCREEN_BUDGET: usize = 10;

#[derive(Serialize, Deserialize, Clone)]
pub struct CatalogCacheEntry {
    pub file_size: u64,
    pub title: String,
    pub metadata: GameMetadata,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct CatalogCache {
    pub version: u32,
    /// Modification time of the games directory when `entries` was last
    /// enumerated, in nanoseconds since the Unix epoch. On a device with a
    /// large library the enumeration itself costs seconds of `ux0:` latency, so
    /// an unchanged directory is allowed to reuse the cache without reading it.
    /// Nanosecond precision keeps host filesystems honest; `ux0:` (FAT) only
    /// reports two-second steps, which is still enough for library edits.
    #[serde(default)]
    pub dir_mtime: Option<u64>,
    pub entries: HashMap<String, CatalogCacheEntry>,
    /// Directory mtime sampled when `entries` was enumerated. Deliberately not
    /// persisted: it lets the background indexer stamp `dir_mtime` after it
    /// finishes screening, but only while the directory is still untouched.
    #[serde(skip)]
    pub scanned_dir_mtime: Option<u64>,
}

/// Stamp the directory mtime once the whole listing is screened and nothing in
/// the directory changed since it was enumerated, so the next launch can skip
/// the enumeration entirely. Returns whether the stamp changed.
pub fn stamp_dir_mtime_if_settled(cache: &mut CatalogCache, dir: &Path) -> bool {
    let Some(sampled) = cache.scanned_dir_mtime else { return false };
    if cache.entries.is_empty() || cache.entries.values().any(|entry| entry.file_size == 0) {
        return false;
    }
    if dir_mtime_nanos(dir) != Some(sampled) || cache.dir_mtime == Some(sampled) {
        return false;
    }
    cache.dir_mtime = Some(sampled);
    true
}

/// Directory where host-owned cache files (`.catalog_cache.json`, etc.) live.
/// For a standard `.../mythroad` games directory, store caches in its parent
/// (`ux0:data/Mrpemu/`) so host writes neither bump `mythroad/` mtime nor show up
/// inside guest `opendir("")`. For standalone test directories, keep caches inside.
pub fn host_cache_dir(games_dir: &Path) -> PathBuf {
    let is_mythroad = games_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("mythroad"));
    if is_mythroad {
        if let Some(parent) = games_dir.parent() {
            if !parent.as_os_str().is_empty() && parent != std::env::temp_dir() {
                return parent.to_path_buf();
            }
        }
    }
    games_dir.to_path_buf()
}

pub fn catalog_cache_path(games_dir: &Path) -> PathBuf {
    host_cache_dir(games_dir).join(".catalog_cache.json")
}

/// Crash-safe write using `.tmp` + `set_len(0)` + `sync_all` + `rename` when
/// caches live outside `games_dir` (e.g., `ux0:data/Mrpemu/` for `.../mythroad`),
/// or in-place `set_len(0)` + `write_all` + `sync_all` when living inside
/// `games_dir` so directory entry renames do not perturb `games_dir`'s mtime.
pub(crate) fn write_catalog_cache_safe(games_dir: &Path, cache: &CatalogCache) {
    let Ok(json) = serde_json::to_vec(cache) else {
        return;
    };
    let cache_dir = host_cache_dir(games_dir);
    let dst = cache_dir.join(".catalog_cache.json");
    let use_atomic_rename = cache_dir != games_dir;
    let target = if use_atomic_rename {
        dst.with_extension("json.tmp")
    } else {
        dst.clone()
    };
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target)
    {
        let _ = file.set_len(0);
        if file.write_all(&json).is_ok() && file.flush().is_ok() {
            let _ = file.sync_all();
            drop(file);
            if use_atomic_rename {
                let _ = fs::rename(&target, &dst);
            }
        }
    }
}

fn read_catalog_cache_safe(games_dir: &Path) -> CatalogCache {
    let dst = catalog_cache_path(games_dir);
    let tmp = dst.with_extension("json.tmp");
    let legacy = games_dir.join(".catalog_cache.json");
    let mut candidates = vec![dst.clone(), tmp];
    if legacy != dst {
        candidates.push(legacy);
    }
    for path in candidates {
        if let Ok(s) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<CatalogCache>(&s) {
                return parsed;
            }
        }
    }
    CatalogCache::default()
}

fn prune_mopo_entries(root: &Path, cache: &mut CatalogCache) -> bool {
    let excluded = crate::mopo::mopo_excluded_catalog_names(root);
    let before = cache.entries.len();
    cache
        .entries
        .retain(|name, _| !excluded.contains(&name.to_ascii_lowercase()));
    cache.entries.len() != before
}

/// Seconds since the epoch for a directory's mtime, or `None` when the host
/// filesystem does not report one (then the scan always enumerates).
fn dir_mtime_nanos(dir: &Path) -> Option<u64> {
    fs::metadata(dir)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

pub struct Catalog {
    root: PathBuf,
    games: Vec<Game>,
    paths: Vec<PathBuf>,
    unindexed_items: Vec<(usize, PathBuf, String, u64)>,
    cache: CatalogCache,
    needs_reconcile: bool,
}
impl Catalog {
    /// Scan direct regular children only. Never follow package symlinks or recurse.
    pub fn scan(games_dir: impl AsRef<Path>) -> Result<Self, String> {
        Self::scan_inner(games_dir, false)
    }

    /// Fast startup open: if a non-empty `.catalog_cache.json` exists, populate
    /// immediately from cache without blocking Core 0 on `fs::read_dir` and let
    /// the background Core 2 indexer reconcile any on-disk additions/deletions.
    /// Falls back to `scan` on a fresh install with no cache.
    pub fn scan_fast_open(games_dir: impl AsRef<Path>) -> Result<Self, String> {
        let root = games_dir.as_ref().canonicalize().map_err(|e| format!("games directory: {e}"))?;
        let started = std::time::Instant::now();
        let mut cache = read_catalog_cache_safe(&root);
        let pruned_mopo = prune_mopo_entries(&root, &mut cache);
        if pruned_mopo {
            cache.version = 1;
            write_catalog_cache_safe(&root, &cache);
        }
        if cache.entries.is_empty() {
            return Self::scan_inner(root, false);
        }
        let dir_mtime = dir_mtime_nanos(&root);
        let fully_screened = cache.entries.values().all(|entry| entry.file_size > 0);
        let mtime_matches = matches!((dir_mtime, cache.dir_mtime), (Some(cur), Some(cached)) if cur == cached);
        let needs_reconcile = !(fully_screened && mtime_matches);
        let (games, paths) = Self::build_entries_from_cache(&root, &cache);
        crate::diagnostics::record(&format!(
            "catalog fast-open from cache: {} games, needs_reconcile={} dir_mtime={:?} cached_mtime={:?} ({} ms)",
            games.len(),
            needs_reconcile,
            dir_mtime,
            cache.dir_mtime,
            started.elapsed().as_millis(),
        ));
        Ok(Self {
            root,
            games,
            paths,
            unindexed_items: Vec::new(),
            cache,
            needs_reconcile,
        })
    }

    pub(crate) fn build_entries_from_cache(root: &Path, cache: &CatalogCache) -> (Vec<Game>, Vec<PathBuf>) {
        let mut names: Vec<&String> = cache.entries.keys().collect();
        names.sort_unstable();
        let mut games = Vec::with_capacity(names.len());
        let mut paths = Vec::with_capacity(names.len());
        for name in names {
            if let Some(entry) = cache.entries.get(name) {
                let id = format!("game-{:08x}", games.len());
                games.push(Game {
                    id,
                    title: entry.title.clone(),
                    metadata: Some(entry.metadata.clone()),
                });
                paths.push(root.join(name));
            }
        }
        (games, paths)
    }

    /// Enumerate the directory even when its mtime matches the cache.
    fn scan_inner(games_dir: impl AsRef<Path>, force: bool) -> Result<Self, String> {
        let root = games_dir.as_ref().canonicalize().map_err(|e| format!("games directory: {e}"))?;
        let started = std::time::Instant::now();

        let cache_dir = host_cache_dir(&root);
        let cache_path = catalog_cache_path(&root);
        let mut cache = read_catalog_cache_safe(&root);
        let pruned_mopo = prune_mopo_entries(&root, &mut cache);
        // Only pre-create placeholders inside `root` when caches actually live in `root`
        // (standalone non-mythroad directories); for `.../mythroad` caches live in parent
        // so host cache writes never perturb `root`'s directory mtime.
        if cache_dir == root {
            if !cache_path.exists() {
                let _ = fs::OpenOptions::new().create(true).append(true).open(&cache_path);
            }
            if !root.join(".mrp_headers.bin").exists() {
                let _ = fs::OpenOptions::new().create(true).append(true).open(root.join(".mrp_headers.bin"));
            }
        }
        let dir_mtime = dir_mtime_nanos(&root);
        let mut cache_modified = pruned_mopo;
        let original_cache_len = cache.entries.len();

        // Fast path: nothing was created, deleted or renamed in the games
        // directory since the cache was written, so the enumeration below would
        // produce exactly the cached set. `read_dir` over a thousand entries on
        // a memory card is the single largest startup cost, so skip it.
        if !force {
            let fully_screened = !cache.entries.is_empty()
                && cache.entries.values().all(|entry| entry.file_size > 0);
            if let (Some(current), Some(cached)) = (dir_mtime, cache.dir_mtime) {
                if current == cached && fully_screened {
                    let mut pairs: Vec<(String, CatalogCacheEntry)> = cache.entries.drain().collect();
                    pairs.sort_by(|a, b| a.0.cmp(&b.0));
                    let mut games = Vec::with_capacity(pairs.len());
                    let mut paths = Vec::with_capacity(pairs.len());
                    let mut final_cache = HashMap::with_capacity(pairs.len());
                    for (name, entry) in pairs {
                        let id = format!("game-{:08x}", games.len());
                        games.push(Game {
                            id,
                            title: entry.title.clone(),
                            metadata: Some(entry.metadata.clone()),
                        });
                        paths.push(root.join(&name));
                        final_cache.insert(name, entry);
                    }
                    let reused_cache = CatalogCache {
                        version: 1,
                        dir_mtime,
                        entries: final_cache,
                        scanned_dir_mtime: dir_mtime,
                    };
                    if pruned_mopo {
                        write_catalog_cache_safe(&root, &reused_cache);
                    }
                    crate::diagnostics::record(&format!(
                        "catalog reused from cache: {} games, directory mtime unchanged ({} ms)",
                        games.len(),
                        started.elapsed().as_millis()
                    ));
                    return Ok(Self {
                        root,
                        games,
                        paths,
                        unindexed_items: Vec::new(),
                        cache: reused_cache,
                        needs_reconcile: false,
                    });
                }
            }
            crate::diagnostics::record(&format!(
                "catalog cache miss: entries={} fully_screened={} dir_mtime={:?} cached_mtime={:?}",
                cache.entries.len(),
                fully_screened,
                dir_mtime,
                cache.dir_mtime,
            ));
        }

        let entries = fs::read_dir(&root).map_err(|e| format!("games directory: {e}"))?;
        let excluded_mopo = crate::mopo::mopo_excluded_catalog_names(&root);
        let mut raw_files = Vec::new();

        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let raw_name = entry.file_name();
            let file_name = match raw_name.into_string() {
                Ok(name) => name,
                Err(_) => continue,
            };
            if !file_name.ends_with(".mrp") && !file_name.ends_with(".MRP") {
                continue;
            }
            if excluded_mopo.contains(&file_name.to_ascii_lowercase()) {
                continue;
            }

            // Zero syscalls & zero clones: move directly out of cache HashMap
            let cached_opt = cache.entries.remove(&file_name);
            let path = root.join(&file_name);
            raw_files.push((path, file_name, cached_opt));
        }

        raw_files.sort_by(|a, b| a.1.cmp(&b.1));

        let mut paths = Vec::with_capacity(raw_files.len());
        let mut games = Vec::with_capacity(raw_files.len());
        let mut unindexed_items = Vec::new();
        let mut screened_count = 0;
        let mut final_cache = HashMap::with_capacity(raw_files.len());

        for (path, file_name, cached_opt) in raw_files {
            // 1. Check cache first (zero disk reads)
            if let Some(cached) = cached_opt {
                let id = format!("game-{:08x}", games.len());
                games.push(Game {
                    id,
                    title: cached.title.clone(),
                    metadata: Some(cached.metadata.clone()),
                });
                final_cache.insert(file_name, cached);
                paths.push(path);
                continue;
            }

            // 2. If not cached, screen immediately only for first INITIAL_SCREEN_BUDGET files
            if screened_count < INITIAL_SCREEN_BUDGET {
                if let Ok((title, metadata)) = screened(&path) {
                    final_cache.insert(file_name, CatalogCacheEntry {
                        file_size: metadata.file_size,
                        title: title.clone(),
                        metadata: metadata.clone(),
                    });
                    cache_modified = true;
                    screened_count += 1;
                    let id = format!("game-{:08x}", games.len());
                    games.push(Game {
                        id,
                        title,
                        metadata: Some(metadata),
                    });
                    paths.push(path);
                }
                continue;
            }

            // 3. Beyond initial budget: fast fallback with filename title, queue for background thread.
            // ZERO metadata() / stat() calls here!
            let id = format!("game-{:08x}", games.len());
            let fallback_title = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let initial_meta = GameMetadata {
                app_id: None,
                version: None,
                vendor: String::new(),
                description: String::new(),
                file_name: file_name.clone(),
                file_size: 0,
            };
            unindexed_items.push((games.len(), path.clone(), file_name, 0));
            games.push(Game {
                id,
                title: fallback_title,
                metadata: Some(initial_meta),
            });
            paths.push(path);
        }

        if final_cache.len() != original_cache_len {
            cache_modified = true;
        }

        cache.entries = final_cache;
        // Only trust the mtime gate when the directory did not change while it
        // was being enumerated AND every entry is fully screened: entries still
        // queued for the background indexer are absent from `entries`, so
        // stamping the mtime would hide freshly copied games on the next boot.
        cache.scanned_dir_mtime = dir_mtime;
        let stamp = dir_mtime
            .filter(|before| unindexed_items.is_empty() && dir_mtime_nanos(&root).as_ref() == Some(before));
        let stamp_changed = stamp != cache.dir_mtime;
        cache.dir_mtime = stamp;

        if cache_modified || stamp_changed || (cache_dir != root && !cache_path.is_file()) {
            cache.version = 1;
            write_catalog_cache_safe(&root, &cache);
        }

        Ok(Self { root, games, paths, unindexed_items, cache, needs_reconcile: false })
    }
    pub fn needs_reconcile(&self) -> bool {
        self.needs_reconcile
    }
    pub fn has_unindexed(&self) -> bool {
        !self.unindexed_items.is_empty()
    }
    pub fn unindexed_items(&self) -> &[(usize, PathBuf, String, u64)] {
        &self.unindexed_items
    }
    pub fn mrp_files(&self) -> Vec<(PathBuf, String)> {
        self.paths
            .iter()
            .filter_map(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|name| (p.clone(), name.to_owned()))
            })
            .collect()
    }
    pub fn cache(&self) -> &CatalogCache {
        &self.cache
    }
    pub fn games_dir(&self) -> &Path { &self.root }
    pub(crate) fn apply_snapshot(&mut self, games: Vec<Game>, paths: Vec<PathBuf>, cache: CatalogCache) {
        self.games = games;
        self.paths = paths;
        self.cache = cache;
        self.unindexed_items.clear();
        self.needs_reconcile = false;
    }
    fn rebuild_from_cache_and_persist(&mut self) {
        let (games, paths) = Self::build_entries_from_cache(&self.root, &self.cache);
        self.games = games;
        self.paths = paths;
        self.unindexed_items.clear();
        if self.cache.entries.values().all(|e| e.file_size > 0) && !self.needs_reconcile {
            let now_mtime = dir_mtime_nanos(&self.root);
            self.cache.dir_mtime = now_mtime;
            self.cache.scanned_dir_mtime = now_mtime;
        }
        self.cache.version = 1;
        write_catalog_cache_safe(&self.root, &self.cache);
    }
    pub fn rescan(&mut self) -> Result<(), String> {
        #[cfg(feature = "skymrp")]
        skymrp::invalidate_host_dir_cache(&self.root, None);
        // Deliberate rescans (refresh button, index clearing) must enumerate:
        // a FAT directory mtime has 2 second granularity, so a mutation right
        // after the previous scan can leave it unchanged.
        let new_catalog = Self::scan_inner(&self.root, true)?;
        self.games = new_catalog.games;
        self.paths = new_catalog.paths;
        self.unindexed_items = new_catalog.unindexed_items;
        self.cache = new_catalog.cache;
        self.needs_reconcile = false;
        Ok(())
    }
    pub fn delete_game(&mut self, id: &str) -> Result<(), String> {
        let path = self.resolve(id)?;
        fs::remove_file(&path).map_err(|e| format!("delete failed: {e}"))?;
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            #[cfg(feature = "skymrp")]
            skymrp::invalidate_host_dir_cache(&self.root, Some(name));
            self.cache.entries.remove(name);
            self.rebuild_from_cache_and_persist();
            Ok(())
        } else {
            self.rescan()
        }
    }
    pub fn rename_game(&mut self, id: &str, new_name: &str) -> Result<(), String> {
        let path = self.resolve(id)?;
        let clean_name = new_name.trim();
        if clean_name.is_empty() || clean_name.contains('/') || clean_name.contains('\\') || clean_name.contains('\0') {
            return Err("invalid filename".into());
        }
        let final_name = if clean_name.ends_with(".mrp") || clean_name.ends_with(".MRP") {
            clean_name.to_string()
        } else {
            format!("{clean_name}.mrp")
        };
        let new_path = self.root.join(&final_name);
        if new_path.exists() && new_path != path {
            return Err("file already exists with that name".into());
        }
        fs::rename(&path, &new_path).map_err(|e| format!("rename failed: {e}"))?;
        if let Some(old_name) = path.file_name().and_then(|n| n.to_str()) {
            #[cfg(feature = "skymrp")]
            skymrp::invalidate_host_dir_cache(&self.root, Some(old_name));
            let old_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(mut entry) = self.cache.entries.remove(old_name) {
                entry.metadata.file_name = final_name.clone();
                if entry.title == old_stem {
                    if let Some(new_stem) = new_path.file_stem().and_then(|s| s.to_str()) {
                        entry.title = new_stem.to_owned();
                    }
                }
                self.cache.entries.insert(final_name, entry);
                self.rebuild_from_cache_and_persist();
                return Ok(());
            }
        }
        self.rescan()
    }
    /// Incrementally screen and insert a single newly downloaded `.mrp` file
    /// without enumerating the entire games directory.
    pub fn upsert_file(&mut self, path: &Path) -> Result<(), String> {
        let (canonical, _) = Self::verify_candidate(&self.root, path)?;
        let file_name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "invalid downloaded filename".to_string())?
            .to_owned();
        if crate::mopo::is_mopo_excluded_catalog_name(&self.root, &file_name) {
            return Ok(());
        }
        let (title, metadata, raw_hdr, raw_len) = screened_with_header(&canonical)?;
        #[cfg(feature = "skymrp")]
        {
            skymrp::invalidate_host_dir_cache(&self.root, None);
            skymrp::merge_mrp_header_cache_entries(
                &self.root,
                &[(file_name.clone(), metadata.file_size, raw_hdr, raw_len)],
            );
        }
        #[cfg(not(feature = "skymrp"))]
        let _ = (raw_hdr, raw_len);
        self.cache.entries.insert(file_name, CatalogCacheEntry {
            file_size: metadata.file_size,
            title,
            metadata,
        });
        self.rebuild_from_cache_and_persist();
        Ok(())
    }
    pub fn games(&self) -> &[Game] { &self.games }
    pub(crate) fn lookup_candidate(&self, id: &str) -> Result<(PathBuf, PathBuf), String> {
        let index = self.games.iter().position(|game| game.id == id).ok_or("unknown game id")?;
        Ok((self.root.clone(), self.paths[index].clone()))
    }
    pub(crate) fn verify_candidate(root: &Path, path: &Path) -> Result<(PathBuf, u64), String> {
        if !fs::symlink_metadata(path).map_err(|e| e.to_string())?.file_type().is_file() {
            return Err("game is not a regular file".into());
        }
        if root.canonicalize().map_err(|e| e.to_string())? != root {
            return Err("games directory changed".into());
        }
        let resolved = path.canonicalize().map_err(|e| e.to_string())?;
        if resolved.parent() != Some(root) {
            return Err("game escaped games directory".into());
        }
        let (_, meta) = screened(&resolved)?;
        Ok((resolved, meta.file_size))
    }
    /// Recheck containment and file type at launch, not merely at catalog scan.
    pub(crate) fn resolve(&self, id: &str) -> Result<PathBuf, String> {
        let (root, path) = self.lookup_candidate(id)?;
        Self::verify_candidate(&root, &path).map(|(resolved, _)| resolved)
    }
}

/// Enumerate `root` on the background indexer thread, diff against `cache`,
/// prune deleted files, and return `(pruned_or_changed, to_screen, all_files)`.
pub(crate) fn diff_directory_against_cache(
    root: &Path,
    cache: &mut CatalogCache,
) -> Result<(bool, Vec<(PathBuf, String)>, Vec<(PathBuf, String)>), String> {
    let sampled_mtime = dir_mtime_nanos(root);
    let entries = fs::read_dir(root).map_err(|e| format!("games directory: {e}"))?;
    let excluded_mopo = crate::mopo::mopo_excluded_catalog_names(root);
    let mut disk_names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if !file_name.ends_with(".mrp") && !file_name.ends_with(".MRP") {
            continue;
        }
        if excluded_mopo.contains(&file_name.to_ascii_lowercase()) {
            continue;
        }
        disk_names.push(file_name);
    }
    disk_names.sort_unstable();
    let disk_set: std::collections::HashSet<&str> = disk_names.iter().map(String::as_str).collect();
    let before_len = cache.entries.len();
    cache.entries.retain(|name, _| disk_set.contains(name.as_str()));
    let mut changed = cache.entries.len() != before_len;

    let mut to_screen = Vec::new();
    let mut all_files = Vec::with_capacity(disk_names.len());
    for file_name in disk_names {
        let path = root.join(&file_name);
        let needs_screen = match cache.entries.get(&file_name) {
            Some(entry) => entry.file_size == 0,
            None => true,
        };
        if needs_screen {
            to_screen.push((path.clone(), file_name.clone()));
            if !cache.entries.contains_key(&file_name) {
                changed = true;
            }
        }
        all_files.push((path, file_name));
    }
    cache.scanned_dir_mtime = sampled_mtime;
    Ok((changed, to_screen, all_files))
}
pub(crate) fn screened(path: &Path) -> Result<(String, GameMetadata), String> {
    let (title, metadata, _, _) = screened_with_header(path)?;
    Ok((title, metadata))
}

pub(crate) fn screened_with_header(
    path: &Path,
) -> Result<(String, GameMetadata, [u8; FIXED_HEADER_SIZE], usize), String> {
    if !fs::symlink_metadata(path).map_err(|e| e.to_string())?.file_type().is_file() {
        return Err("game is not a regular file".into());
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if !(16..=MAX_PACKAGE_SIZE).contains(&size) { return Err("unsupported MRP size".into()); }
    let mut header = [0; FIXED_HEADER_SIZE];
    file.read_exact(&mut header[..16]).map_err(|e| e.to_string())?;
    if &header[..4] != b"MRPG" { return Err("invalid MRP magic".into()); }
    let info = u32::from_le_bytes(header[4..8].try_into().unwrap()) as u64;
    let declared = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
    let list = u32::from_le_bytes(header[12..16].try_into().unwrap()) as u64;
    if declared != size || info + 8 > size || (info > 232 && (list < 16 || list > info + 8)) {
        return Err("invalid MRP header bounds".into());
    }
    // Read up to 240 raw bytes so the persistent `.mrp_headers.bin` cache stores verbatim headers.
    let raw_len = size.min(FIXED_HEADER_SIZE as u64) as usize;
    if raw_len > 16 {
        file.read_exact(&mut header[16..raw_len]).map_err(|e| e.to_string())?;
    }
    // Legacy entries begin at info + 8; newer packages put the list at list_offset.
    // Never interpret an old/short header's file list or payload as metadata, nor
    // allocate/read a package-sized buffer based on any untrusted header value.
    let header_end = if info <= 232 { info + 8 } else { list };
    let header_len = header_end.min(size).min(FIXED_HEADER_SIZE as u64) as usize;
    let parsed_header = &header[..header_len];
    // vmrp mythroad_mini.c mrc_GetMrpInfoEx: appname[24] @28,
    // vendor[40] @88, description[64] @128. Package strings are GBK, not UTF-8.
    let app_name = header_text(parsed_header, 28, 24);
    let title = if app_name.is_empty() {
        path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    } else { app_name };
    let metadata = GameMetadata {
        // skymrp/src/mrp.rs read_app_info uses BE u32 at 192/196, unlike
        // the LE structural header. Offset 200 is a different billing version.
        app_id: header_u32_be(parsed_header, 192),
        version: header_u32_be(parsed_header, 196),
        vendor: header_text(parsed_header, 88, 40),
        description: header_text(parsed_header, 128, 64),
        file_name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        file_size: size,
    };
    Ok((title, metadata, header, raw_len))
}

fn header_u32_be(header: &[u8], offset: usize) -> Option<u32> {
    header.get(offset..offset + 4).map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()))
}

fn header_text(header: &[u8], offset: usize, width: usize) -> String {
    let Some(bytes) = header.get(offset..offset + width) else { return String::new(); };
    let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    // Decode malformed input lossily without panics; remove control characters
    // throughout the field so untrusted names cannot inject UI line breaks.
    let (text, _) = GBK.decode_without_bom_handling(bytes);
    text.chars().filter(|ch| !ch.is_control()).collect::<String>().trim().to_owned()
}
