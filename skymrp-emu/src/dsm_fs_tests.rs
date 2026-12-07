//! DSM path and filename contracts exercised through synthetic guest memory.
use super::*;
use crate::{hosted::Host, options::Options, window::Window};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestHost;
impl Host for TestHost {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
}

fn environment() -> Environment {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "skymrp-dsm-fs-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
    )).join("mythroad");
    for dir in ["中文", ".disk/a/中文", ".disk/b/中文", "entries", "single"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    for name in ["中文.nes", "RX管理器.mrp", "ascii.txt"] {
        std::fs::write(root.join("entries").join(name), b"fixture").unwrap();
    }
    std::fs::write(root.join("single/中文.nes"), b"fixture").unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = root.join("filesystem.mrp");
    std::fs::write(&path, package).unwrap();
    let options = Options::default();
    let window = Window::hosted(Box::new(TestHost), &options);
    Environment::with_window(path, options, window).unwrap()
}

fn switch(env: &mut Environment, text: &str) {
    let encoded = encoding::utf8_to_gb_bytes(text);
    let input = env.mem.alloc_and_write_cstr(&encoded).cast_const();
    assert_eq!(dsm_switch_path(env, input, encoded.len() as u32 + 1, MutPtr::null(), MutPtr::null()), MrResult::Success as i32);
}

fn assert_current_path(env: &mut Environment, expected: &str) -> Vec<u8> {
    let input = env.mem.alloc_and_write_cstr(b"Y").cast_const();
    let output = env.mem.alloc_and_write(MutPtr::<u8>::null());
    let output_len = env.mem.alloc_and_write(-1i32);
    assert_eq!(dsm_switch_path(env, input, 1, output, output_len), MrResult::Success as i32);
    let ptr = env.mem.read(output);
    let encoded = encoding::utf8_to_gb_bytes(expected);
    assert_eq!(env.mem.read(output_len), encoded.len() as i32, "output_len excludes NUL and counts GBK bytes");
    assert_eq!(env.mem.cstr_at(ptr), encoded.as_ref());
    assert_eq!(env.mem.read(ptr + encoded.len() as u32), 0u8);
    encoded.into_owned()
}

#[test]
fn switch_path_y_has_drive_prefix_trailing_slash_and_gbk_byte_length() {
    let mut env = environment();
    assert_current_path(&mut env, "c:/mythroad/");
    switch(&mut env, "c:/mythroad/中文/");
    assert_eq!(env.fs.working_directory().as_str(), "/mythroad/中文");
    let bytes = assert_current_path(&mut env, "c:/mythroad/中文/");
    assert!(bytes.ends_with(b"\xd6\xd0\xce\xc4/"));
    assert_ne!(bytes.len(), "c:/mythroad/中文/".len());
}

#[test]
fn switch_path_c_a_b_round_trip_actual_directories_and_z_resets() {
    let mut env = environment();
    for (drive_path, guest_path) in [
        ("c:/", "/"),
        ("c:/mythroad/", "/mythroad"),
        ("c:/mythroad/中文/", "/mythroad/中文"),
        ("a:/", "/mythroad/.disk/a"),
        ("a:/中文/", "/mythroad/.disk/a/中文"),
        ("b:/", "/mythroad/.disk/b"),
        ("b:/中文/", "/mythroad/.disk/b/中文"),
    ] {
        switch(&mut env, drive_path);
        assert_eq!(env.fs.working_directory().as_str(), guest_path);
        let queried = assert_current_path(&mut env, drive_path);
        // Switch elsewhere first: replaying Y must actually restore the path.
        switch(&mut env, "Z");
        assert_eq!(env.fs.working_directory().as_str(), "/mythroad");
        assert_current_path(&mut env, "c:/mythroad/");
        let input = env.mem.alloc_and_write_cstr(&queried).cast_const();
        assert_eq!(dsm_switch_path(&mut env, input, queried.len() as u32 + 1, MutPtr::null(), MutPtr::null()), MrResult::Success as i32);
        assert_eq!(env.fs.working_directory().as_str(), guest_path);
        assert_current_path(&mut env, drive_path);
    }
}

