use super::*;
use crate::alignment::AlignmentWrapper;
use std::collections::BTreeMap;

fn bucket_word(index: usize) -> u32 {
    (((index as u32) & 0xff0) << 16) | (((index as u32) & 0xf) << 4)
}

#[test]
fn table_is_compact_and_has_expected_ambiguities() {
    assert_eq!(std::mem::size_of_val(&INST_DECODE_TABLE), 4096);
    assert_eq!(INST_DECODE_TABLE.iter().filter(|entry| entry.is_some()).count(), 4028);
    assert_eq!(INST_DECODE_TABLE.iter().filter(|entry| entry.is_none()).count(), 68);
    for typ in INST_MATCH_ORDER.iter() {
        let (mask, test) = typ.pattern();
        assert_eq!(mask & 0xf000_0000, 0, "condition mask {:?}", typ);
        assert_eq!(test & !mask, 0, "invalid pattern {:?}", typ);
    }
}

#[test]
fn all_equivalence_representatives_and_conditions_match_scan() {
    for index in 0..4096 {
        let base = bucket_word(index);
        let mut missing = 0;
        // Only compatible rules preceding the first unconditional bucket match
        // can affect classification. Enumerate every assignment of their
        // omitted mask bits, not merely a random sample of instruction words.
        for typ in INST_MATCH_ORDER.iter() {
            let (mask, test) = typ.pattern();
            if base & (mask & DECODE_INDEX_MASK) != test & DECODE_INDEX_MASK {
                continue;
            }
            missing |= mask & !DECODE_INDEX_MASK;
            if mask & !DECODE_INDEX_MASK == 0 {
                break;
            }
        }
        let mut assignment = missing;
        loop {
            let code = base | assignment;
            let expected = Instruction::decode_reference(code);
            // Also set every bit ignored by all reachable rules. These bits
            // must not affect either classifier, including register operands.
            let ignored = 0x0fff_ffff & !(DECODE_INDEX_MASK | missing);
            for cond in 0..16 {
                for word in [code, code | ignored].iter().copied() {
                    let word = word | (cond << 28);
                    assert_eq!(Instruction::decode_reference(word), expected, "scan {:#010x}", word);
                    assert_eq!(Instruction::decode_table(word), expected, "table {:#010x}", word);
                    assert_eq!(Instruction::decode(word), expected, "selected {:#010x}", word);
                }
            }
            if assignment == 0 {
                break;
            }
            assignment = assignment.wrapping_sub(1) & missing;
        }
    }
}

#[test]
#[ignore = "268435456 words; explicitly run with --release --ignored"]
fn exhaustive_lower_28_bits_match_scan() {
    for word in 0..0x1000_0000 {
        let expected = Instruction::decode_reference(word);
        assert_eq!(Instruction::decode_table(word), expected, "table {:#010x}", word);
        assert_eq!(Instruction::decode(word), expected, "selected {:#010x}", word);
    }
}

#[test]
fn ordered_overlaps_and_omitted_mask_bits() {
    use Instruction::*;
    let cases = [
        (0x0320_0000, PsrImm), (0x0300_0000, DataProc2),
        (0x0100_0000, PsrReg), (0x0100_0100, DataProc0),
        (0x0000_0090, Multiply), (0x0000_0190, Multiply),
        (0x0080_0090, MulLong), (0x0080_0190, MulLong),
        (0x0100_0080, Smlaxy), (0x0100_f080, Smlaxy),
        (0x0100_00e0, Smlaxy), (0x0110_0080, DataProc0),
        (0x0160_0080, Smulxy), (0x0160_00e0, Smulxy),
        (0x0160_1080, DataProc0), (0x0160_0090, HwSgnXferI),
        (0x012f_ff10, BranchEx), (0x012f_ff30, BranchEx),
        (0x012e_ff10, DataProc1), (0x012f_fe10, DataProc1),
        (0x012f_ff50, DataProc1),
        (0x016f_0f10, Clz), (0x016f_ff10, Clz),
        (0x016e_0f10, DataProc1), (0x016f_0e10, DataProc1),
        (0x0100_0090, Swap), (0x0100_0190, Undefined),
        (0x0100_00b0, HwSgnXferR), (0x0100_01b0, Undefined),
        (0x0140_00b0, HwSgnXferI), (0x0140_01b0, HwSgnXferI),
        (0x0600_0000, SingleXferR), (0x0600_0010, Undefined),
        (0x0e00_0010, CoprocReg), (0x0e00_0000, Undefined),
        (0x0c00_0000, Undefined), (0x0f00_0000, SoftwareInt),
    ];
    for (code, expected) in cases.iter().copied() {
        for condition in 0..16 {
            let code = code | (condition << 28);
            assert_eq!(Instruction::decode_reference(code), expected, "scan {:#010x}", code);
            assert_eq!(Instruction::decode_table(code), expected, "table {:#010x}", code);
        }
    }
}

