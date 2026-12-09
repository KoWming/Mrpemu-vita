//! Single-owner, tick-driven session lifecycle. No JS or user-supplied paths.
use crate::catalog::Catalog;
use crate::control::{Command, Completion, Controller, Game, Phase, Request, State};
use crate::frame::Frame;
use crate::input::KeyEdge;
use crate::worker::{Worker, WorkerSendError};
use skymrp::{Event, MrKey};

#[cfg(test)]
#[path = "session_race_tests.rs"]
mod race_tests;

type CatalogSnapshot = (u64, Vec<Game>, Vec<std::path::PathBuf>, crate::catalog::CatalogCache);

struct PendingMopoSpawn {
    gwyaz_path: std::path::PathBuf,
    screen_size: (u32, u32),
    bridge: std::sync::Arc<crate::mopo::MopoBridge>,
    http_login_dir: Option<std::path::PathBuf>,
    show_foreground: bool,
}

pub struct SessionManager {
    catalog: Catalog,
    controller: Controller,
    worker: Option<Worker>,
    awaiting: Option<Request>,
    failure: Option<String>,
    held_keys: Vec<MrKey>,
    held_pointer: Option<(f32, f32)>,
    fps_sample_time: std::time::Instant,
    fps_last_submitted: u64,
    current_fps: f32,
    indexer_rx: Option<std::sync::mpsc::Receiver<CatalogSnapshot>>,
    indexer_idle: std::sync::Arc<std::sync::atomic::AtomicBool>,
    indexer_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    indexer_handle: Option<std::thread::JoinHandle<()>>,
    catalog_generation: u64,
    pending_recent_save: Option<(std::path::PathBuf, crate::settings::EmulatorSettings)>,
    mopo_worker: Option<Worker>,
    draining_mopo_workers: Vec<Worker>,
    pending_mopo_spawn: Option<PendingMopoSpawn>,
    mopo_bridge: Option<std::sync::Arc<crate::mopo::MopoBridge>>,
    mopo_state_cache: State,
    mopo_paused: bool,
    mopo_stopping: bool,
    mopo_saved_sky_id: u32,
    mopo_last_error: Option<String>,
    mopo_download: std::sync::Arc<std::sync::Mutex<Option<crate::mopo::MopoDownloadSnapshot>>>,
}
impl Drop for SessionManager {
    fn drop(&mut self) {
        self.stop_indexer();
        if let Some((dir, updated)) = self.pending_recent_save.take() {
            crate::settings::persist_settings_background(&dir, &updated);
        }
    }
}
impl SessionManager {
    fn stop_indexer(&mut self) {
        self.indexer_stop.store(true, std::sync::atomic::Ordering::Release);
        self.indexer_rx = None;
        if let Some(handle) = self.indexer_handle.take() {
            let _ = handle.join();
        }
    }