#[test]
fn find_start_and_next_return_gbk_names_once_not_empty_success() {
    let mut env = environment();
    let name = env.mem.alloc_and_write_cstr(b"entries").cast_const();
    let buffer = env.mem.alloc(256).cast::<u8>();
    let handle = mr_find_start(&mut env, name, buffer, 256);
    assert!(handle > 0);
    let mut found = BTreeSet::new();
    // HashMap iteration order varies; all entries must survive either API path.
    loop {
        let bytes = env.mem.cstr_at(buffer).to_vec();
        assert!(!bytes.is_empty(), "successful find must not lose a Chinese name");
        assert!(found.insert(bytes), "enumeration returned a duplicate entry");
        assert!(found.len() <= 3, "enumeration failed to terminate");
        let result = mr_find_get_next(&mut env, handle, buffer, 256);
        if result == MrResult::Failed as i32 {
            break;
        }
        assert_eq!(result, MrResult::Success as i32);
    }
    let expected: BTreeSet<Vec<u8>> = ["中文.nes", "RX管理器.mrp", "ascii.txt"]
        .into_iter().map(|name| encoding::utf8_to_gb_bytes(name).into_owned()).collect();
    assert_eq!(found, expected);
    assert_eq!(mr_find_stop(&mut env, handle), MrResult::Success as i32);
    // Force a non-ASCII first entry regardless of hash iteration order.
    let name = env.mem.alloc_and_write_cstr(b"single").cast_const();
    let handle = mr_find_start(&mut env, name, buffer, 256);
    assert!(handle > 0);
    assert_eq!(env.mem.cstr_at(buffer), b"\xd6\xd0\xce\xc4.nes");
    assert_eq!(mr_find_get_next(&mut env, handle, buffer, 256), MrResult::Failed as i32);
    assert_eq!(mr_find_stop(&mut env, handle), MrResult::Success as i32);
}

#[test]
fn find_listing_is_deterministically_sorted_and_invalidated_on_create_and_remove() {
    let mut env = environment();
    let dir_name = env.mem.alloc_and_write_cstr(b"entries").cast_const();
    let buffer = env.mem.alloc(256).cast::<u8>();

    let collect_dir = |env: &mut Environment| -> Vec<Vec<u8>> {
        let h = mr_find_start(env, dir_name, buffer, 256);
        assert!(h > 0);
        let mut out = Vec::new();
        loop {
            let entry = env.mem.cstr_at(buffer).to_vec();
            if !entry.is_empty() {
                out.push(entry);
            }
            if mr_find_get_next(env, h, buffer, 256) == MrResult::Failed as i32 {
                break;
            }
        }
        assert_eq!(mr_find_stop(env, h), MrResult::Success as i32);
        out
    };

    let run1 = collect_dir(&mut env);
    let run2 = collect_dir(&mut env);
    assert_eq!(run1, run2, "cached GBK listing must be deterministic across scans");
    assert_eq!(run1[0], b"ascii.txt");
    assert_eq!(run1[1], encoding::utf8_to_gb_bytes("RX管理器.mrp").as_ref());
    assert_eq!(run1[2], b"\xd6\xd0\xce\xc4.nes");

    // Create a new file inside `entries` and verify cache invalidation exposes it in sorted slot 0.
    let new_file = env.mem.alloc_and_write_cstr(b"entries/000_first.mrp").cast_const();
    let fh = mr_open(&mut env, new_file, MR_FILE_RDWR | MR_FILE_CREATE);
    assert!(fh > 0);
    assert_eq!(mr_close(&mut env, fh as u32), MrResult::Success as i32);

    let after_create = collect_dir(&mut env);
    assert_eq!(after_create.len(), 4);
    assert_eq!(after_create[0], b"000_first.mrp");

    // Remove it and verify cache invalidation restores the original 3-entry list.
    assert_eq!(mr_remove(&mut env, new_file), MrResult::Success as i32);
    let after_remove = collect_dir(&mut env);
    assert_eq!(after_remove, run1);
}

#[test]
fn colonless_drive_switch_path_and_explicit_drive_vfs_paths_succeed() {
    let mut env = environment();
    assert_current_path(&mut env, "c:/mythroad/");

    // SkySDK (`RX管理器.mrp` `sfw\gui\platform.c`) passes bare `"C"` / `"c"` without `:`
    // to `MR_SWITCHPATH (1204)` to enumerate root drives and switch working directories.
    switch(&mut env, "C");
    assert_current_path(&mut env, "c:/");

    switch(&mut env, "c/mythroad/entries");
    assert_current_path(&mut env, "c:/mythroad/entries/");

    switch(&mut env, "a");
    assert_current_path(&mut env, "a:/");
    switch(&mut env, "a/中文");
    assert_current_path(&mut env, "a:/中文/");

    switch(&mut env, "b");
    assert_current_path(&mut env, "b:/");

    // `"Z"` restores the launch directory (`c:/mythroad/`).
    switch(&mut env, "Z");
    assert_current_path(&mut env, "c:/mythroad/");

    // Direct explicit-drive VFS paths (`c:/...`, `a:/...`) must also collapse cleanly in `Fs`.
    let c_file = env
        .mem
        .alloc_and_write_cstr(b"c:/mythroad/entries/ascii.txt")
        .cast_const();
    let fh = mr_open(&mut env, c_file, MR_FILE_RDONLY);
    assert!(fh > 0, "direct c:/ path must resolve through VFS");
    assert_eq!(mr_close(&mut env, fh as u32), MrResult::Success as i32);

    let a_file = env.mem.alloc_and_write_cstr(b"a:/save.dat").cast_const();
    let fh_a = mr_open(&mut env, a_file, MR_FILE_RDWR | MR_FILE_CREATE);
    assert!(fh_a > 0, "direct a:/ path must map into /mythroad/.disk/a");
    assert_eq!(mr_close(&mut env, fh_a as u32), MrResult::Success as i32);
    assert_eq!(mr_remove(&mut env, a_file), MrResult::Success as i32);
}