// Sparse wrapping memory supports arbitrary effective addresses, with exact
// access ordering, widths and values as well as the final memory contents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    fn r8(&mut self, addr: u32) -> u8 { self.read(addr, 1) as u8 }
    fn r16(&mut self, addr: u32) -> u16 { self.read(addr, 2) as u16 }
    fn r32(&mut self, addr: u32) -> u32 { self.read(addr, 4) }
    fn w8(&mut self, addr: u32, value: u8) { self.write(addr, 1, value as u32); }
    fn w16(&mut self, addr: u32, value: u16) { self.write(addr, 2, value as u32); }
    fn w32(&mut self, addr: u32, value: u32) { self.write(addr, 4, value); }
}

fn initial_cpu(flags: u32, mode: Mode, sampling: bool) -> Cpu {
    let mut cpu = Cpu::new();
    for bank in [Mode::User, Mode::Fiq, Mode::Irq, Mode::Supervisor, Mode::Abort, Mode::Undefined].iter().copied() {
        for r in 0..15 {
            cpu.reg_set(bank, r, 0x8000_0001u32.wrapping_mul(r as u32 + 1));
        }
        if bank != Mode::User {
            cpu.reg_set(bank, reg::SPSR, flags | 0x10);
        }
    }
    cpu.reg_set(mode, 1, 0xffff_8000);
    cpu.reg_set(mode, 2, 0x7fff_ffff);
    cpu.reg_set(mode, 3, 0x7fff_8000);
    cpu.reg_set(mode, 4, 0x8000_8000);
    cpu.reg_set(mode, 6, 0x200);
    cpu.reg_set(mode, reg::PC, 0x100);
    cpu.reg_set(mode, reg::CPSR, flags | mode.bits() as u32);
    // Nonzero preexisting counters catch resetting or unintended increments.
    cpu.class_counts_arm = [7; 32];
    cpu.class_counts_thumb = [11; 32];
    cpu.enable_class_sampling(sampling);
    cpu
}

#[test]
fn representative_execution_matches_scan_full_cpu_and_memory_trace() {
    // Every class, both memory directions/widths, PC paths, register aliases,
    // PSR changes, Q overflow, invalid multiply operands, SVC and undefined.
    let codes = [
        0x012f_ff11, 0x012f_ff31, 0x012f_ff3f,
        0x0a00_0001, 0x0bff_fffe, 0x016f_0f11, 0x016f_ff11,
        0x0091_0002, 0x0091_0312, 0x0291_0001, 0x0251_0001,
        0x01b0_0061, 0x01b0_f00e, 0x01a0_f001,
        0x010f_0000, 0x014f_0000, 0x0128_f001, 0x0168_f001,
        0x0328_f480, 0x0368_f480,
        0x0000_0291, 0x0030_3291, 0x00d0_1293, 0x00b0_1293,
        0x0100_2381, 0x0101_23e1, 0x0100_2484, 0x0100_f381,
        0x0160_0381, 0x0161_03e1, 0x0160_1381, 0x016f_0381,
        0x0586_0004, 0x0596_0004, 0x05c6_0001, 0x05d6_0001,
        0x0496_0004, 0x05b6_f004, 0x0550_f000,
        0x0786_0102, 0x0796_0102, 0x07c6_0002, 0x07d6_0002,
        0x0186_00b1, 0x0196_00b1, 0x0196_00d1, 0x0196_00f1,
        0x01c6_00b2, 0x01d6_00b2, 0x01d6_00d2, 0x01d6_00f2,
        0x01c6_00d0, 0x01c6_00f0, 0x01c6_10d0,
        0x08a6_000f, 0x08b6_000f, 0x08f6_000f, 0x08b6_8001,
        0x0106_0091, 0x0146_0091, 0x0f00_1234,
        0x0e10_0010, 0x0e00_0010, 0x07de_ad10,
    ];
    let mut covered = [false; 21];
    for mode in [Mode::User, Mode::Supervisor].iter().copied() {
        for flags in 0..16 {
            for sampling in [false, true].iter().copied() {
                let initial = initial_cpu((flags << 28) | ((flags & 1) << 27), mode, sampling);
                for code in codes.iter().copied() {
                    covered[Instruction::decode_reference(code) as usize] = true;
                    for condition in 0..16 {
                        let word = code | (condition << 28);
                        let mut table_cpu = initial;
                        let mut scan_cpu = initial;
                        let mut selected_cpu = initial;
                        let mut table_mem = TraceMemory::default();
                        table_mem.w32(0x100, word);
                        table_mem.accesses.clear();
                        let mut scan_mem = table_mem.clone();
                        let mut selected_mem = table_mem.clone();
                        let table_ok = table_cpu.execute_arm_with_decoder(&mut AlignmentWrapper::new(&mut table_mem), Instruction::decode_table);
                        let scan_ok = scan_cpu.execute_arm_with_decoder(&mut AlignmentWrapper::new(&mut scan_mem), Instruction::decode_reference);
                        assert_eq!(table_ok, scan_ok, "continue {:#010x}", word);
                        assert_eq!(table_cpu, scan_cpu, "CPU {:#010x}, flags {}", word, flags);
                        assert_eq!(table_mem, scan_mem, "memory {:#010x}", word);
                        if !table_ok { table_cpu.exception(Exception::Undefined); }
                        if !scan_ok { scan_cpu.exception(Exception::Undefined); }
                        let selected_ok = selected_cpu.step(&mut selected_mem);
                        assert_eq!(selected_ok, scan_ok, "step {:#010x}", word);
                        assert_eq!(table_cpu, scan_cpu, "exception {:#010x}", word);
                        assert_eq!(selected_cpu, scan_cpu, "selected CPU {:#010x}", word);
                        assert_eq!(selected_mem, scan_mem, "selected memory {:#010x}", word);
                    }
                }
            }
        }
    }
    assert!(covered.iter().all(|covered| *covered), "missing classes {:?}", covered);
}

