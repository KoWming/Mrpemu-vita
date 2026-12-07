//! Self-authored ARM package shared by tests and the panic=abort executable.
#[derive(Clone, Copy)]
pub enum Mode { Exit, NestedStop, Frames }

pub fn package(mode: Mode) -> Vec<u8> {
    let mut words = vec![
        0u32, 0,
        0xe92d4010, 0xe51f4014, 0xe28f0010, 0xe3a01004,
        0xe5943064, 0xe1a0e00f, 0xe12fff13, 0xe8bd8010,
        // callback: save r4/lr, load table, only special-case initial code=0.
        0xe92d4010, 0xe51f4034, 0xe3510000, 0x1a000000,
    ];
    match mode {
        Mode::Exit => {
            // mr_exit (slot 54). A trap after it must never execute.
            words.extend([0xe594c0d8, 0xe1a0e00f, 0xe12fff1c, 0xe7ffdefe]);
        }
        Mode::NestedStop => {
            // mr_stop_ex(0), slot 22, invokes callback recursively with code=1.
            // The nested callback publishes a frame; cancellation must not return.
            words.extend([0xe3a00000, 0xe594c058, 0xe1a0e00f, 0xe12fff1c, 0xe7ffdefe]);
        }
        Mode::Frames => {}
    }
    let normal = words.len();
    words[13] = if matches!(mode, Mode::Frames) { 0xe1a00000 }
        else { 0x1a000000 | ((normal - 15) as u32 & 0x00ffffff) };
    words.extend([
        // mr_draw_bitmap directly: _DispUpEx suppresses frames while paused.
        // r0=screen buffer, r1=x, r2=y, r3=w, [sp]=h (fifth ABI argument).
        0xe594016c, 0xe5900000, 0xe3a01000, 0xe3a02000, 0xe3a03001,
        0xe24dd008, 0xe58d3000, 0xe594c074, 0xe1a0e00f, 0xe12fff1c,
        0xe28dd008, 0xe3a00000, 0xe8bd8010,
    ]);
    // For NestedStop the host requests stop on its third frame, while reentrant.
    let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let name = b"cfunction.ext\0";
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes());
    data.resize(240, 0);
    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
    data.extend_from_slice(name);
    data.extend_from_slice(&(code.len() as u32).to_le_bytes());
    data.extend_from_slice(&code);
    let len = data.len() as u32;
    data[8..12].copy_from_slice(&len.to_le_bytes());
    data
}