#[test]
fn ucs2gb_stack_fast_path_null_output_alloc_and_large_fallback() {
    let mut env = environment();
    let _ = env.mythroad.state.heap.create(&mut env.mem).unwrap();

    // 1. Pre-allocated buffer + output_len for mixed Chinese + ASCII ("仙剑RX").
    let sample = "仙剑RX";
    let mut ucs2_be = Vec::new();
    for unit in sample.encode_utf16() {
        ucs2_be.extend_from_slice(&unit.to_be_bytes());
    }
    ucs2_be.extend_from_slice(&0u16.to_be_bytes());
    let in_ptr: MutPtr<u8> = env.mem.alloc(ucs2_be.len() as u32).cast();
    env.mem
        .bytes_at_mut(in_ptr, ucs2_be.len() as u32)
        .copy_from_slice(&ucs2_be);

    let pre_buf: MutPtr<u8> = env.mem.calloc(32).cast();
    let out_slot = env.mem.alloc_and_write(pre_buf);
    let out_len = env.mem.alloc_and_write(-1i32);
    assert_eq!(
        mr_plat_ex(
            &mut env,
            MR_UCS2GB,
            in_ptr.cast_const(),
            ucs2_be.len() as u32,
            out_slot,
            out_len,
            MutVoidPtr::null(),
        ),
        MrResult::Success as i32
    );
    let expected_gb = encoding::utf8_to_gb_bytes(sample);
    assert_eq!(env.mem.cstr_at(pre_buf), expected_gb.as_ref());
    assert_eq!(
        env.mem.read(out_len),
        expected_gb.len() as i32 + 1,
        "output_len must report GBK byte count including trailing NUL"
    );

    // 2. `*output == NULL` contract: allocates from MrHeap and populates `*output` + `*output_len`.
    let null_slot = env.mem.alloc_and_write(MutPtr::<u8>::null());
    let out_len2 = env.mem.alloc_and_write(-1i32);
    assert_eq!(
        mr_plat_ex(
            &mut env,
            MR_UCS2GB,
            in_ptr.cast_const(),
            ucs2_be.len() as u32,
            null_slot,
            out_len2,
            MutVoidPtr::null(),
        ),
        MrResult::Success as i32
    );
    let allocated_buf = env.mem.read(null_slot);
    assert!(!allocated_buf.is_null(), "*output == NULL must allocate via mr_malloc");
    assert_eq!(env.mem.cstr_at(allocated_buf), expected_gb.as_ref());
    assert_eq!(env.mem.read(out_len2), expected_gb.len() as i32 + 1);

    // 3. Fallback path for > 256 UTF-16 code units.
    let long_text = "中A".repeat(150); // 300 UTF-16 code units (> 256)
    let mut long_be = Vec::new();
    for u in long_text.encode_utf16() {
        long_be.extend_from_slice(&u.to_be_bytes());
    }
    let long_in: MutPtr<u8> = env.mem.alloc(long_be.len() as u32).cast();
    env.mem
        .bytes_at_mut(long_in, long_be.len() as u32)
        .copy_from_slice(&long_be);
    let long_slot = env.mem.alloc_and_write(MutPtr::<u8>::null());
    let long_len = env.mem.alloc_and_write(0i32);
    assert_eq!(
        mr_plat_ex(
            &mut env,
            MR_UCS2GB,
            long_in.cast_const(),
            long_be.len() as u32,
            long_slot,
            long_len,
            MutVoidPtr::null(),
        ),
        MrResult::Success as i32
    );
    let long_out = env.mem.read(long_slot);
    let expected_long = encoding::utf8_to_gb_bytes(&long_text);
    assert_eq!(env.mem.cstr_at(long_out), expected_long.as_ref());
}