fn condition_passes(condition: u32, flags: u32) -> bool {
    let n = flags & 8 != 0;
    let z = flags & 4 != 0;
    let c = flags & 2 != 0;
    let v = flags & 1 != 0;
    match condition {
        0 => z, 1 => !z, 2 => c, 3 => !c, 4 => n, 5 => !n,
        6 => v, 7 => !v, 8 => c && !z, 9 => !c || z,
        10 => n == v, 11 => n != v, 12 => !z && n == v,
        13 => z || n != v, 14 | 15 => true,
        _ => unreachable!(),
    }
}

#[test]
fn conditions_precede_execution_but_follow_sampling_and_pc_advance() {
    for flags in 0..16 {
        for condition in 0..16 {
            for sampling in [false, true].iter().copied() {
                // MOV, undefined, SMUL/SMLA with invalid PC source, and valid
                // SMUL/SMLA. Failed conditions must suppress invalid encodings;
                // condition F specifically rejects the halfword multiplies.
                for code in [0x01a0_0001, 0x07de_ad10, 0x0160_038f, 0x0100_238f, 0x0160_0381, 0x0100_2381].iter().copied() {
                    let word = code | (condition << 28);
                    let mut cpu = initial_cpu(flags << 28, Mode::User, sampling);
                    let before = cpu;
                    let mut mem = TraceMemory::default();
                    mem.w32(0x100, word);
                    mem.accesses.clear();
                    let ok = cpu.execute_arm(&mut mem);
                    let typ = Instruction::decode_reference(word);
                    let passed = condition_passes(condition, flags);
                    let invalid = typ == Instruction::Undefined
                        || (matches!(typ, Instruction::Smulxy | Instruction::Smlaxy)
                            && (condition == 15 || code & 0xf == 15));
                    assert_eq!(ok, !passed || !invalid, "{:#010x}, flags {}", word, flags);
                    assert_eq!(cpu.reg_get(Mode::User, reg::PC), 0x104);
                    let mut expected_counts = before.class_counts_arm;
                    expected_counts[typ as usize] += sampling as u32;
                    assert_eq!(cpu.class_counts_arm, expected_counts);
                    assert_eq!(cpu.class_counts_thumb, before.class_counts_thumb);
                    assert_eq!(mem.accesses, vec![(false, 4, 0x100, word)]);
                    if !passed || invalid {
                        let mut expected = before;
                        expected.reg_set(Mode::User, reg::PC, 0x104);
                        expected.class_counts_arm = expected_counts;
                        assert_eq!(cpu, expected, "suppressed {:#010x}", word);
                    }
                }
            }
        }
    }
}