    pub fn new(catalog: Catalog) -> Self {
        crate::audio_player::init_audio_system();
        let _ = crate::settings::load_settings(catalog.games_dir());
        let controller = Controller::new(catalog.games().to_vec()).expect("catalog IDs are unique");

        let indexer_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let catalog_generation: u64 = 1;
        #[cfg(feature = "skymrp")]
        let mrp_files_for_indexer = catalog.mrp_files();
        #[cfg(not(feature = "skymrp"))]
        let mrp_files_for_indexer: Vec<(std::path::PathBuf, String)> = Vec::new();

        // Offload background directory reconciliation, unindexed title screening,
        // and `.mrp_headers.bin` warming to Core 2 so Core 0 boots straight into UI.
        let needs_reconcile = catalog.needs_reconcile();
        let has_unindexed = catalog.has_unindexed();
        let need_indexer = needs_reconcile || has_unindexed || !mrp_files_for_indexer.is_empty();
        let (indexer_rx, indexer_idle, indexer_handle) = if need_indexer {
            let (tx, rx) = std::sync::mpsc::channel();
            let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let idle_clone = idle.clone();
            let stop_clone = indexer_stop.clone();
            let root = catalog.games_dir().to_path_buf();
            let unindexed = if has_unindexed {
                catalog.unindexed_items().to_vec()
            } else {
                Vec::new()
            };
            let mut games = if has_unindexed {
                catalog.games().to_vec()
            } else {
                Vec::new()
            };
            let paths = if has_unindexed {
                catalog.mrp_files().into_iter().map(|(p, _)| p).collect()
            } else {
                Vec::new()
            };
            let mut cache = if has_unindexed || needs_reconcile {
                catalog.cache().clone()
            } else {
                crate::catalog::CatalogCache::default()
            };

            let handle = std::thread::Builder::new()
                .name("mrp-indexer".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    #[cfg(target_os = "vita")]
                    unsafe {
                        let thid = vitasdk_sys::sceKernelGetThreadId();
                        // Pin background catalog indexer to Core 2 at low priority.
                        let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                        let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 160);
                    }
                    // Yield the ux0: flash bus during the initial ~300 ms while Core 1 loads ui.pak/ui.qbc.
                    #[cfg(target_os = "vita")]
                    {
                        for _ in 0..6 {
                            if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    }

                    let mut modified = false;
                    let mut processed = 0usize;
                    let mut published = 0usize;
                    let mut since_disk_flush = 0usize;
                    #[cfg(feature = "skymrp")]
                    let mut header_batch: Vec<(String, u64, [u8; 240], usize)> = Vec::new();
                    #[cfg(feature = "skymrp")]
                    let mut warmed_names = std::collections::HashSet::new();
                    let mut mrp_files_for_warming = mrp_files_for_indexer;

                    // Phase 1: if fast-open skipped startup read_dir because dir_mtime differed,
                    // reconcile the live directory against the cached entries in the background.
                    if needs_reconcile && !stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                        let reconcile_t0 = std::time::Instant::now();
                        match crate::catalog::diff_directory_against_cache(&root, &mut cache) {
                            Ok((mut diff_changed, to_screen, all_files)) => {
                                mrp_files_for_warming = all_files;
                                if diff_changed && to_screen.is_empty() {
                                    // Pure deletion(s): publish updated list immediately.
                                    let (g, p) = Catalog::build_entries_from_cache(&root, &cache);
                                    let _ = tx.send((catalog_generation, g, p, cache.clone()));
                                }
                                let mut screened_new = 0usize;
                                for (path, file_name) in to_screen {
                                    if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                        break;
                                    }
                                    while !idle_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                        if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                            break;
                                        }
                                        std::thread::sleep(std::time::Duration::from_millis(150));
                                    }
                                    if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                        break;
                                    }
                                    if screened_new >= 8 {
                                        std::thread::sleep(std::time::Duration::from_millis(25));
                                    }
                                    if let Ok((title, metadata, raw_hdr, raw_len)) = crate::catalog::screened_with_header(&path) {
                                        #[cfg(feature = "skymrp")]
                                        {
                                            warmed_names.insert(file_name.clone());
                                            header_batch.push((file_name.clone(), metadata.file_size, raw_hdr, raw_len));
                                        }
                                        #[cfg(not(feature = "skymrp"))]
                                        let _ = (raw_hdr, raw_len);
                                        cache.entries.insert(file_name, crate::catalog::CatalogCacheEntry {
                                            file_size: metadata.file_size,
                                            title,
                                            metadata,
                                        });
                                        diff_changed = true;
                                        screened_new += 1;
                                        since_disk_flush += 1;
                                        if screened_new == 20 || screened_new % 180 == 0 {
                                            let (g, p) = Catalog::build_entries_from_cache(&root, &cache);
                                            if tx.send((catalog_generation, g, p, cache.clone())).is_err() {
                                                break;
                                            }
                                        }
                                        if since_disk_flush >= 180 {
                                            since_disk_flush = 0;
                                            crate::catalog::write_catalog_cache_safe(&root, &cache);
                                            #[cfg(feature = "skymrp")]
                                            if !header_batch.is_empty() {
                                                skymrp::merge_mrp_header_cache_entries(&root, &header_batch);
                                                header_batch.clear();
                                            }
                                        }
                                    }
                                }
                                if !stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                    let stamped = crate::catalog::stamp_dir_mtime_if_settled(&mut cache, &root);
                                    if diff_changed || stamped {
                                        cache.version = 1;
                                        crate::catalog::write_catalog_cache_safe(&root, &cache);
                                    }
                                    if diff_changed {
                                        let (g, p) = Catalog::build_entries_from_cache(&root, &cache);
                                        let _ = tx.send((catalog_generation, g, p, cache.clone()));
                                    }
                                    crate::diagnostics::record(&format!(
                                        "catalog background reconcile done: entries={} changed={} screened={} ({} ms)",
                                        cache.entries.len(),
                                        diff_changed,
                                        screened_new,
                                        reconcile_t0.elapsed().as_millis(),
                                    ));
                                }
                            }
                            Err(e) => {
                                crate::diagnostics::record(&format!("catalog background reconcile failed: {e}"));
                            }
                        }
                    }

                    for (idx, path, file_name, _file_size) in unindexed {
                        if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                        while !idle_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(150));
                        }
                        if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }

                        // Sleep 25ms between files so flash storage is never saturated
                        std::thread::sleep(std::time::Duration::from_millis(25));

                        if let Ok((title, metadata, raw_hdr, raw_len)) = crate::catalog::screened_with_header(&path) {
                            #[cfg(feature = "skymrp")]
                            {
                                warmed_names.insert(file_name.clone());
                                header_batch.push((file_name.clone(), metadata.file_size, raw_hdr, raw_len));
                            }
                            #[cfg(not(feature = "skymrp"))]
                            let _ = (raw_hdr, raw_len);

                            cache.entries.insert(file_name, crate::catalog::CatalogCacheEntry {
                                file_size: metadata.file_size,
                                title: title.clone(),
                                metadata: metadata.clone(),
                            });
                            if idx < games.len() {
                                games[idx].title = title;
                                games[idx].metadata = Some(metadata);
                            }
                            modified = true;
                            processed += 1;
                            since_disk_flush += 1;

                            let publish_due = processed >= if published == 0 { 60 } else { 240 };
                            if publish_due {
                                processed = 0;
                                published += 1;
                                if tx.send((catalog_generation, games.clone(), paths.clone(), cache.clone())).is_err() {
                                    break;
                                }
                            }
                            if since_disk_flush >= 180 {
                                since_disk_flush = 0;
                                crate::catalog::write_catalog_cache_safe(&root, &cache);
                                #[cfg(feature = "skymrp")]
                                if !header_batch.is_empty() {
                                    skymrp::merge_mrp_header_cache_entries(&root, &header_batch);
                                    header_batch.clear();
                                }
                            }
                        }
                    }

                    if modified && !stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                        // The listing is fully screened now, so it is safe to
                        // let the next launch reuse the cache without walking
                        // the directory.
                        crate::catalog::stamp_dir_mtime_if_settled(&mut cache, &root);
                        crate::catalog::write_catalog_cache_safe(&root, &cache);
                        let _ = tx.send((catalog_generation, games, paths, cache));
                    }

                    // Warm `.mrp_headers.bin` and shallow host directory snapshot for already-cataloged
                    // MRPs so launchers like `dsm_gm.mrp` open instantly on Vita without slow I/O.
                    #[cfg(feature = "skymrp")]
                    if !stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                        if idle_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            skymrp::warm_host_dir_cache(&root);
                        }
                        let known = skymrp::mrp_header_cache_known_names(&root);
                        let mut ram_batch: Vec<(String, u64, [u8; 240], usize)> = Vec::new();
                        for (path, file_name) in mrp_files_for_warming {
                            if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            if known.contains(&file_name) || warmed_names.contains(&file_name) {
                                continue;
                            }
                            while !idle_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(150));
                            }
                            if stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            if let Ok((_, metadata, raw_hdr, raw_len)) = crate::catalog::screened_with_header(&path) {
                                let item = (file_name, metadata.file_size, raw_hdr, raw_len);
                                ram_batch.push(item.clone());
                                header_batch.push(item);
                                if ram_batch.len() >= 32 {
                                    skymrp::warm_mrp_header_cache_ram_only(&root, &ram_batch);
                                    ram_batch.clear();
                                }
                            }
                        }
                        if !ram_batch.is_empty() {
                            skymrp::warm_mrp_header_cache_ram_only(&root, &ram_batch);
                        }
                        if !header_batch.is_empty() && !stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                            skymrp::merge_mrp_header_cache_entries(&root, &header_batch);
                        }
                    }
                })
                .ok();
            (Some(rx), idle, handle)
        } else {
            #[cfg(feature = "skymrp")]
            {
                let root = catalog.games_dir().to_path_buf();
                let _ = std::thread::Builder::new()
                    .name("mrp-dir-warm".into())
                    .stack_size(64 * 1024)
                    .spawn(move || {
                        #[cfg(target_os = "vita")]
                        unsafe {
                            let thid = vitasdk_sys::sceKernelGetThreadId();
                            let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                            let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 160);
                        }
                        skymrp::warm_host_dir_cache(&root);
                    });
            }
            (None, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)), None)
        };

        Self {
            catalog,
            controller,
            worker: None,
            awaiting: None,
            failure: None,
            held_keys: Vec::new(),
            held_pointer: None,
            fps_sample_time: std::time::Instant::now(),
            fps_last_submitted: 0,
            current_fps: 0.0,
            indexer_rx,
            indexer_idle,
            indexer_stop,
            indexer_handle,
            catalog_generation,
            pending_recent_save: None,
            mopo_worker: None,
            draining_mopo_workers: Vec::new(),
            pending_mopo_spawn: None,
            mopo_bridge: None,
            mopo_state_cache: State::default(),
            mopo_paused: false,
            mopo_stopping: false,
            mopo_saved_sky_id: 0,
            mopo_last_error: None,
            mopo_download: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }
    fn is_mopo_foreground(&self) -> bool {
        (self.mopo_worker.is_some() || self.pending_mopo_spawn.is_some())
            && (self.mopo_stopping
                || self
                    .mopo_bridge
                    .as_ref()
                    .is_some_and(|b| b.is_foreground_visible()))
    }
    fn refresh_mopo_state_cache(&mut self) {
        if !self.is_mopo_foreground() {
            return;
        }
        let phase = if self.mopo_stopping {
            Phase::Stopping
        } else if self.mopo_paused {
            Phase::Paused
        } else if self.mopo_worker.as_ref().is_some_and(Worker::started) {
            Phase::Running
        } else {
            Phase::Loading
        };
        let title = self
            .mopo_bridge
            .as_ref()
            .map(|b| b.foreground_title())
            .unwrap_or_else(|| "冒泡社区".to_owned());
        self.mopo_state_cache = State {
            phase,
            game_id: Some(format!("__mopo__:{title}")),
            error: None,
            catalog_version: self.controller.state().catalog_version,
        };
    }
    /// Non-blocking MopO teardown: signals stop and queues any still-exiting worker for
    /// asynchronous `try_finish()` reaping in `tick()` so Core 0 never stalls on `thread.join()`.
    fn begin_async_mopo_teardown(&mut self) {
        let had_mopo = self.mopo_worker.is_some()
            || self.mopo_bridge.is_some()
            || self.pending_mopo_spawn.is_some();
        self.pending_mopo_spawn = None;
        if let Some(ref b) = self.mopo_bridge {
            b.hide_foreground_to_lobby();
        }
        if let Some(mut w) = self.mopo_worker.take() {
            w.request_stop();
            if w.try_finish().is_none() {
                self.draining_mopo_workers.push(w);
            }
        }
        self.mopo_bridge = None;
        self.mopo_state_cache = State::default();
        self.mopo_paused = false;
        self.mopo_stopping = false;
        self.mopo_saved_sky_id = 0;
        self.held_keys.clear();
        self.held_pointer = None;
        if had_mopo {
            crate::audio_player::stop_all();
        }
    }
    fn start_or_defer_mopo_worker(
        &mut self,
        pending: PendingMopoSpawn,
    ) -> Result<(), String> {
        self.mopo_bridge = Some(pending.bridge.clone());
        if self.draining_mopo_workers.is_empty() {
            let worker = Worker::spawn_mopo(
                pending.gwyaz_path,
                pending.screen_size,
                pending.bridge.clone(),
            )?;
            if let Some(dir) = pending.http_login_dir {
                crate::mopo::spawn_http_login_task(pending.bridge, dir, pending.screen_size);
            }
            self.mopo_worker = Some(worker);
            if pending.show_foreground {
                self.refresh_mopo_state_cache();
            }
        } else {
            let show_fg = pending.show_foreground;
            self.pending_mopo_spawn = Some(pending);
            if show_fg {
                self.refresh_mopo_state_cache();
            }
        }
        Ok(())
    }
    pub fn games(&self) -> &[Game] { self.controller.games() }
    pub fn state(&self) -> &State {
        if self.is_mopo_foreground() {
            &self.mopo_state_cache
        } else {
            self.controller.state()
        }
    }
    pub fn has_worker(&self) -> bool {
        self.worker.is_some()
            || self.mopo_worker.is_some()
            || !self.draining_mopo_workers.is_empty()
            || self.pending_mopo_spawn.is_some()
    }
    /// Only prevent PS Vita auto-suspend during active foreground gameplay/loading or an active
    /// foreground MopO online session (including its pause overlay so Wi-Fi/ESB stays alive),
    /// allowing normal auto-suspend while idling in the Gallery or MopO Lobby.
    pub fn should_prevent_auto_suspend(&self) -> bool {
        matches!(self.state().phase, Phase::Running | Phase::Loading) || self.is_mopo_foreground()
    }
    /// Signal every active/background worker to stop cleanly during application shutdown.
    pub fn request_stop_all(&mut self) {
        self.pending_mopo_spawn = None;
        if let Some(ref w) = self.worker {
            w.request_stop();
        }
        if let Some(ref w) = self.mopo_worker {
            w.request_stop();
        }
        for w in &self.draining_mopo_workers {
            w.request_stop();
        }
    }
    pub fn games_dir(&self) -> std::path::PathBuf { self.catalog.games_dir().to_path_buf() }
    pub fn get_settings(&self) -> crate::settings::EmulatorSettings {
        crate::settings::get_current_settings()
    }
    pub fn save_settings(&mut self, settings: &crate::settings::EmulatorSettings) -> Result<(), String> {
        crate::settings::save_settings(self.catalog.games_dir(), settings)
    }
    pub fn refresh_games(&mut self) -> Result<(), String> {
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog.rescan()?;
        self.controller.update_games(self.catalog.games().to_vec())?;
        crate::mopo::invalidate_mopo_disk_cache();
        Ok(())
    }
    pub fn register_downloaded_file(&mut self, path: &std::path::Path) -> Result<(), String> {
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        if self.catalog.upsert_file(path).is_err() {
            self.catalog.rescan()?;
        }
        self.controller.update_games(self.catalog.games().to_vec())?;
        Ok(())
    }
    pub fn delete_game(&mut self, id: &str) -> Result<(), String> {
        // Standalone gallery games are strictly isolated from MopO `gwy/` modules, so a
        // background logged-in MopO lobby session must not block single-player file management.
        if self.worker.is_some() || self.is_mopo_foreground() {
            return Err("cannot delete game while running".into());
        }
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog.delete_game(id)?;
        self.controller.update_games(self.catalog.games().to_vec())?;
        Ok(())
    }
    pub fn rename_game(&mut self, id: &str, new_name: &str) -> Result<(), String> {
        if self.worker.is_some() || self.is_mopo_foreground() {
            return Err("cannot rename game while running".into());
        }
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog.rename_game(id, new_name)?;
        self.controller.update_games(self.catalog.games().to_vec())?;
        Ok(())
    }
    pub fn frame_stats(&self) -> Option<crate::frame::FrameStats> {
        if self.is_mopo_foreground() {
            self.mopo_worker.as_ref().and_then(|w| w.frames().stats().ok())
        } else {
            self.worker.as_ref().and_then(|w| w.frames().stats().ok())
        }
    }
    pub fn current_fps(&self) -> f32 {
        self.current_fps
    }
    /// Validation and queuing only; even start never spawns until tick.
    pub fn command(&mut self, command: Command) -> Result<State, String> {
        crate::diagnostics::record(&format!("command {command:?}"));
        if self.is_mopo_foreground() {
            let result = match command {
                Command::Pause {} if !self.mopo_paused && !self.mopo_stopping => {
                    if let Some(worker) = self.mopo_worker.as_ref() {
                        for key in self.held_keys.drain(..) {
                            let _ = worker.send(Event::KeyUp(key));
                        }
                        if let Some(coords) = self.held_pointer.take() {
                            let _ = worker.send(Event::MouseUp(coords));
                        }
                        // Do NOT send `Event::AppWillEnterBackground` (`mr_pauseApp`) to
                        // online MopO sessions when opening the overlay menu. Matching
                        // official `冒泡社区.apk` (`EmulatorActivity`), the online VM must
                        // keep running at 1.0x real time behind the menu so ESB sockets stay
                        // alive and closing the menu never triggers a post-pause `mrc_timer`
                        // catch-up burst on the game server.
                    }
                    self.mopo_paused = true;
                    self.refresh_mopo_state_cache();
                    Ok(self.mopo_state_cache.clone())
                }
                Command::Resume {} if self.mopo_paused && !self.mopo_stopping => {
                    self.mopo_paused = false;
                    self.refresh_mopo_state_cache();
                    Ok(self.mopo_state_cache.clone())
                }
                Command::Stop {} if !self.mopo_stopping => {
                    self.held_keys.clear();
                    self.held_pointer = None;
                    crate::audio_player::stop_all();
                    if let Some(worker) = self.mopo_worker.as_ref() {
                        worker.request_stop();
                    }
                    self.mopo_stopping = true;
                    self.mopo_paused = false;
                    self.refresh_mopo_state_cache();
                    Ok(self.mopo_state_cache.clone())
                }
                _ => Err("command is invalid in this state".into()),
            };
            crate::diagnostics::record(&format!("mopo command result {result:?}"));
            return result;
        }
        if matches!(command, Command::Start { .. })
            && (self.mopo_worker.is_some() || self.pending_mopo_spawn.is_some())
        {
            self.begin_async_mopo_teardown();
        }
        let result=self.controller.submit(command);
        crate::diagnostics::record(&format!("command result {result:?}"));
        result
    }
    /// Nonblocking: dispatch one queued command, observe acknowledgements, join
    /// only finished threads. A new session cannot exist until the old one joins.
    pub fn tick(&mut self) {
        let now = std::time::Instant::now();
        let elapsed = now.saturating_duration_since(self.fps_sample_time);
        if elapsed >= std::time::Duration::from_millis(500) {
            if let Some(stats) = self.frame_stats() {
                let diff = stats.submitted.saturating_sub(self.fps_last_submitted);
                self.current_fps = diff as f32 / elapsed.as_secs_f32();
                self.fps_last_submitted = stats.submitted;
            } else {
                self.current_fps = 0.0;
                self.fps_last_submitted = 0;
            }
            self.fps_sample_time = now;
        }

        self.indexer_idle.store(self.state().phase == Phase::Idle, std::sync::atomic::Ordering::Relaxed);
        // Reap any asynchronously stopping MopO workers without ever blocking Core 0.
        self.draining_mopo_workers
            .retain_mut(|w| w.try_finish().is_none());
        if self.draining_mopo_workers.is_empty() && self.mopo_worker.is_none() {
            if let Some(pending) = self.pending_mopo_spawn.take() {
                match Worker::spawn_mopo(
                    pending.gwyaz_path,
                    pending.screen_size,
                    pending.bridge.clone(),
                ) {
                    Ok(worker) => {
                        if let Some(dir) = pending.http_login_dir {
                            crate::mopo::spawn_http_login_task(
                                pending.bridge,
                                dir,
                                pending.screen_size,
                            );
                        }
                        self.mopo_worker = Some(worker);
                        if pending.show_foreground {
                            self.refresh_mopo_state_cache();
                        }
                    }
                    Err(err) => {
                        crate::diagnostics::record(&format!("mopo deferred spawn failed: {err}"));
                        self.mopo_last_error = Some(err);
                        self.mopo_bridge = None;
                        self.mopo_state_cache = State::default();
                    }
                }
            }
        }
        if let Some(result) = self.mopo_worker.as_mut().and_then(Worker::try_finish) {
            self.mopo_worker = None;
            self.mopo_paused = false;
            self.mopo_stopping = false;
            self.mopo_state_cache = State::default();
            self.held_keys.clear();
            self.held_pointer = None;
            crate::audio_player::stop_all();
            if let Some(ref b) = self.mopo_bridge {
                b.hide_foreground_to_lobby();
            }
            if let Err(err) = result {
                crate::diagnostics::record(&format!("mopo worker exited with error: {err}"));
                self.mopo_last_error = Some(err);
            }
            self.mopo_bridge = None;
        } else if let Some(bridge) = self.mopo_bridge.clone() {
            if let Some((sky_id, nick)) = bridge.logged_in_profile() {
                if sky_id != 0 && sky_id != self.mopo_saved_sky_id {
                    self.mopo_saved_sky_id = sky_id;
                    let dir = self.catalog.games_dir();
                    let mut cfg = crate::mopo::load_mopo_config(dir);
                    cfg.last_sky_id = sky_id;
                    cfg.last_nick_name = nick;
                    let _ = crate::mopo::save_mopo_config(dir, &cfg);
                }
            }
            if bridge.take_returned_to_lobby() {
                self.mopo_paused = false;
                self.mopo_stopping = false;
                self.mopo_state_cache = State::default();
                self.held_keys.clear();
                self.held_pointer = None;
                crate::audio_player::stop_all();
            }
            self.refresh_mopo_state_cache();
        }
        if let Some(ref rx) = self.indexer_rx {
            // Coalesce: a burst of partial publishes must cost one UI catalog reload,
            // not one per queued message. Discard anything from a stale generation.
            let mut latest = None;
            while let Ok((gen, updated_games, updated_paths, updated_cache)) = rx.try_recv() {
                if gen == self.catalog_generation {
                    latest = Some((updated_games, updated_paths, updated_cache));
                }
            }
            if let Some((updated_games, updated_paths, updated_cache)) = latest {
                self.catalog.apply_snapshot(updated_games.clone(), updated_paths, updated_cache);
                let _ = self.controller.update_games(updated_games);
            }
        }

        if (self.worker.is_some() || self.draining_mopo_workers.is_empty())
            && self.controller.has_pending()
        {
          if let Some(request) = self.controller.take_request() {
            self.awaiting = Some(request.clone());
            match request.command {
                Command::Start { game_id } => {
                    debug_assert!(self.worker.is_none());
                    crate::audio_player::stop_all();
                    self.failure = None;
                    #[cfg(target_os = "vita")]
                    let launch_res = self.catalog.lookup_candidate(&game_id).and_then(|(root, path)| {
                        let file_name = path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                        Worker::spawn_checked(root, path).map(|worker| (worker, file_name))
                    });
                    #[cfg(not(target_os = "vita"))]
                    let launch_res = self.catalog.resolve(&game_id).and_then(|path| {
                        let file_name = path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                        Worker::spawn(path).map(|worker| (worker, file_name))
                    });
                    match launch_res {
                        Ok((worker, file_name)) => {
                            if let Some(name) = file_name {
                                let dir = self.catalog.games_dir().to_path_buf();
                                self.pending_recent_save =
                                    crate::settings::update_recent_game_in_memory(&dir, &name)
                                        .map(|updated| (dir, updated));
                            }
                            self.worker = Some(worker);
                        }
                        Err(error) => {
                            self.controller.finish(request.generation, Some(error));
                            self.awaiting = None;
                        }
                    }
                }
                Command::Stop {} => {
                    if let Some(worker) = &self.worker { worker.request_stop(); }
                    else {
                        self.controller.finish(request.generation, None);
                        self.awaiting = None;
                    }
                }
                Command::Pause {} | Command::Resume {} => {
                    let result = if matches!(request.command, Command::Pause {}) {
                        self.release_inputs().and_then(|()| {
                            self.worker.as_ref().ok_or(WorkerSendError::Disconnected)
                                .and_then(|w| w.send(Event::AppWillEnterBackground))
                        })
                    } else {
                        self.worker.as_ref().ok_or(WorkerSendError::Disconnected)
                            .and_then(|w| w.send(Event::AppDidEnterForeground))
                    };
                    if let Err(error) = result { self.send_failed(error); }
                }
            }
          }
        }
        let result = self.worker.as_mut().and_then(Worker::try_finish);
        if let Some(result) = result {
            // The handle has been joined before exposing idle/error or accepting start.
            self.worker = None;
            self.held_keys.clear();
            self.held_pointer = None;
            self.awaiting = None;
            if let Some((dir, updated)) = self.pending_recent_save.take() {
                crate::settings::persist_settings_background(&dir, &updated);
            }
            crate::audio_player::stop_all();
            let error = self.failure.take().or_else(|| result.err());
            self.controller.finish(self.controller.generation(), error);
            return;
        }
        if self.failure.is_some() || self.state().phase == Phase::Stopping { return; }
        if let (Some(worker), Some(request)) = (&self.worker, &self.awaiting) {
            let completion = match request.command {
                Command::Start { .. } if worker.started() => Some(Completion::Started),
                Command::Pause {} if worker.paused() => Some(Completion::Paused),
                Command::Resume {} if !worker.paused() => Some(Completion::Resumed),
                _ => None,
            };
            if let Some(completion) = completion {
                self.controller.complete(request.generation, completion);
                self.awaiting = None;
            }
        }
    }
    fn release_inputs(&mut self) -> Result<(), WorkerSendError> {
        let worker = self.worker.as_ref().ok_or(WorkerSendError::Disconnected)?;
        for key in self.held_keys.drain(..) { worker.send(Event::KeyUp(key))?; }
        if let Some(coords) = self.held_pointer.take() { worker.send(Event::MouseUp(coords))?; }
        Ok(())
    }
    fn send_failed(&mut self, error: WorkerSendError) {
        // Receiver teardown precedes thread completion. Only the joined result can
        // say whether that exit succeeded; disconnection must not mask it.
        if error == WorkerSendError::Full && self.failure.is_none() {
            self.failure = Some(error.into());
        }
        if let Some(worker) = &self.worker { worker.request_stop(); }
        self.awaiting = None;
        // Invalidate stale acknowledgements and prohibit restart until joined.
        if self.state().phase != Phase::Stopping { let _ = self.controller.submit(Command::Stop {}); }
    }
    pub fn take_frame(&self) -> Result<Option<Frame>, String> {
        if self.is_mopo_foreground() {
            self.mopo_worker
                .as_ref()
                .map_or(Ok(None), |w| w.frames().take_latest().map_err(str::to_owned))
        } else {
            self.worker
                .as_ref()
                .map_or(Ok(None), |w| w.frames().take_latest().map_err(str::to_owned))
        }
    }
    /// Deliver completed PS Vita `SceImeDialog` text into an active guest `mr_editCreate` box.
    pub fn send_guest_ime_result(&mut self, confirmed: bool, text: &str) {
        let target = if self.is_mopo_foreground() {
            self.mopo_worker.as_ref()
        } else {
            self.worker.as_ref()
        };
        let Some(worker) = target else { return };
        if confirmed {
            let _ = worker.send(Event::TextKeyDown {
                keycode: skymrp::Keycode::A,
                shift: false,
                ctrl: true,
            });
            let _ = worker.send(Event::TextKeyDown {
                keycode: skymrp::Keycode::Backspace,
                shift: false,
                ctrl: false,
            });
            if !text.is_empty() {
                let _ = worker.send(Event::TextInput(text.to_owned()));
            }
            let _ = worker.send(Event::TextKeyDown {
                keycode: skymrp::Keycode::Return,
                shift: false,
                ctrl: true,
            });
        } else {
            let _ = worker.send(Event::TextKeyDown {
                keycode: skymrp::Keycode::Escape,
                shift: false,
                ctrl: false,
            });
        }
    }
    /// Lifecycle events must use command() so their acknowledgements are tracked.
    pub fn send_input(&mut self, event: Event) -> Result<(), String> {
        if matches!(event, Event::Quit | Event::AppWillEnterBackground | Event::AppDidEnterForeground) {
            return Err("use session commands for lifecycle events".into());
        }
        if self.is_mopo_foreground() {
            if self.mopo_state_cache.phase != Phase::Running || self.mopo_paused || self.mopo_stopping {
                return Err("session is not accepting input".into());
            }
            if let Event::MouseMove(coords) = event {
                if self.held_pointer == Some(coords) {
                    return Ok(());
                }
            }
            let result = self
                .mopo_worker
                .as_ref()
                .ok_or(WorkerSendError::Disconnected)
                .and_then(|w| w.send_mopo(event.clone()));
            let delivered = match result {
                Ok(delivered) => delivered,
                Err(error) => {
                    if let Some(w) = self.mopo_worker.as_ref() {
                        w.request_stop();
                    }
                    self.mopo_stopping = true;
                    self.refresh_mopo_state_cache();
                    return Err(error.into());
                }
            };
            if delivered {
                match event {
                    Event::KeyDown(key) => {
                        if !self.held_keys.contains(&key) {
                            self.held_keys.push(key);
                        }
                    }
                    Event::KeyUp(key) => self.held_keys.retain(|held| *held != key),
                    Event::MouseDown(coords) => self.held_pointer = Some(coords),
                    Event::MouseUp(_) => self.held_pointer = None,
                    Event::MouseMove(coords) if self.held_pointer.is_some() => {
                        self.held_pointer = Some(coords)
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        if self.state().phase != Phase::Running || self.controller.has_pending() || self.failure.is_some() {
            return Err("session is not accepting input".into());
        }
        // Coalesce identical stationary pointer moves so dragging never spams the worker queue.
        if let Event::MouseMove(coords) = event {
            if self.held_pointer == Some(coords) {
                return Ok(());
            }
        }
        let result = self.worker.as_ref().ok_or(WorkerSendError::Disconnected).and_then(|w| w.send(event.clone()));
        if let Err(error) = result { self.send_failed(error); }
        else {
            match event {
                Event::KeyDown(key) => { if !self.held_keys.contains(&key) { self.held_keys.push(key); } }
                Event::KeyUp(key) => self.held_keys.retain(|held| *held != key),
                Event::MouseDown(coords) => self.held_pointer = Some(coords),
                Event::MouseUp(_) => self.held_pointer = None,
                Event::MouseMove(coords) if self.held_pointer.is_some() => self.held_pointer = Some(coords),
                _ => {},
            }
        }
        result.map_err(String::from)
    }
    pub fn send_pointer_edge(&mut self,edge:crate::interaction::PointerEdge)->Result<(),String> {
        use crate::interaction::PointerEdge;
        self.send_input(match edge {
            PointerEdge::Down{x,y}=>Event::MouseDown((x,y)),
            PointerEdge::Move{x,y}=>Event::MouseMove((x,y)),
            PointerEdge::Up{x,y}=>Event::MouseUp((x,y)),
        })
    }
    pub fn send_key_edges(&mut self, edges: &[KeyEdge]) -> Result<(), String> {
        const KEYS: [MrKey; 28] = [MrKey::Num0, MrKey::Num1, MrKey::Num2, MrKey::Num3,
            MrKey::Num4, MrKey::Num5, MrKey::Num6, MrKey::Num7, MrKey::Num8, MrKey::Num9,
            MrKey::Star, MrKey::Pound, MrKey::Up, MrKey::Down, MrKey::Left, MrKey::Right,
            MrKey::Power, MrKey::SoftLeft, MrKey::SoftRight, MrKey::Send, MrKey::Select,
            MrKey::VolumeUp, MrKey::VolumeDown, MrKey::Clear, MrKey::A, MrKey::B,
            MrKey::Capture, MrKey::None];
        if edges.iter().any(|e| e.key as usize >= KEYS.len()) { return Err("invalid MRP key".into()); }
        for edge in edges {
            let key = KEYS[edge.key as usize];
            self.send_input(if edge.down { Event::KeyDown(key) } else { Event::KeyUp(key) })?;
        }
        Ok(())
    }

    // --- MopO (冒泡社区) Account Login & Online Game Launcher APIs ---

    fn mopo_download_snapshot(&self) -> Option<crate::mopo::MopoDownloadSnapshot> {
        self.mopo_download.lock().ok().and_then(|g| g.clone())
    }

    pub fn mopo_status(&self) -> crate::mopo::MopoStatusSnapshot {
        let dir = self.catalog.games_dir();
        let download = self.mopo_download_snapshot();
        if let Some(ref bridge) = self.mopo_bridge {
            let mut snap = bridge.snapshot(dir);
            snap.download = download;
            return snap;
        }
        let cfg = crate::mopo::load_mopo_config_cached(dir);
        let games = crate::mopo::inspect_mopo_games_cached(dir);
        let has_gwyaz = crate::mopo::find_gwyaz_cached(dir);
        crate::mopo::MopoStatusSnapshot {
            phase: if self.mopo_last_error.is_some() {
                crate::mopo::MopoPhase::Error
            } else {
                crate::mopo::MopoPhase::Idle
            },
            main_ext_ready: false,
            esb_state: 0,
            esb_connected: false,
            account: cfg.account,
            sky_id: cfg.last_sky_id,
            nick_name: cfg.last_nick_name,
            esb_server: cfg.esb_server,
            has_gwyaz,
            active_game: None,
            error: self.mopo_last_error.clone(),
            games,
            download,
        }
    }

    pub fn mopo_get_config(&self) -> crate::mopo::MopoAccountConfig {
        crate::mopo::load_mopo_config(self.catalog.games_dir())
    }

    pub fn mopo_save_config(
        &mut self,
        cfg: &crate::mopo::MopoAccountConfig,
    ) -> Result<crate::mopo::MopoAccountConfig, String> {
        let dir = self.catalog.games_dir();
        crate::mopo::sync_ipaddr_ini(dir, &cfg.esb_server)?;
        crate::mopo::save_mopo_config(dir, cfg)?;
        Ok(crate::mopo::load_mopo_config(dir))
    }

    fn resolve_mopo_screen_size(&self, override_res: Option<&str>) -> (u32, u32) {
        if let Some(r) = override_res.and_then(crate::settings::try_parse_screen_size) {
            return r;
        }
        let cfg = crate::mopo::load_mopo_config(self.catalog.games_dir());
        crate::settings::try_parse_screen_size(&cfg.resolution).unwrap_or((240, 320))
    }

    /// Download missing (or all, when `force_redownload` is true) official MopO `.mrp` main &
    /// dependency packages into `mythroad/gwy/` asynchronously via `/snsmis/getmrpurl`.
    pub fn mopo_download_game(
        &mut self,
        mrp_name: &str,
        resolution: Option<&str>,
        force_redownload: bool,
    ) -> Result<crate::mopo::MopoStatusSnapshot, String> {
        if let Ok(guard) = self.mopo_download.lock() {
            if guard.as_ref().is_some_and(|d| d.active) {
                return Err("已有冒泡网游正在下载，请稍候".to_owned());
            }
        }
        let dir = self.catalog.games_dir().to_path_buf();
        let specs = crate::mopo::load_mopo_game_specs(&dir);
        let spec = specs
            .iter()
            .find(|s| s.mrp_name.eq_ignore_ascii_case(mrp_name.trim()))
            .cloned()
            .ok_or_else(|| format!("未找到冒泡网游配置: {mrp_name}"))?;

        let screen_size = self.resolve_mopo_screen_size(resolution);
        let res_label = format!("{}×{}", screen_size.0, screen_size.1);
        let plan = crate::mopo::plan_mopo_game_downloads(&dir, &spec, force_redownload);
        if plan.is_empty() {
            if let Ok(mut guard) = self.mopo_download.lock() {
                *guard = Some(crate::mopo::MopoDownloadSnapshot {
                    active: false,
                    mrp_name: spec.mrp_name.clone(),
                    title: spec.title.clone(),
                    current_file: String::new(),
                    completed_files: 0,
                    total_files: 0,
                    resolution: res_label,
                    message: format!("{} 已就绪，无需下载", spec.title),
                    error: None,
                });
            }
            return Ok(self.mopo_status());
        }

        crate::store::ensure_vita_net_init()?;
        let gwy_dir = crate::mopo::mopo_gwy_dir(&dir);
        std::fs::create_dir_all(&gwy_dir)
            .map_err(|e| format!("创建 mythroad/gwy/ 目录失败: {e}"))?;

        let total_files = plan.len();
        let initial_snap = crate::mopo::MopoDownloadSnapshot {
            active: true,
            mrp_name: spec.mrp_name.clone(),
            title: spec.title.clone(),
            current_file: plan[0].mrp_name.clone(),
            completed_files: 0,
            total_files,
            resolution: res_label.clone(),
            message: format!("正在获取 {} ({res_label}) 官方地址...", spec.title),
            error: None,
        };
        if let Ok(mut guard) = self.mopo_download.lock() {
            *guard = Some(initial_snap);
        }

        let dl_state = self.mopo_download.clone();
        let game_title = spec.title.clone();
        let game_mrp = spec.mrp_name.clone();
        let _ = std::thread::Builder::new()
            .name("mopo-mrp-dl".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                #[cfg(target_os = "vita")]
                unsafe {
                    let thid = vitasdk_sys::sceKernelGetThreadId();
                    let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                    let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 128);
                }
                crate::diagnostics::record(&format!(
                    "mopo: starting official download for {} ({}) files={} screen={}x{}",
                    game_title,
                    game_mrp,
                    total_files,
                    screen_size.0,
                    screen_size.1
                ));
                let resolved = match crate::mopo::resolve_mopo_download_urls(&plan, screen_size) {
                    Ok(v) => v,
                    Err(err) => {
                        crate::diagnostics::record(&format!(
                            "mopo: getmrpurl failed for {}: {err}",
                            game_mrp
                        ));
                        if let Ok(mut guard) = dl_state.lock() {
                            *guard = Some(crate::mopo::MopoDownloadSnapshot {
                                active: false,
                                mrp_name: game_mrp,
                                title: game_title,
                                current_file: String::new(),
                                completed_files: 0,
                                total_files,
                                resolution: res_label,
                                message: String::new(),
                                error: Some(err),
                            });
                        }
                        return;
                    }
                };
                let (files, used_fallback_240) = resolved;
                for (idx, (fname, url)) in files.iter().enumerate() {
                    if let Ok(mut guard) = dl_state.lock() {
                        *guard = Some(crate::mopo::MopoDownloadSnapshot {
                            active: true,
                            mrp_name: game_mrp.clone(),
                            title: game_title.clone(),
                            current_file: fname.clone(),
                            completed_files: idx,
                            total_files,
                            resolution: res_label.clone(),
                            message: format!(
                                "下载 {game_title} ({}/{total_files}): {fname}",
                                idx + 1
                            ),
                            error: None,
                        });
                    }
                    crate::diagnostics::record(&format!(
                        "mopo: downloading {}/{total_files} {fname} <- {url}",
                        idx + 1
                    ));
                    // Official FastDFS CDN (`dln.51mopo.com:80`) occasionally returns transient
                    // HTTP 500 on first hit before serving HTTP 200 on immediate retry.
                    let mut dl_res = Err(String::new());
                    for attempt in 1..=4u8 {
                        match crate::store::download_mrp_file(url, &gwy_dir, fname) {
                            Ok(saved) => {
                                dl_res = Ok(saved);
                                break;
                            }
                            Err(err) => {
                                crate::diagnostics::record(&format!(
                                    "mopo: download attempt {attempt}/4 failed for {fname}: {err}"
                                ));
                                dl_res = Err(err);
                                if attempt < 4 {
                                    std::thread::sleep(std::time::Duration::from_millis(350));
                                }
                            }
                        }
                    }
                    if let Err(err) = dl_res {
                        crate::mopo::invalidate_mopo_disk_cache();
                        if let Ok(mut guard) = dl_state.lock() {
                            *guard = Some(crate::mopo::MopoDownloadSnapshot {
                                active: false,
                                mrp_name: game_mrp,
                                title: game_title,
                                current_file: fname.clone(),
                                completed_files: idx,
                                total_files,
                                resolution: res_label,
                                message: String::new(),
                                error: Some(format!("下载 {fname} 失败: {err}")),
                            });
                        }
                        return;
                    }
                }
                crate::mopo::invalidate_mopo_disk_cache();
                let done_msg = if used_fallback_240 {
                    format!("{game_title} 下载完成 (部分已回落 240×320)")
                } else {
                    format!("{game_title} 下载完成 ({res_label})")
                };
                crate::diagnostics::record(&format!("mopo: {done_msg}"));
                if let Ok(mut guard) = dl_state.lock() {
                    *guard = Some(crate::mopo::MopoDownloadSnapshot {
                        active: false,
                        mrp_name: game_mrp,
                        title: game_title,
                        current_file: String::new(),
                        completed_files: total_files,
                        total_files,
                        resolution: res_label,
                        message: done_msg,
                        error: None,
                    });
                }
            });

        Ok(self.mopo_status())
    }

    pub fn mopo_login(
        &mut self,
        account: &str,
        password: &str,
        esb_server: &str,
        resolution: Option<&str>,
    ) -> Result<crate::mopo::MopoStatusSnapshot, String> {
        if self.worker.is_some() {
            return Err("请先停止当前运行的游戏".to_owned());
        }
        let _ = crate::mopo::encode_login_request(account, password)?;
        let dir = self.catalog.games_dir().to_path_buf();
        let _ = std::fs::create_dir_all(dir.join("system"));
        let _ = std::fs::create_dir_all(dir.join("gwy"));
        crate::mopo::invalidate_mopo_disk_cache();
        let ipaddr = crate::mopo::prepare_runtime_ipaddr_ini(&dir, esb_server)?;
        let gwyaz_path = crate::mopo::find_gwyaz_path(&dir).ok_or_else(|| {
            "未找到 gwyaz.mrp，请将冒泡社区入口包放入 mythroad/gwy/ 目录".to_owned()
        })?;
        crate::store::ensure_vita_net_init()?;
        crate::diagnostics::record(&format!("mopo: login gateway ipaddr.ini={ipaddr}"));

        self.begin_async_mopo_teardown();
        self.mopo_last_error = None;
        let specs = crate::mopo::load_mopo_game_specs(&dir);
        let screen_size = self.resolve_mopo_screen_size(resolution);
        let bridge = std::sync::Arc::new(crate::mopo::MopoBridge::new(
            account.trim().to_owned(),
            password.to_owned(),
            esb_server.trim().to_owned(),
            specs,
            false,
            None,
        ));
        self.start_or_defer_mopo_worker(PendingMopoSpawn {
            gwyaz_path,
            screen_size,
            bridge,
            http_login_dir: Some(dir),
            show_foreground: false,
        })?;
        Ok(self.mopo_status())
    }

    pub fn mopo_logout(&mut self) -> crate::mopo::MopoStatusSnapshot {
        if let (Some(ref bridge), Some(ref worker)) = (&self.mopo_bridge, &self.mopo_worker) {
            bridge.queue_logout();
            let _ = worker.send(Event::Custom {
                code: crate::mopo::VM_EVENT_ESB,
                param0: crate::mopo::ESB_SUB_SEND,
                param1: 0,
            });
        }
        self.begin_async_mopo_teardown();
        self.mopo_last_error = None;
        self.mopo_status()
    }

    pub fn mopo_launch_game(
        &mut self,
        mrp_name: &str,
        account: Option<&str>,
        password: Option<&str>,
        esb_server: Option<&str>,
        resolution: Option<&str>,
    ) -> Result<crate::mopo::MopoStatusSnapshot, String> {
        if self.worker.is_some() {
            return Err("请先停止当前运行的游戏".to_owned());
        }
        let dir = self.catalog.games_dir().to_path_buf();
        let specs = crate::mopo::load_mopo_game_specs(&dir);
        let spec = specs
            .iter()
            .find(|s| s.mrp_name.eq_ignore_ascii_case(mrp_name.trim()))
            .cloned()
            .ok_or_else(|| format!("未找到冒泡网游配置: {mrp_name}"))?;

        crate::mopo::stage_game_files_for_gwy(&dir, &spec);
        if !crate::mopo::has_mopo_file(&dir, &spec.mrp_name) {
            return Err(format!(
                "缺少游戏主包 {}，请先复制到 mythroad/gwy/ 目录",
                spec.mrp_name
            ));
        }

        // Reuse live ESB session if already logged in or connecting.
        let reuse_phase = self.mopo_bridge.as_ref().map(|b| b.phase());
        if self.mopo_worker.is_some()
            && matches!(
                reuse_phase,
                Some(
                    crate::mopo::MopoPhase::LoggedIn
                        | crate::mopo::MopoPhase::BootingMainExt
                        | crate::mopo::MopoPhase::ConnectingEsb
                        | crate::mopo::MopoPhase::LoggingIn
                )
            )
        {
            let launch_now = {
                let bridge = self.mopo_bridge.as_ref().unwrap();
                let worker = self.mopo_worker.as_ref().unwrap();
                let launch_now = bridge.prepare_launch_game(spec)?;
                if launch_now {
                    worker
                        .send(Event::Custom {
                            code: crate::mopo::VM_EVENT_START_MRP,
                            param0: 1,
                            param1: 0,
                        })
                        .map_err(String::from)?;
                }
                launch_now
            };
            if launch_now {
                self.mopo_paused = false;
                self.mopo_stopping = false;
                self.refresh_mopo_state_cache();
            }
            return Ok(self.mopo_status());
        }

        // Otherwise start a fresh headless ESB login and auto-launch this game upon auth success.
        let cfg = crate::mopo::load_mopo_config(&dir);
        let acct = account
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.account.trim());
        let pwd = password
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.password.as_str());
        let esb = esb_server
            .map(str::trim)
            .unwrap_or(cfg.esb_server.trim());
        let _ = std::fs::create_dir_all(dir.join("system"));
        let _ = std::fs::create_dir_all(dir.join("gwy"));
        let _ = crate::mopo::encode_login_request(acct, pwd)?;
        let ipaddr = crate::mopo::prepare_runtime_ipaddr_ini(&dir, esb)?;
        let gwyaz_path = crate::mopo::find_gwyaz_path(&dir).ok_or_else(|| {
            "未找到 gwyaz.mrp，请将冒泡社区入口包放入 mythroad/gwy/ 目录".to_owned()
        })?;
        crate::store::ensure_vita_net_init()?;
        crate::diagnostics::record(&format!("mopo: launch gateway ipaddr.ini={ipaddr}"));

        self.begin_async_mopo_teardown();
        self.mopo_last_error = None;
        let screen_size = self.resolve_mopo_screen_size(resolution);
        let bridge = std::sync::Arc::new(crate::mopo::MopoBridge::new(
            acct.to_owned(),
            pwd.to_owned(),
            esb.to_owned(),
            specs,
            false,
            Some(spec),
        ));
        self.start_or_defer_mopo_worker(PendingMopoSpawn {
            gwyaz_path,
            screen_size,
            bridge,
            http_login_dir: Some(dir),
            show_foreground: false,
        })?;
        Ok(self.mopo_status())
    }

    /// Directly boot `gwyaz.mrp` in visible foreground mode so users can also log in
    /// or register through MopO's built-in Mythroad UI + Vita `SceImeDialog`.
    pub fn mopo_launch_direct(
        &mut self,
        esb_server: Option<&str>,
        resolution: Option<&str>,
    ) -> Result<crate::mopo::MopoStatusSnapshot, String> {
        if self.worker.is_some() {
            return Err("请先停止当前运行的游戏".to_owned());
        }
        let dir = self.catalog.games_dir().to_path_buf();
        let _ = std::fs::create_dir_all(dir.join("system"));
        let _ = std::fs::create_dir_all(dir.join("gwy"));
        let cfg = crate::mopo::load_mopo_config(&dir);
        let esb = esb_server
            .map(str::trim)
            .unwrap_or(cfg.esb_server.trim());
        let ipaddr = crate::mopo::prepare_runtime_ipaddr_ini(&dir, esb)?;
        let gwyaz_path = crate::mopo::find_gwyaz_path(&dir).ok_or_else(|| {
            "未找到 gwyaz.mrp，请将冒泡社区入口包放入 mythroad/gwy/ 目录".to_owned()
        })?;
        crate::store::ensure_vita_net_init()?;
        crate::diagnostics::record(&format!("mopo: direct gateway ipaddr.ini={ipaddr}"));
        if crate::mopo::uses_http_login_endpoint(esb) {
            let esb_owned = esb.to_owned();
            let dir_clone = dir.clone();
            let _ = std::thread::Builder::new()
                .name("mopo-esb-dns".into())
                .spawn(move || {
                    crate::mopo::refresh_official_esb_ipaddr_ini(&dir_clone, &esb_owned);
                });
        }

        self.begin_async_mopo_teardown();
        self.mopo_last_error = None;
        let specs = crate::mopo::load_mopo_game_specs(&dir);
        let screen_size = self.resolve_mopo_screen_size(resolution);
        let bridge = std::sync::Arc::new(crate::mopo::MopoBridge::new(
            cfg.account,
            String::new(),
            esb.to_owned(),
            specs,
            true,
            None,
        ));
        self.start_or_defer_mopo_worker(PendingMopoSpawn {
            gwyaz_path,
            screen_size,
            bridge,
            http_login_dir: None,
            show_foreground: true,
        })?;
        Ok(self.mopo_status())
    }
}

