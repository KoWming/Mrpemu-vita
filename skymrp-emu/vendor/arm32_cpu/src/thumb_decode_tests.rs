use super::*;
use crate::{ExampleMem, Mode};
use std::collections::BTreeMap;

#[test]
fn exhaustive_decode_matches_canonical_scan() {
    for code in 0..=u16::MAX {
        let expected = Instruction::decode_reference(code);
        assert_eq!(Instruction::decode_table(code), expected, "LUT {:#06x}", code);
        assert_eq!(Instruction::decode(code), expected, "selected {:#06x}", code);
    }
}

#[test]
fn decode_boundaries_and_ordered_overlaps() {
    use Instruction::*;
    let cases = [
        (0x0000, Shifted), (0x17ff, Shifted),
        (0x1800, AddSub), (0x1fff, AddSub), (0x2000, ImmOp),
        (0x3fff, ImmOp), (0x4000, AluOp), (0x43ff, AluOp),
        (0x4400, HiRegBx), (0x47ff, HiRegBx), (0x4800, PcLoad),
        (0x4fff, PcLoad), (0x5000, SingleXferR), (0x51ff, SingleXferR),
        (0x5200, HwSgnXfer), (0x53ff, HwSgnXfer), (0x5400, SingleXferR),
        (0x5fff, HwSgnXfer), (0x6000, SingleXferI), (0x7fff, SingleXferI),
        (0x8000, HwXferI), (0x8fff, HwXferI), (0x9000, SpXfer),
        (0x9fff, SpXfer), (0xa000, LoadAddr), (0xafff, LoadAddr),
        (0xb000, SpAdd), (0xb0ff, SpAdd), (0xb100, Undefined),
        (0xb3ff, Undefined), (0xb400, PushPop), (0xb5ff, PushPop),
        (0xb600, Undefined), (0xbbff, Undefined), (0xbc00, PushPop),
        (0xbdff, PushPop), (0xbe00, Undefined), (0xbeff, Undefined),
        (0xbf00, Nop), (0xbf01, Undefined), (0xbfff, Undefined),
        (0xc000, BlockXfer), (0xcfff, BlockXfer), (0xd000, CondBranch),
        (0xdeff, CondBranch), (0xdf00, SoftwareInt), (0xdfff, SoftwareInt),
        (0xe000, Branch), (0xe7ff, Branch), (0xe800, Undefined),
        (0xefff, Undefined), (0xf000, LongBranch), (0xffff, LongBranch),
    ];
    for (code, expected) in cases.iter().copied() {
        assert_eq!(Instruction::decode_reference(code), expected, "scan {:#06x}", code);
        assert_eq!(Instruction::decode_table(code), expected, "LUT {:#06x}", code);
    }
    assert_eq!(INST_DECODE_TABLE[0xbf], Undefined);
    for low in 1..=255 {
        assert_eq!(Instruction::decode(0xbf00 | low), Undefined);
    }
    for low in 0..=255 {
        assert_eq!(Instruction::decode(0xdf00 | low), SoftwareInt);
    }
}

// Sparse wrapping-address memory lets every encoding execute, including large
// effective addresses. Compare both final writes and exact read/write order,
// widths, addresses and values, not just the visible integer registers.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
struct TraceMemory {
    bytes: BTreeMap<u32, u8>,
    accesses: Vec<(bool, u8, u32, u32)>,
}

impl TraceMemory {
    fn read(&mut self, addr: u32, width: u8) -> u32 {
        let mut value = 0;
        for offset in 0..width {
            let at = addr.wrapping_add(offset as u32);
            let byte = self.bytes.get(&at).copied().unwrap_or(at.rotate_right(3) as u8);
            value |= (byte as u32) << (offset * 8);
        }
        self.accesses.push((false, width, addr, value));
        value
    }

    fn write(&mut self, addr: u32, width: u8, value: u32) {
        for offset in 0..width {
            self.bytes.insert(addr.wrapping_add(offset as u32), (value >> (offset * 8)) as u8);
        }
        self.accesses.push((true, width, addr, value));
    }
}

impl Memory for TraceMemory {
    fn r8(&mut self, addr: u32) -> u8 {
        self.read(addr, 1) as u8
    }
    fn r16(&mut self, addr: u32) -> u16 {
        self.read(addr, 2) as u16
    }
    fn r32(&mut self, addr: u32) -> u32 {
        self.read(addr, 4)
    }
    fn w8(&mut self, addr: u32, val: u8) {
        self.write(addr, 1, val as u32);
    }
    fn w16(&mut self, addr: u32, val: u16) {
        self.write(addr, 2, val as u32);
    }
    fn w32(&mut self, addr: u32, val: u32) {
        self.write(addr, 4, val);
    }
}

