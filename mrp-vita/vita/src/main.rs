//! Development entry. Bundle files must be produced by the PocketJS Vita compiler.
use mrp_vita_host::{catalog::Catalog, session::SessionManager, control::{Command,Phase},
    ime::{self, ImeOwner},
    interaction::{InteractionRouter,InteractionLayout,LeftStickDpad,TouchContact,WingAction},menu_input::{MenuInputGate,menu_buttons}};
use mrp_vita_native::{GameTexture,compose_latest_with_dialog};
use mrp_vita_host::diagnostics::{self,record};
use pocketjs_vita::{Runtime,input};
use std::{cell::RefCell,rc::Rc,sync::Arc,time::Duration};

#[no_mangle]
pub static sceUserMainThreadStackSize: u32 = 2 * 1024 * 1024;
#[no_mangle]
pub static _newlib_heap_size_user: u32 = 128 * 1024 * 1024;

// SELECT and the visible menu touch target pause; no hidden shutdown chord.
// Closing the application uses the Vita system UI, not a gameplay combination.
unsafe fn run()->Result<(),String> {
    // Pin main UI and render thread to Core 0 (SCE_KERNEL_CPU_MASK_USER_0 = 0x00010000).
    let main_thid = vitasdk_sys::sceKernelGetThreadId();
    let aff_ret = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(main_thid, 0x0001_0000);
    record(&format!("main thread affinity pinned to Core 0: thid={main_thid} ret={aff_ret}"));

    let root = if std::path::Path::new("ux0:data/Mrpemu/mythroad").is_dir() {
        "ux0:data/Mrpemu/mythroad"
    } else if std::path::Path::new("ux0:/data/Mrpemu/mythroad").is_dir() {
        "ux0:/data/Mrpemu/mythroad"
    } else if std::path::Path::new("ux0:data/mrp-vita/games").is_dir() {
        "ux0:data/mrp-vita/games"
    } else {
        std::fs::create_dir_all("ux0:data/Mrpemu/mythroad").map_err(|e|e.to_string())?;
        "ux0:data/Mrpemu/mythroad"
    };

    // Pin a single sequential boot asset reader to Core 1 so it neither preempts
    // Core 0 nor thrashes the ux0: bus with 3 concurrent app0: reads. `app0:ui.js`
    // is read lazily ONLY when `app0:ui.qbc` is missing or rejected.
    let asset_reader = std::thread::Builder::new()
        .name("mrp-ui-assets".into())
        .stack_size(64 * 1024)
        .spawn(|| -> Result<(Arc<[u8]>, u128, Option<Arc<[u8]>>, u128), String> {
            unsafe {
                let thid = vitasdk_sys::sceKernelGetThreadId();
                let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0002_0000);
            }
            let t_pak = std::time::Instant::now();
            let pak: Arc<[u8]> = std::fs::read("app0:ui.pak")
                .map_err(|e| format!("UI pak missing: {e}"))?
                .into();
            let pak_ms = t_pak.elapsed().as_millis();
            let t_qbc = std::time::Instant::now();
            let qbc = match std::fs::read("app0:ui.qbc") {
                Ok(bytes) if !bytes.is_empty() => Some(bytes.into()),
                Ok(_) => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("UI bytecode unreadable: {e}")),
            };
            let qbc_ms = t_qbc.elapsed().as_millis();
            Ok((pak, pak_ms, qbc, qbc_ms))
        })
        .map_err(|e| e.to_string())?;

    // Open Vita primary hardware audio port (MAIN port requires 48000 Hz on VitaSDK).
    let (audio_port, audio_frames) = unsafe {
        let mut chosen = (-1i32, 1024usize);
        let rate = mrp_vita_host::audio_player::OUTPUT_SAMPLE_RATE as i32;
        for (kind, frames, label) in [
            (vitasdk_sys::SCE_AUDIO_OUT_PORT_TYPE_MAIN, 1024i32, "MAIN/1024@48k"),
            (vitasdk_sys::SCE_AUDIO_OUT_PORT_TYPE_MAIN, 512i32, "MAIN/512@48k"),
            (vitasdk_sys::SCE_AUDIO_OUT_PORT_TYPE_BGM, 1024i32, "BGM/1024@48k"),
        ] {
            let p = vitasdk_sys::sceAudioOutOpenPort(
                kind as _,
                frames,
                rate,
                vitasdk_sys::SCE_AUDIO_OUT_MODE_STEREO as _,
            );
            record(&format!("Audio open {label}: ret={p:#x}"));
            if p >= 0 {
                chosen = (p, frames as usize);
                break;
            }
        }
        chosen
    };

    if audio_port < 0 {
        // A missing port still lets the emulator run; record it so a silent
        // device report can be traced to the open failure instead of the mixer.
        record("Audio unavailable: every sceAudioOutOpenPort attempt failed");
    } else {
        let mut vol = [
            vitasdk_sys::SCE_AUDIO_VOLUME_0DB as i32,
            vitasdk_sys::SCE_AUDIO_VOLUME_0DB as i32,
        ];
        let set_vol = unsafe {
            vitasdk_sys::sceAudioOutSetVolume(
                audio_port,
                (vitasdk_sys::SCE_AUDIO_VOLUME_FLAG_L_CH | vitasdk_sys::SCE_AUDIO_VOLUME_FLAG_R_CH) as _,
                vol.as_mut_ptr(),
            )
        };
        record(&format!("Audio volume set: ret={set_vol:#x} (0dB both channels)"));
        struct AudioStats {
            blocks: u64,
            voices: usize,
            peak: i32,
            win_peak: i32,
            peak_seen: i32,
            ret: i32,
            render_us_max: u128,
            work_us_max: u128,
            work_over_budget: u64,
            budget_us: u128,
        }
        // record() may perform a synchronous flush when the log fills. Keep all
        // formatting/storage I/O off the real-time thread; drop telemetry if busy.
        let (stats_tx, stats_rx) = std::sync::mpsc::sync_channel::<AudioStats>(4);
        if let Err(e) = std::thread::Builder::new()
            .name("mrp-audio-log".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                unsafe {
                    let thid = vitasdk_sys::sceKernelGetThreadId();
                    let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                    let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 160);
                }
                while let Ok(s) = stats_rx.recv() {
                    record(&format!(
                        "audio out: blocks={} voices={} peak={} win_peak={} peak_seen={} ret={} buffers=2 render_us_max={} work_us_max={} work_over_budget={} budget_us={}",
                        s.blocks, s.voices, s.peak, s.win_peak, s.peak_seen, s.ret,
                        s.render_us_max, s.work_us_max, s.work_over_budget, s.budget_us
                    ));
                }
            })
        {
            record(&format!("Audio diagnostics thread unavailable: {e}"));
        }
        if let Err(e) = std::thread::Builder::new()
            .name("mrp-audio".into())
            .stack_size(96 * 1024)
            .spawn(move || {
                unsafe {
                    let thid = vitasdk_sys::sceKernelGetThreadId();
                    // Pin audio output thread to Core 2 (0x0004_0000) so it never preempts
                    // Core 0 (60Hz render) or Core 1 (mrp-core emulator worker).
                    let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                    vitasdk_sys::sceKernelChangeThreadPriority(thid, 64);
                }
                // Blocking output waits for acceptance, NOT playback completion.
                // Never clear/remix its still-playing grain: alternate aligned buffers,
                // as SDL's Vita backend does. Keep both alive for the thread's lifetime.
                let mut samples = Box::new(mrp_vita_host::audio_player::AudioOutputBuffers::new(audio_frames));
                let budget_us = audio_frames as u128 * 1_000_000
                    / mrp_vita_host::audio_player::OUTPUT_SAMPLE_RATE as u128;
                let mut blocks: u64 = 0;
                let mut win_peak: i32 = 0;
                let mut peak_seen: i32 = 0;
                let mut audible_logged = false;
                let mut render_us_max = 0;
                let mut work_us_max = 0;
                let mut work_over_budget = 0;
                let mut last_return = std::time::Instant::now();
                loop {
                    let mut peak = 0i32;
                    let ret = samples.submit_next(|slice| {
                        let render_start = std::time::Instant::now();
                        mrp_vita_host::audio_player::render_audio_block(slice);
                        render_us_max = render_us_max.max(render_start.elapsed().as_micros());
                        for sample in slice.iter() {
                            peak = peak.max((*sample as i32).abs());
                        }
                        let work_us = last_return.elapsed().as_micros();
                        work_us_max = work_us_max.max(work_us);
                        if work_us > budget_us {
                            work_over_budget += 1;
                        }
                        unsafe {
                            vitasdk_sys::sceAudioOutOutput(audio_port, slice.as_ptr() as *const _)
                        }
                    });
                    last_return = std::time::Instant::now();
                    win_peak = win_peak.max(peak);
                    peak_seen = peak_seen.max(peak);
                    blocks += 1;
                    let first_audible = peak > 0 && !audible_logged;
                    if first_audible {
                        audible_logged = true;
                    }
                    if first_audible || blocks == 1 || blocks % 256 == 0 || ret < 0 {
                        let _ = stats_tx.try_send(AudioStats {
                            blocks,
                            voices: mrp_vita_host::audio_player::active_voice_count(),
                            peak,
                            win_peak,
                            peak_seen,
                            ret,
                            render_us_max,
                            work_us_max,
                            work_over_budget,
                            budget_us,
                        });
                        win_peak = 0;
                    }
                    if ret < 0 {
                        // Do not spin when the port rejects a buffer. submit_next keeps
                        // the unaccepted grain selected, leaving the playing one intact.
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            })
        {
            record(&format!("Audio output thread unavailable: {e}; releasing port"));
            unsafe { let _ = vitasdk_sys::sceAudioOutReleasePort(audio_port); }
        }
    }

    let session=Rc::new(RefCell::new(SessionManager::new(Catalog::scan_fast_open(root)?)));
    record(&format!("catalog loaded: {} games", session.borrow().games().len()));
    // Pre-initialize PS Vita SceNet / SceNetCtl on Core 2 so MopO ESB and online
    // MRP games can immediately open TCP sockets without blocking Core 0 startup.
    let _ = std::thread::Builder::new()
        .name("mrp-net-init".into())
        .stack_size(64 * 1024)
        .spawn(|| {
            unsafe {
                let thid = vitasdk_sys::sceKernelGetThreadId();
                let _ = vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                let _ = vitasdk_sys::sceKernelChangeThreadPriority(thid, 150);
            }
            if let Err(e) = mrp_vita_host::store::ensure_vita_net_init() {
                record(&format!("background SceNet init deferred/failed: {e}"));
            } else {
                record("background SceNet init ready");
            }
        });
    for font in ["gb12.uc2","gb16.uc2"] {
        let path=format!("{root}/system/{font}");
        record(&format!("font {path}: {:?}",std::fs::metadata(&path).map(|m|m.len())));
    }
    let pak_wait_t0 = std::time::Instant::now();
    let (pak, pak_total_ms, qbc, qbc_read_ms) = asset_reader
        .join()
        .map_err(|_| "UI asset reader thread panicked".to_string())??;
    let pak_ms = pak_wait_t0.elapsed().as_millis();
    let rt_t0 = std::time::Instant::now();
    let mut runtime=Runtime::with_owned_pak(pak)?;
    let rt_init_ms = rt_t0.elapsed().as_millis();
    if let Err(e)=mrp_vita_js_bridge::register(runtime.context(),runtime.global(),session.clone()) {
        runtime.shutdown(); return Err(e);
    }
    let mut texture=GameTexture::default();
    texture.set_filter(mrp_vita_host::settings::get_screen_filter());
    let eval_result = (|| -> Result<(), String> {
        let eval_t0 = std::time::Instant::now();
        let mut js_read_ms = 0u128;
        let qbc_bytes = qbc.as_ref().map_or(0, |b| b.len());
        let mut loader = "bytecode";
        let read_js_source = |js_read_ms: &mut u128| -> Result<String, String> {
            let t = std::time::Instant::now();
            let mut js = std::fs::read_to_string("app0:ui.js")
                .map_err(|e| format!("UI bundle missing: {e}"))?;
            if !js.ends_with('\0') { js.push('\0'); }
            *js_read_ms = t.elapsed().as_millis();
            Ok(js)
        };
        match qbc.as_deref() {
            Some(image) => match runtime.eval_bytecode(image) {
                Ok(()) => {}
                Err(e) if e.is_rejected() => {
                    record(&format!("UI bytecode {e}; falling back to ui.js"));
                    loader = "source-fallback";
                    let js = read_js_source(&mut js_read_ms)?;
                    runtime.eval(&js)?;
                }
                Err(e) => return Err(format!("UI bytecode {e}")),
            },
            None => {
                loader = "source";
                let js = read_js_source(&mut js_read_ms)?;
                runtime.eval(&js)?;
            }
        }
        // Release the bytecode buffer immediately so it does not stay pinned for the app lifetime.
        drop(qbc);
        let eval_ms = eval_t0.elapsed().as_millis();
        record(&format!(
            "UI evaluated; entering render loop (pak_read_ms={pak_total_ms} pak_wait_ms={pak_ms} js_read_ms={js_read_ms} qbc_read_ms={qbc_read_ms} runtime_init_ms={rt_init_ms} js_eval_ms={eval_ms} ui_loader={loader} qbc_bytes={qbc_bytes})"
        ));
        Ok(())
    })();
    let result = eval_result.and_then(|()| -> Result<(), String> {
        let mut logged_state=session.borrow().state().clone();
        let mut heartbeat=std::time::Instant::now();
        let mut router=InteractionRouter::default();
        let mut left_stick=LeftStickDpad::default();
        let mut layout=InteractionLayout::shared();
        let mut menu_gate=MenuInputGate::default();
        let mut last_phase=Phase::Idle;
        let mut menu_requested=false;
        let mut pointer_log_count=0u32;
        let mut metrics=mrp_vita_host::performance::RenderMetrics::default();
        let mut perf_start=std::time::Instant::now();
        let mut perf_base=mrp_vita_host::frame::FrameStats::default();
        let mut perf_state=logged_state.clone();
        let mut last_buttons = 0u32;
        let mut contacts: Vec<TouchContact> = Vec::with_capacity(8);
        let mut ui_settle_frames: u8 = 2;
        let mut last_ui_refresh = std::time::Instant::now();
        let mut last_wing_press_mask: u32 = 0;
        let mut wing_feedback = mrp_vita_host::wing_feedback::WingFeedback::default();
        let mut ime_owner = ImeOwner::None;
        let mut last_power_tick = std::time::Instant::now();
        loop {
            let frame_start=std::time::Instant::now();
            session.borrow_mut().tick();
            // Prevent PS Vita auto-suspend only during active gameplay/loading or foreground
            // MopO online play, letting the console auto-suspend normally in Gallery/Lobby.
            if session.borrow().should_prevent_auto_suspend()
                && last_power_tick.elapsed() >= Duration::from_secs(15)
            {
                extern "C" {
                    fn sceKernelPowerTick(type_: u32) -> i32;
                }
                const SCE_KERNEL_POWER_TICK_DISABLE_AUTO_SUSPEND: u32 = 1;
                let _ = sceKernelPowerTick(SCE_KERNEL_POWER_TICK_DISABLE_AUTO_SUSPEND);
                last_power_tick = std::time::Instant::now();
            }
            if ime::take_guest_cancel_requested() && ime_owner == ImeOwner::Guest {
                ime::vita_ffi::close();
                ime_owner = ImeOwner::None;
                menu_gate.invalidate();
            }
            if ime_owner == ImeOwner::None {
                if let Some(req) = ime::take_pending_request() {
                    match ime::vita_ffi::open(&req.title, &req.initial, req.max_len, req.password) {
                        Ok(()) => {
                            ime_owner = req.owner;
                            menu_gate.invalidate();
                            left_stick.reset();
                        }
                        Err(err) => {
                            record(&format!("IME open failed: {err}"));
                            if req.owner == ImeOwner::Ui {
                                ime::finish_ui_ime(false, String::new());
                                ui_settle_frames = 2;
                            }
                        }
                    }
                }
            } else if let Some(outcome) = ime::vita_ffi::poll() {
                let finished_owner = ime_owner;
                ime_owner = ImeOwner::None;
                match (finished_owner, outcome) {
                    (ImeOwner::Ui, Some(text)) => {
                        ime::finish_ui_ime(true, text);
                        ui_settle_frames = 2;
                    }
                    (ImeOwner::Ui, None) => {
                        ime::finish_ui_ime(false, String::new());
                        ui_settle_frames = 2;
                    }
                    (ImeOwner::Guest, Some(text)) => {
                        session.borrow_mut().send_guest_ime_result(true, &text);
                    }
                    (ImeOwner::Guest, None) => {
                        session.borrow_mut().send_guest_ime_result(false, "");
                    }
                    _ => {}
                }
                menu_gate.invalidate();
            }
            let ime_active = ime_owner != ImeOwner::None;
            let state_changed = session.borrow().state() != &logged_state;
            if state_changed {
                let current=session.borrow().state().clone();
                if matches!(current.phase, Phase::Idle | Phase::Loading) {
                    mrp_vita_host::settings::set_pure_keys(false);
                    mrp_vita_host::settings::set_wing_press_mask(0);
                    last_wing_press_mask = 0;
                    wing_feedback.clear();
                    if texture.has_texture() {
                        // Keep the CDRAM texture allocated for reuse by the next game;
                        // just mark contents stale so the old frame never shows while loading.
                        texture.mark_stale();
                    }
                }
                ui_settle_frames = 2;
                record(&format!("session state {current:?}")); logged_state=current;
                diagnostics::request_flush();
            }
            if perf_state!=logged_state {
                // Never mix two games or paused time into one rate interval.
                metrics=Default::default();perf_start=std::time::Instant::now();
                perf_base=session.borrow().frame_stats().unwrap_or_default();
                perf_state=logged_state.clone();
            }
            if heartbeat.elapsed()>=Duration::from_secs(10) {
                record(&format!("UI heartbeat state={:?} worker={}",logged_state,session.borrow().has_worker()));
                heartbeat=std::time::Instant::now();
            }
            let pad=input::read();
            let wanted_filter = mrp_vita_host::settings::get_screen_filter();
            if texture.filter() != wanted_filter {
                texture.set_filter(wanted_filter);
            }
            let filter_chord = !ime_active && (pad.buttons & (0x100 | 0x200 | 0x1000)) == (0x100 | 0x200 | 0x1000);
            let prev_chord = (last_buttons & (0x100 | 0x200 | 0x1000)) == (0x100 | 0x200 | 0x1000);
            if filter_chord && !prev_chord {
                let next_filter = texture.cycle_filter();
                let mut s = mrp_vita_host::settings::get_current_settings();
                s.filter = next_filter.as_str().into();
                let _ = session.borrow_mut().save_settings(&s);
                ui_settle_frames = 2;
                record(&format!("display screen filter cycled: {} ({})", next_filter.as_str(), next_filter.label_zh()));
            }
            let scale_chord = !ime_active && (pad.buttons & (0x100 | 0x200 | 0x8000)) == (0x100 | 0x200 | 0x8000);
            let prev_scale_chord = (last_buttons & (0x100 | 0x200 | 0x8000)) == (0x100 | 0x200 | 0x8000);
            if scale_chord && !prev_scale_chord {
                let new_mode = router.toggle_scale_mode();
                layout.scale_mode = new_mode;
                let mut s = mrp_vita_host::settings::get_current_settings();
                s.zoom = match new_mode {
                    mrp_vita_host::viewport::DisplayScaleMode::AspectFit => "auto".into(),
                    mrp_vita_host::viewport::DisplayScaleMode::Integer1x => "1".into(),
                    mrp_vita_host::viewport::DisplayScaleMode::Fill => "fit".into(),
                };
                let _ = session.borrow_mut().save_settings(&s);
                ui_settle_frames = 2;
                record(&format!("display scale mode toggled: {:?}", new_mode));
            }
            last_buttons = pad.buttons;
            let touches=input::read_touches();
            contacts.clear();
            contacts.extend(touches.packed().iter().map(|p|TouchContact{
                id:p>>18,x:(p&0x1ff) as f32*2.0,y:((p>>9)&0x1ff) as f32*2.0}));
            let phase=logged_state.phase;
            let guest_dimensions=texture.dimensions();
            if phase!=last_phase {menu_gate.invalidate(); left_stick.reset();}
            if phase==Phase::Running && matches!(last_phase,Phase::Paused|Phase::Loading) {menu_requested=false;}
            if phase!=Phase::Running {menu_requested=false;}
            let live_scale = mrp_vita_host::settings::get_display_scale_mode();
            if layout.scale_mode != live_scale {
                layout.scale_mode = live_scale;
                router.set_scale_mode(live_scale);
            }
            router.set_pure_mode(
                mrp_vita_host::settings::is_pure_wings(),
                mrp_vita_host::settings::is_pure_keys(),
            );
            let stick_dpad = left_stick.update(pad.lx, pad.ly);
            let routed_buttons = pad.buttons | stick_dpad;
            let output=router.update(phase==Phase::Running && !menu_requested && !ime_active,routed_buttons,&contacts,guest_dimensions);
            // Native owns every press and touch. Feedback observes the routed
            // key union, including physical buttons, without adding guest edges.
            // Per-key minimums keep rapid taps visible; only mask changes wake JS.
            let visual_wing_mask = wing_feedback.update(
                phase == Phase::Running && !menu_requested && !ime_active,
                output.held_key_mask,
                output.wing_touch_mask,
                std::time::Instant::now(),
            );
            if visual_wing_mask != last_wing_press_mask {
                mrp_vita_host::settings::set_wing_press_mask(visual_wing_mask);
                last_wing_press_mask = visual_wing_mask;
                ui_settle_frames = ui_settle_frames.max(1);
            }
            if let Some(action) = output.wing_action {
                match action {
                    WingAction::TogglePureWings => {
                        let mut s = mrp_vita_host::settings::get_current_settings();
                        s.pure_wings = !s.pure_wings;
                        mrp_vita_host::settings::set_pure_keys(false);
                        let _ = session.borrow_mut().save_settings(&s);
                    }
                    WingAction::TogglePureKeys => {
                        mrp_vita_host::settings::toggle_pure_keys();
                    }
                    WingAction::ToggleReversed => {
                        let mut s = mrp_vita_host::settings::get_current_settings();
                        s.keypad_side = if s.keypad_side == "reverse" { "normal".into() } else { "reverse".into() };
                        let _ = session.borrow_mut().save_settings(&s);
                    }
                }
                ui_settle_frames = 2;
            }
            // Deliver release edges BEFORE Pause queues lifecycle work.
            if !output.keys.is_empty() {
                if let Err(e)=session.borrow_mut().send_key_edges(&output.keys) {record(&format!("input keys: {e}"));}
            }
            for edge in output.pointer {
                let result=session.borrow_mut().send_pointer_edge(edge);
                // Bounded diagnostic: distinguish sampling/routing failures from
                // an application that receives touches but chooses not to move.
                if pointer_log_count<64 {
                    record(&format!("touch guest={guest_dimensions:?} contacts={contacts:?} event={edge:?} delivery={result:?}"));
                    pointer_log_count+=1;
                }
                if let Err(e)=result {record(&format!("input pointer: {e}"));}
            }
            if output.request_menu {
                match session.borrow_mut().command(Command::Pause {}) {
                    Ok(_)=>menu_requested=true,
                    Err(e)=>record(&format!("pause request rejected: {e}")),
                }
            }
            let show_menu=phase!=Phase::Running;
            last_phase=phase;
            let analog_neutral=pad.lx.abs_diff(128)<32 && pad.ly.abs_diff(128)<32;
            let ui_allowed = !ime_active
                && menu_gate.update(show_menu, pad.buttons, touches.packed().len(), analog_neutral);
            let ui_interval = if mrp_vita_host::settings::should_show_fps() {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(500)
            };
            let run_ui_frame = !ime_active
                && (show_menu
                    || ui_allowed
                    || state_changed
                    || ui_settle_frames > 0
                    || last_ui_refresh.elapsed() >= ui_interval);
            let ui_start=std::time::Instant::now();
            if run_ui_frame {
                runtime.frame_with_input(if ui_allowed {menu_buttons(routed_buttons) as i32}else{0},
                    if ui_allowed {pad.left_analog()}else{0x8080},
                    &if ui_allowed {touches}else{input::TouchSnapshot::EMPTY})?;
                runtime.tick();
                last_ui_refresh = std::time::Instant::now();
                ui_settle_frames = ui_settle_frames.saturating_sub(1);
            }
            let ui_time=ui_start.elapsed();
            let live_filter = mrp_vita_host::settings::get_screen_filter();
            if texture.filter() != live_filter {
                texture.set_filter(live_filter);
            }
            let compose_start=std::time::Instant::now();
            let show_game = phase == Phase::Running || phase == Phase::Paused;
            let (has_frame, upload_time)=compose_latest_with_dialog(
                &mut runtime,
                &mut texture,
                || session.borrow().take_frame(),
                &layout,
                show_game,
                ime_active,
            )?;
            metrics.sample(has_frame,ui_time,upload_time,compose_start.elapsed(),frame_start.elapsed());
            if perf_start.elapsed()>=Duration::from_secs(5) {
                let end=session.borrow().frame_stats().unwrap_or_default();
                record(&format!("{} phase={:?} game={:?}",metrics.report(perf_start.elapsed(),perf_base,end),phase,perf_state.game_id));
                perf_base=end;perf_start=std::time::Instant::now();
            }
        }
        Ok(())
    });
    // Reap before tearing down the context and GPU. Stop propagation is bounded
    // by CPU batches but synchronous host I/O can still delay it.
    if ime::vita_ffi::is_open() {
        ime::vita_ffi::close();
    }
    if session.borrow().state().phase!=Phase::Idle {
        let _=session.borrow_mut().command(Command::Stop {});
    }
    session.borrow_mut().request_stop_all();
    let exit_deadline = std::time::Instant::now() + Duration::from_millis(1500);
    while session.borrow().has_worker() && std::time::Instant::now() < exit_deadline {
        session.borrow_mut().tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    mrp_vita_host::settings::flush_pending_saves();
    mrp_vita_js_bridge::unregister(runtime.context());
    vita2d_sys::vita2d_wait_rendering_done();
    texture.release();
    runtime.shutdown();
    result
}
fn main() {
    let _=std::fs::create_dir_all("ux0:data/Mrpemu/mythroad");
    let _=std::fs::create_dir_all("ux0:data/Mrpemu/logs");
    // Runs are archived under `logs/run-<stamp>-<seq>.log` (latest 5 kept). The
    // legacy single file is passed only so `init` can delete the duplicate that
    // older versions wrote; it is never written again.
    if let Err(error)=diagnostics::init("ux0:data/Mrpemu/last-run.log") {
        pocketjs_vita::vita_log(format_args!("Could not open diagnostic log: {error}"));
    }
    diagnostics::connect_core();
    // Separate file avoids deadlock if a panic occurs while the normal log locks.
    diagnostics::install_panic_log("ux0:data/Mrpemu/panic.log");
    record(concat!("MRP Vita diagnostics ",env!("MRP_APP_VER"),": starting; profile=",env!("MRP_BUILD_PROFILE")," opt=",env!("MRP_OPT_LEVEL"),"; buffered logs; separate frame metrics; panic=abort"));
    #[cfg(feature = "thumb-decode-reference")]
    record("thumb_decoder=scan; experiment=035");
    #[cfg(not(feature = "thumb-decode-reference"))]
    record("thumb_decoder=lookup; experiment=035");
    #[cfg(feature = "arm-decode-reference")]
    record("arm_decoder=scan; experiment=035");
    #[cfg(not(feature = "arm-decode-reference"))]
    record("arm_decoder=lookup; experiment=035");
    record("arm_jit=restricted-alu-v1; default=off; switch=jit.enable; profile=interpreter-only");
    // The interpreter is single-threaded and CPU-bound, so report the clocks it
    // actually gets and ask for the standard maximum (444/222 MHz). Requesting
    // a higher clock is a normal application privilege; this does not overclock
    // and reports the effective value so a device log can confirm it.
    unsafe {
        let arm_before = vitasdk_sys::scePowerGetArmClockFrequency();
        let bus_before = vitasdk_sys::scePowerGetBusClockFrequency();
        let gpu_before = vitasdk_sys::scePowerGetGpuClockFrequency();
        let arm_set = vitasdk_sys::scePowerSetArmClockFrequency(444);
        let bus_set = vitasdk_sys::scePowerSetBusClockFrequency(222);
        let gpu_set = vitasdk_sys::scePowerSetGpuClockFrequency(222);
        record(&format!("clock before arm={arm_before} bus={bus_before} gpu={gpu_before}; \
request arm=444 -> {arm_set} bus=222 -> {bus_set} gpu=222 -> {gpu_set}; now arm={} bus={} gpu={}",
            vitasdk_sys::scePowerGetArmClockFrequency(),
            vitasdk_sys::scePowerGetBusClockFrequency(),
            vitasdk_sys::scePowerGetGpuClockFrequency()));
    }
    match unsafe{run()} {
        Ok(()) => record("MRP Vita: clean exit"),
        Err(error) => {
            record(&format!("MRP Vita startup/runtime error: {error}"));
            pocketjs_vita::vita_log(format_args!("MRP Vita: {error}"));
        }
    }
    diagnostics::shutdown();
}
