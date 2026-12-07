//! Test-only ARMv7 single transfers. Do not execute native memory instructions
//! through arm32_cpu's ARMv5 AlignmentWrapper: that would silently apply the
//! guest's align/rotate semantics to host Cortex-A9 code and hide codegen bugs.
use arm32_cpu::{reg, Cpu, Memory, Mode};

pub(super) fn transfer(cpu: &mut Cpu, mem: &mut impl Memory, word: u32, pc: u32) -> bool {
    let form = (word >> 25) & 7;
    let extra = (word & 0x0e00_0090) == 0x0000_0090;
    let half = extra && (word & 0x60) != 0;
    if form != 2 && form != 3 && !half { return false; }
    // Native emitter never uses LDRD/STRD; leave unsupported extras to decoder.
    if half && word & (1 << 20) == 0 && word & (1 << 6) != 0 { return false; }
    if form == 3 && word & (1 << 4) != 0 { return false; }
    let cpsr = cpu.reg_get(Mode::User, reg::CPSR);
    let n = cpsr >> 31 != 0;
    let z = cpsr & (1 << 30) != 0;
    let c = cpsr & (1 << 29) != 0;
    let v = cpsr & (1 << 28) != 0;
    let passed = match word >> 28 {
        0 => z, 1 => !z, 2 => c, 3 => !c, 4 => n, 5 => !n,
        6 => v, 7 => !v, 8 => c && !z, 9 => !c || z,
        10 => n == v, 11 => n != v, 12 => !z && n == v,
        13 => z || n != v, 14 => true, _ => false,
    };
    if passed {
        let rn = ((word >> 16) & 15) as u8;
        let rd = ((word >> 12) & 15) as u8;
        assert_ne!(rd, reg::PC, "native memory destination must not be pc");
        let read = |r| if r == reg::PC { pc.wrapping_add(8) } else { cpu.reg_get(Mode::User, r) };
        let base = read(rn);
        let off = if half {
            if word & (1 << 22) != 0 { ((word >> 4) & 0xf0) | (word & 15) }
            else { read((word & 15) as u8) }
        } else if form == 2 { word & 0xfff } else {
            let val = read((word & 15) as u8);
            let shift = (word >> 7) & 31;
            match (word >> 5) & 3 {
                0 => val << shift,
                1 => if shift == 0 { 0 } else { val >> shift },
                2 => if shift == 0 { ((val as i32) >> 31) as u32 } else { ((val as i32) >> shift) as u32 },
                _ => if shift == 0 { ((c as u32) << 31) | (val >> 1) } else { val.rotate_right(shift) },
            }
        };
        let post = if word & (1 << 23) != 0 { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let pre = word & (1 << 24) != 0;
        let ea = if pre { post } else { base };
        let load = word & (1 << 20) != 0;
        if half {
            match ((word >> 5) & 3, load) {
                (1, true) => { let val = mem.r16(ea) as u32; cpu.reg_set(Mode::User, rd, val); }
                (1, false) => mem.w16(ea, read(rd) as u16),
                (2, true) => { let val = mem.r8(ea) as i8 as u32; cpu.reg_set(Mode::User, rd, val); }
                (3, true) => { let val = mem.r16(ea) as i16 as u32; cpu.reg_set(Mode::User, rd, val); }
                _ => unreachable!(),
            }
        } else if load {
            let val = if word & (1 << 22) != 0 { mem.r8(ea) as u32 } else { mem.r32(ea) };
            cpu.reg_set(Mode::User, rd, val);
        } else if word & (1 << 22) != 0 { mem.w8(ea, read(rd) as u8); }
        else { mem.w32(ea, read(rd)); }
        if !pre || word & (1 << 21) != 0 { cpu.reg_set(Mode::User, rn, post); }
    }
    cpu.reg_set(Mode::User, reg::PC, pc.wrapping_add(4));
    true
}