#[test]
fn skyengine_media_aci_and_platform_codes_roundtrip() {
    let mut env = environment();

    // Platform codes 1101, 1301, 1302, 1310..1326
    assert_eq!(mr_plat(&mut env, 1101, 0), MrScreenType::Normal as i32);
    assert_eq!(mr_plat(&mut env, 1301, 0), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 1302, 3), MrResult::Success as i32);
    assert_eq!(env.mythroad.media.media_volume, 3);
    for code in [1310, 1312, 1314, 1317, 1318, 1320, 1321, 1322, 1324, 1326] {
        assert_eq!(mr_plat(&mut env, code, 0), MrResult::Success as i32);
    }

    // MR_MEDIA_* buffer load (via 8-byte T_DSM_MEDIA_PLAY struct) + play/pause/resume/stop/close
    let midi_bytes = b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x00\x60";
    let midi_ptr: MutPtr<u8> = env.mem.alloc(midi_bytes.len() as u32).cast();
    env.mem
        .bytes_at_mut(midi_ptr, midi_bytes.len() as u32)
        .copy_from_slice(midi_bytes);
    let req_struct: MutPtr<u32> = env.mem.alloc(8).cast();
    env.mem.write(req_struct + 0, midi_ptr.to_bits());
    env.mem.write(req_struct + 1, midi_bytes.len() as u32);

    assert_eq!(mr_plat(&mut env, 2012, 0), MrResult::Success as i32); // init as Mp3, auto-detected as Midi on play!
    assert_eq!(
        mr_plat_ex(
            &mut env,
            203,
            req_struct.cast::<u8>().cast_const(),
            8,
            MutPtr::null(),
            MutPtr::null(),
            MutVoidPtr::null(),
        ),
        MrResult::Success as i32
    );
    assert_eq!(env.mythroad.media.media_buf, midi_bytes);
    assert_eq!(
        detect_audio_buffer_type(env.mythroad.media.media_type, &env.mythroad.media.media_buf),
        audio::SoundType::Midi
    );
    assert_eq!(mr_plat(&mut env, 204, 1), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 209, 0), 1002); // Playing = 2 (+ 1000)
    assert_eq!(mr_plat(&mut env, 205, 0), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 209, 0), 1003); // Paused = 3 (+ 1000)
    assert_eq!(mr_plat(&mut env, 206, 0), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 209, 0), 1002);
    assert_eq!(mr_plat(&mut env, 208, 0), MrResult::Success as i32);
    assert!(env.mythroad.media.media_buf.is_empty());

    // ACI multi-channel load/play/stop/free (2220..=2225)
    assert_eq!(mr_plat(&mut env, 2220, 0), MrResult::Success as i32);
    let aci_req: MutPtr<u32> = env.mem.alloc(16).cast();
    env.mem.write(aci_req + 0, 2u32); // channel 2
    env.mem.write(aci_req + 1, midi_ptr.to_bits());
    env.mem.write(aci_req + 2, midi_bytes.len() as u32);
    env.mem.write(aci_req + 3, 1u32);
    assert_eq!(
        mr_plat_ex(
            &mut env,
            2222,
            aci_req.cast::<u8>().cast_const(),
            16,
            MutPtr::null(),
            MutPtr::null(),
            MutVoidPtr::null(),
        ),
        MrResult::Success as i32
    );
    assert!(env.mythroad.media.aci_channels[2].is_some());
    assert_eq!(mr_plat(&mut env, 2223, 2), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 2224, 2), MrResult::Success as i32);
    assert_eq!(mr_plat(&mut env, 2225, 2), MrResult::Success as i32);
    assert!(env.mythroad.media.aci_channels[2].is_none());

    // Single-pass mr_info classification
    let dir_name = env.mem.alloc_and_write_cstr(b"entries").cast_const();
    let file_name = env.mem.alloc_and_write_cstr(b"entries/ascii.txt").cast_const();
    let missing = env.mem.alloc_and_write_cstr(b"entries/nope.bin").cast_const();
    assert_eq!(mr_info(&mut env, dir_name), MR_IS_DIR);
    assert_eq!(mr_info(&mut env, file_name), MR_IS_FILE);
    assert_eq!(mr_info(&mut env, missing), MR_IS_INVALID);
}

