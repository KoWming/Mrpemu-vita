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
        }
    }
    pub fn games(&self) -> &[Game] { self.controller.games() }
    pub fn state(&self) -> &State { self.controller.state() }
    pub fn has_worker(&self) -> bool { self.worker.is_some() }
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
        if self.worker.is_some() {
            return Err("cannot delete game while running".into());
        }
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog.delete_game(id)?;
        self.controller.update_games(self.catalog.games().to_vec())?;
        Ok(())
    }
    pub fn rename_game(&mut self, id: &str, new_name: &str) -> Result<(), String> {
        if self.worker.is_some() {
            return Err("cannot rename game while running".into());
        }
        self.stop_indexer();
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog.rename_game(id, new_name)?;
        self.controller.update_games(self.catalog.games().to_vec())?;
        Ok(())
    }
    pub fn frame_stats(&self) -> Option<crate::frame::FrameStats> {
        self.worker.as_ref().and_then(|w|w.frames().stats().ok())
    }
    pub fn current_fps(&self) -> f32 {
        self.current_fps
    }
    /// Validation and queuing only; even start never spawns until tick.
    pub fn command(&mut self, command: Command) -> Result<State, String> {
        crate::diagnostics::record(&format!("command {command:?}"));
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
        self.worker.as_ref().map_or(Ok(None), |w| w.frames().take_latest().map_err(str::to_owned))
    }
    /// Lifecycle events must use command() so their acknowledgements are tracked.
    pub fn send_input(&mut self, event: Event) -> Result<(), String> {
        if matches!(event, Event::Quit | Event::AppWillEnterBackground | Event::AppDidEnterForeground) {
            return Err("use session commands for lifecycle events".into());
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
}