#[cfg(test)]
mod mopo_session_tests {
    use super::*;

    #[test]
    fn mopo_config_roundtrip_and_missing_gwyaz_error() {
        let base = std::env::temp_dir().join(format!("mrp-session-mopo-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&mythroad).unwrap();

        let catalog = Catalog::scan(&mythroad).unwrap();
        let mut session = SessionManager::new(catalog);

        let initial = session.mopo_status();
        assert_eq!(initial.phase, crate::mopo::MopoPhase::Idle);
        assert!(!initial.has_gwyaz);
        assert!(!initial.games.is_empty());

        let cfg = crate::mopo::MopoAccountConfig {
            account: "vita_hero".into(),
            password: "secret".into(),
            remember_password: true,
            esb_server: "127.0.0.1:10000".into(),
            resolution: "240x320".into(),
            last_sky_id: 0,
            last_nick_name: String::new(),
            config_version: crate::mopo::MOPO_CONFIG_VERSION,
        };
        let saved = session.mopo_save_config(&cfg).unwrap();
        assert_eq!(saved.account, "vita_hero");
        assert_eq!(saved.password, "secret");
        assert_eq!(saved.esb_server, "127.0.0.1:10000");
        let raw_cfg = std::fs::read_to_string(crate::mopo::mopo_config_path(&mythroad)).unwrap();
        assert!(!raw_cfg.contains("vita_hero"));
        assert!(!raw_cfg.contains("secret"));
        assert!(raw_cfg.contains("enc:v1:"));
        assert_eq!(
            std::fs::read_to_string(mythroad.join("ipaddr.ini")).unwrap(),
            "127.0.0.1:10000"
        );

        let err = session
            .mopo_login("vita_hero", "secret", "127.0.0.1:10000", Some("320x480"))
            .unwrap_err();
        assert!(err.contains("gwyaz.mrp"), "unexpected error: {err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn async_mopo_teardown_is_nonblocking_and_background_lobby_allows_gallery_file_ops() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        use std::time::{Duration, Instant};

        let base = std::env::temp_dir().join(format!("mrp-session-async-drain-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&mythroad).unwrap();

        // Create two valid minimal standalone MRP packages in the gallery directory.
        let make_mrp = |name: &str, title: &str| {
            let mut pkg = vec![0u8; 240];
            pkg[0..4].copy_from_slice(b"MRPG");
            pkg[4..8].copy_from_slice(&232u32.to_le_bytes());
            pkg[8..12].copy_from_slice(&240u32.to_le_bytes());
            let tb = title.as_bytes();
            pkg[28..28 + tb.len().min(20)].copy_from_slice(&tb[..tb.len().min(20)]);
            std::fs::write(mythroad.join(name), pkg).unwrap();
        };
        make_mrp("offline_a.mrp", "OfflineA");
        make_mrp("offline_b.mrp", "OfflineB");

        let catalog = Catalog::scan(&mythroad).unwrap();
        let mut session = SessionManager::new(catalog);
        assert_eq!(session.games().len(), 2);

        // Attach a simulated background-logged-in MopO worker that exits 120ms after stop is released.
        let release_worker = Arc::new(AtomicBool::new(false));
        let release_clone = release_worker.clone();
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let handle = std::thread::spawn(move || {
            while !release_clone.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(60));
            Ok(skymrp::RunOutcome::Stopped)
        });
        let bg_bridge = Arc::new(crate::mopo::MopoBridge::new(
            "hero".into(),
            String::new(),
            String::new(),
            Vec::new(),
            false,
            None,
        ));
        session.mopo_bridge = Some(bg_bridge);
        session.mopo_worker = Some(Worker::test_fixture(tx, handle, true, false, false));

        // 1. Background lobby session must NOT prevent Vita auto-suspend and must NOT block
        //    standalone gallery rename/delete operations.
        assert!(!session.is_mopo_foreground());
        assert!(!session.should_prevent_auto_suspend());
        let id_a = session.games()[0].id.clone();
        session.rename_game(&id_a, "RenamedA").expect("background MopO lobby must allow gallery rename");
        let id_b = session.games()[1].id.clone();
        session.delete_game(&id_b).expect("background MopO lobby must allow gallery delete");
        assert_eq!(session.games().len(), 1);
        assert!(session.mopo_worker.is_some(), "gallery file ops keep MopO lobby session intact");

        // 2. Starting a standalone game must asynchronously queue MopO teardown without blocking Core 0.
        let t0 = Instant::now();
        let state = session
            .command(Command::Start { game_id: session.games()[0].id.clone() })
            .expect("Start must succeed while background MopO worker is present");
        let cmd_elapsed = t0.elapsed();
        assert!(
            cmd_elapsed < Duration::from_millis(40),
            "command(Start) must not block Core 0 on Worker::drop join(), took {cmd_elapsed:?}"
        );
        assert_eq!(state.phase, Phase::Loading);
        assert!(session.should_prevent_auto_suspend());
        assert_eq!(session.draining_mopo_workers.len(), 1);

        // While draining, tick() must defer spawning the offline worker so two VMs never overlap.
        session.tick();
        assert!(session.worker.is_none(), "offline worker must wait until draining MopO worker exits");
        assert_eq!(session.draining_mopo_workers.len(), 1);

        // Release the draining thread and pump tick() until reaped.
        release_worker.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !session.draining_mopo_workers.is_empty() && Instant::now() < deadline {
            session.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(session.draining_mopo_workers.is_empty(), "draining MopO worker must be reaped by tick()");

        // Clean up the spawned offline worker cleanly before removing temp files.
        session.request_stop_all();
        let stop_deadline = Instant::now() + Duration::from_secs(2);
        while session.has_worker() && Instant::now() < stop_deadline {
            session.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