#[test]
fn c_drive_root_sandbox_supports_mkdir_file_persistence_and_isolates_host_parent() {
    static NEXT_C: AtomicUsize = AtomicUsize::new(0);
    let base = std::env::temp_dir().join(format!(
        "skymrp-c-root-sandbox-{}-{}",
        std::process::id(),
        NEXT_C.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&base);
    let mythroad = base.join("mythroad");
    std::fs::create_dir_all(&mythroad).unwrap();

    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let mrp_path = mythroad.join("rx_mgr.mrp");
    std::fs::write(&mrp_path, &package).unwrap();

    // Seed a host config file outside `mythroad/` to ensure `c:/` never exposes or touches it.
    std::fs::write(base.join("config.json"), b"{\"jit\":true}").unwrap();

    {
        let options = Options::default();
        let window = Window::hosted(Box::new(TestHost), &options);
        let mut env = Environment::with_window(mrp_path.clone(), options, window).unwrap();

        // `.disk/c_root` is NOT created eagerly before the guest writes to `c:/`.
        assert!(!mythroad.join(".disk/c_root").exists());

        // Emulate `RX管理器.mrp` first-run sequence: `dsm_switch_path("C")` -> `mkdir("RX/")`
        // -> `open("RX/syspath.dat", CREATE)` -> `open("c:/RX/reload", CREATE)`.
        switch(&mut env, "C");
        assert_current_path(&mut env, "c:/");

        let host_cfg = env.mem.alloc_and_write_cstr(b"config.json").cast_const();
        assert_eq!(
            mr_info(&mut env, host_cfg),
            MR_IS_INVALID,
            "host files outside mythroad must stay completely hidden from c:/"
        );

        let rx_dir = env.mem.alloc_and_write_cstr(b"RX/").cast_const();
        assert_eq!(libc::posix_io::stat::mkdir(&mut env, rx_dir, 0o777), 0);
        assert!(mythroad.join(".disk/c_root/RX").is_dir());
        assert!(!base.join("RX").exists(), "host parent directory must remain untouched");

        let syspath = env.mem.alloc_and_write_cstr(b"RX/syspath.dat").cast_const();
        let payload = b"c:/mythroad/";
        let payload_ptr = env.mem.alloc_and_write_cstr(payload);
        let fh = mr_open(&mut env, syspath, MR_FILE_RDWR | MR_FILE_CREATE);
        assert!(fh > 0, "creating RX/syspath.dat under c:/ must succeed");
        assert_eq!(
            mr_write(&mut env, fh as u32, payload_ptr.cast_void().cast_const(), payload.len() as u32),
            payload.len() as i32
        );
        assert_eq!(mr_close(&mut env, fh as u32), MrResult::Success as i32);

        let reload = env.mem.alloc_and_write_cstr(b"c:/RX/reload").cast_const();
        let fh_r = mr_open(&mut env, reload, MR_FILE_RDWR | MR_FILE_CREATE);
        assert!(fh_r > 0, "explicit c:/RX/reload must map to the same c:/ sandbox");
        assert_eq!(
            mr_write(&mut env, fh_r as u32, payload_ptr.cast_void().cast_const(), 4),
            4
        );
        assert_eq!(mr_close(&mut env, fh_r as u32), MrResult::Success as i32);

        // `dsm_switch_path("c:/RX/")` + `"Y"` must round-trip `"c:/RX/"`.
        switch(&mut env, "c:/RX/");
        assert_current_path(&mut env, "c:/RX/");

        // Removing `/mythroad` mount must always be denied.
        let mr_mount = env.mem.alloc_and_write_cstr(b"c:/mythroad").cast_const();
        assert_eq!(mr_remove(&mut env, mr_mount), MrResult::Failed as i32);
    }

    // Launch a brand-new `Environment`: `c:/RX/syspath.dat` and `RX/reload` must be immediately
    // visible on cold startup without hitting `ReadonlyParentDir` or fallback rescans!
    {
        let options = Options::default();
        let window = Window::hosted(Box::new(TestHost), &options);
        let mut env2 = Environment::with_window(mrp_path, options, window).unwrap();
        switch(&mut env2, "C");

        let syspath = env2.mem.alloc_and_write_cstr(b"RX/syspath.dat").cast_const();
        let fh = mr_open(&mut env2, syspath, MR_FILE_RDONLY);
        assert!(fh > 0, "persisted RX/syspath.dat must open immediately on 2nd launch");
        let read_buf = env2.mem.alloc(32).cast::<u8>();
        assert_eq!(mr_read(&mut env2, fh as u32, read_buf.cast_void(), 12), 12);
        assert_eq!(env2.mem.bytes_at(read_buf.cast_const(), 12), b"c:/mythroad/");
        assert_eq!(mr_close(&mut env2, fh as u32), MrResult::Success as i32);

        let reload = env2.mem.alloc_and_write_cstr(b"c:/RX/reload").cast_const();
        assert_eq!(mr_get_len(&mut env2, reload), 4);
    }

    let _ = std::fs::remove_dir_all(&base);
}