#[test]
fn exhaustive_one_step_matches_canonical_scan() {
    for flags in [0, 0xf000_0000].iter().copied() {
        let mut initial = Cpu::new();
        initial.reg_set(Mode::User, reg::CPSR, flags | 0x30);
        for r in 0..15 {
            let value = if flags == 0 {
                0
            } else {
                0x8000_0001u32.wrapping_mul(r as u32 + 1)
            };
            initial.reg_set(Mode::User, r, value);
        }
        initial.reg_set(Mode::User, reg::PC, 0x100);
        initial.enable_class_sampling(true);
        for code in 0..=u16::MAX {
            let mut table_cpu = initial;
            let mut scan_cpu = initial;
            let mut table_mem = TraceMemory::default();
            table_mem.w16(0x100, code);
            // Exercise BL and BLX suffixes in the two state passes.
            table_mem.w16(0x102, if flags == 0 { 0xf801 } else { 0xe802 });
            table_mem.accesses.clear();
            let mut scan_mem = table_mem.clone();
            let table_ok = table_cpu.execute_thumb_with_decoder(&mut table_mem, Instruction::decode_table);
            let scan_ok = scan_cpu.execute_thumb_with_decoder(&mut scan_mem, Instruction::decode_reference);
            assert_eq!(table_ok, scan_ok, "continue {:#06x}, flags {:#x}", code, flags);
            assert_eq!(table_cpu, scan_cpu, "CPU {:#06x}, flags {:#x}", code, flags);
            assert_eq!(table_mem, scan_mem, "memory {:#06x}, flags {:#x}", code, flags);

            let mut direct_cpu = initial;
            let mut direct_mem = TraceMemory::default();
            direct_mem.w16(0x100, code);
            direct_mem.w16(0x102, if flags == 0 { 0xf801 } else { 0xe802 });
            direct_mem.accesses.clear();
            let direct_ok = direct_cpu.execute_thumb(&mut direct_mem);
            assert_eq!(direct_ok, scan_ok, "direct continue {:#06x}, flags {:#x}", code, flags);
            assert_eq!(direct_cpu, scan_cpu, "direct CPU {:#06x}, flags {:#x}", code, flags);
            assert_eq!(direct_mem, scan_mem, "direct memory {:#06x}, flags {:#x}", code, flags);
        }
    }
}

// Unlike execute_thumb(), this must call the direct executor even when the
// thumb-decode-reference feature selects the canonical path for production.
// Each encoding sees independent N/Z/C/V/Q combinations and operand sets that
// include zero, signed-overflow boundaries and register shifts around 32/256.
#[test]
fn exhaustive_direct_execution_matches_reference_with_operand_and_flag_edges() {
    let operands = [
        0, 1, 31, 32, 33, 255, 256, 0x7fff_ffff,
        0x8000_0000, 0xffff_ffff, 0x4000_0000, 0x8000_0001,
        0x0001_0203, 0x0200_0000, 0x0000_0103,
    ];
    for flag_bits in 0..32u32 {
        let flags = flag_bits << 27; // N/Z/C/V/Q, including preservation of Q.
        for rotation in [0usize, 7].iter().copied() {
            let mut initial = Cpu::new();
            initial.reg_set(Mode::User, reg::CPSR, flags | 0x30);
            for r in 0..15 {
                initial.reg_set(Mode::User, r, operands[(r as usize + rotation) % operands.len()]);
            }
            initial.reg_set(Mode::User, reg::PC, 0x100);
            initial.enable_class_sampling(true);
            for code in 0..=u16::MAX {
                let mut direct_cpu = initial;
                let mut reference_cpu = initial;
                let mut direct_mem = TraceMemory::default();
                direct_mem.w16(0x100, code);
                direct_mem.w16(0x102, if rotation == 0 { 0xf801 } else { 0xe802 });
                direct_mem.accesses.clear();
                let mut reference_mem = direct_mem.clone();
                let direct_ok = direct_cpu.execute_thumb_direct(&mut direct_mem);
                let reference_ok = reference_cpu.execute_thumb_with_decoder(
                    &mut reference_mem, Instruction::decode_reference,
                );
                assert_eq!(direct_ok, reference_ok,
                    "direct continue {:#06x}, NZCVQ {:#x}, rotation {}", code, flags, rotation);
                // Cpu equality includes the full banked register file, CPSR/SPSR,
                // pending SVC state and instruction-class counters.
                assert_eq!(direct_cpu, reference_cpu,
                    "direct CPU {:#06x}, NZCVQ {:#x}, rotation {}", code, flags, rotation);
                assert_eq!(direct_mem, reference_mem,
                    "direct memory {:#06x}, NZCVQ {:#x}, rotation {}", code, flags, rotation);
            }
        }
    }
}

fn single_instruction(code: u16, flags: u32) -> (Cpu, ExampleMem) {
    let mut cpu = Cpu::new();
    cpu.reg_set(Mode::User, reg::CPSR, flags | 0x30);
    cpu.reg_set(Mode::User, reg::PC, 0x100);
    let mut memory = ExampleMem::new();
    memory.w16(0x100, code);
    (cpu, memory)
}

#[test]
fn arithmetic_and_shift_flags() {
    // ADD/SUB overlap the broad Shifted mask. Check carry, overflow, zero,
    // negative, borrow, and preservation of C/V by MOV and LSL #0.
    let cases = [
        (0x1840, u32::MAX, 1, 0, 0, 0x6000_0000), // ADDS r0,r0,r1
        (0x1840, 0x7fff_ffff, 1, 0, 0x8000_0000, 0x9000_0000),
        (0x1a40, 0, 1, 0, u32::MAX, 0x8000_0000), // SUBS r0,r0,r1
        (0x1a40, 1, 1, 0, 0, 0x6000_0000),
        (0x2000, 123, 0, 0x3000_0000, 0, 0x7000_0000), // MOVS r0,#0
        (0x0008, 0, 0x8000_0000, 0x3000_0000, 0x8000_0000, 0xb000_0000), // LSLS r0,r1,#0
    ];
    for (code, r0, r1, flags, result, expected_flags) in cases.iter().copied() {
        let (mut cpu, mut memory) = single_instruction(code, flags);
        cpu.reg_set(Mode::User, 0, r0);
        cpu.reg_set(Mode::User, 1, r1);
        assert!(cpu.step(&mut memory));
        assert_eq!(cpu.reg_get(Mode::User, 0), result, "result {:#06x}", code);
        assert_eq!(cpu.reg_get(Mode::User, reg::CPSR), expected_flags | 0x30, "flags {:#06x}", code);
        assert_eq!(cpu.reg_get(Mode::User, reg::PC), 0x102);
    }
}

#[test]
fn branches_preserve_flags_and_exchange_state() {
    let cases = [
        (0xd001, 0x4000_0000, 0x106), // BEQ taken
        (0xd001, 0, 0x102),           // BEQ not taken
        (0xd0fe, 0x4000_0000, 0x100), // BEQ negative offset
        (0xde01, 0, 0x106),           // Existing AL conditional encoding
        (0xe001, 0xa000_0000, 0x106), // B positive offset
        (0xe7fe, 0xa000_0000, 0x100), // B negative offset
    ];
    for (code, flags, pc) in cases.iter().copied() {
        let (mut cpu, mut memory) = single_instruction(code, flags);
        assert!(cpu.step(&mut memory));
        assert_eq!(cpu.reg_get(Mode::User, reg::PC), pc, "{:#06x}", code);
        assert_eq!(cpu.reg_get(Mode::User, reg::CPSR), flags | 0x30);
    }
    for target in [0x203, 0x202].iter().copied() {
        let (mut cpu, mut memory) = single_instruction(0x4708, 0xa000_0000); // BX r1
        cpu.reg_set(Mode::User, 1, target);
        assert!(cpu.step(&mut memory));
        let thumb = target & 1 != 0;
        assert_eq!(cpu.reg_get(Mode::User, reg::PC), if thumb { 0x202 } else { 0x200 });
        assert_eq!(cpu.thumb_mode(), thumb);
        assert_eq!(cpu.reg_get(Mode::User, reg::CPSR), 0xa000_0010 | if thumb { 0x20 } else { 0 });
    }
}

#[test]
fn svc_takes_exception_for_every_immediate() {
    for immediate in 0..=255 {
        let (mut cpu, mut memory) = single_instruction(0xdf00 | immediate, 0xb000_0000);
        cpu.reg_set(Mode::User, reg::LR, 0x1234);
        assert!(cpu.step(&mut memory));
        assert_eq!(cpu.mode(), Mode::Supervisor);
        assert_eq!(cpu.reg_get(Mode::User, reg::PC), 0x08);
        assert_eq!(cpu.reg_get(Mode::Supervisor, reg::LR), 0x102);
        assert_eq!(cpu.reg_get(Mode::Supervisor, reg::SPSR), 0xb000_0030);
        assert_eq!(cpu.reg_get(Mode::User, reg::CPSR), 0xb000_0093);
        assert_eq!(cpu.reg_get(Mode::User, reg::LR), 0x1234);
        assert!(!cpu.thumb_mode());
    }
}

#[test]
fn only_exact_nop_avoids_undefined_exception() {
    for low in 0..=255 {
        let (mut cpu, mut memory) = single_instruction(0xbf00 | low, 0xf000_0000);
        let before = cpu;
        if low == 0 {
            assert!(cpu.step(&mut memory));
            let mut expected = before;
            expected.reg_set(Mode::User, reg::PC, 0x102);
            assert_eq!(cpu, expected);
        } else {
            assert!(!cpu.step(&mut memory));
            assert_eq!(cpu.mode(), Mode::Undefined);
            assert_eq!(cpu.reg_get(Mode::User, reg::PC), 0x04);
            assert_eq!(cpu.reg_get(Mode::Undefined, reg::LR), 0x102);
            assert_eq!(cpu.reg_get(Mode::Undefined, reg::SPSR), 0xf000_0030);
        }
    }
}
