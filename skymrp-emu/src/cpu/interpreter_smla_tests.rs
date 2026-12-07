use super::*;

const BASE: u32 = 0x1000;
const USER: u32 = super::super::Cpu::CPSR_USER_MODE;
const Q: u32 = 1 << 27;

fn smla(rd: u32, rm: u32, rs: u32, rn: u32, x: u32, y: u32) -> u32 {
    0xe100_0080 | rd << 16 | rn << 12 | rs << 8 | y << 6 | x << 5 | rm
}

/// Execute exactly one ARM instruction through the real decode path.
/// `true` = executed, `false` = the Undefined exception was raised.
/// The signed-halfword multiplies are decoded by the vendored arm32_cpu fork,
/// so this is the path production code takes (no pre-decode workaround).
fn step1(cpu: &mut InterpreterCpu, mem: &mut Memory) -> bool {
    cpu.cpu.step(mem)
}

fn setup(words: &[u32]) -> (InterpreterCpu, Memory) {
    let mut mem = Memory::new();
    for (i, word) in words.iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), *word);
    }
    let mut cpu = InterpreterCpu::new();
    cpu.set_cpsr(USER);
    cpu.set_reg(15, BASE);
    (cpu, mem)
}

#[test]
fn vendored_decoder_computes_smlabb_instead_of_a_data_processing_op() {
    // Upstream 0.1.2 treated this encoding as data processing: no product.
    // The fork decodes it as SMLAxy, so 6*7+5 lands in Rd.
    let (_, mut mem) = setup(&[smla(0, 1, 2, 3, 0, 0)]);
    let mut cpu = ArmCpu::new();
    cpu.reg_set(Mode::User, reg::CPSR, USER);
    cpu.reg_set(Mode::User, reg::PC, BASE);
    cpu.reg_set(Mode::User, 0, 999);
    cpu.reg_set(Mode::User, 1, 6);
    cpu.reg_set(Mode::User, 2, 7);
    cpu.reg_set(Mode::User, 3, 5);
    assert!(cpu.step(&mut mem));
    assert_eq!(cpu.reg_get(Mode::User, 0), 47);
}

#[test]
fn smlabb_map_index_writes_each_cell_instead_of_overwriting_width_slot() {
    // Real instruction shape: r6 = row(ip) * width(r6) + column(r3),
    // followed by STRB r4,[r5,r6]. No commercial game data is included.
    let (mut cpu, mut mem) = setup(&[0xe106_368c, 0xe7c5_4006]);
    let map = 0x2000u32;
    for row in 0..4u32 {
        for column in 0..10u32 {
            cpu.set_reg(15, BASE);
            cpu.set_reg(12, row);
            cpu.set_reg(6, 10);
            cpu.set_reg(3, column);
            cpu.set_reg(4, row * 10 + column + 1);
            cpu.set_reg(5, map);
            assert!(matches!(cpu.run(&mut mem, &mut 2), CpuState::Normal));
        }
    }
    for index in 0..40u32 {
        assert_eq!(mem.read::<u8, false>(ConstPtr::from_bits(map + index)), (index + 1) as u8);
    }
}

#[test]
fn smlaxy_selects_all_four_signed_halfwords_and_adds_signed_accumulator() {
    for x in 0..2 {
        for y in 0..2 {
            for addend in [-100i32, 0, 100] {
                let (mut cpu, mut mem) = setup(&[smla(0, 1, 2, 3, x, y)]);
                cpu.set_reg(1, 0xfffd_0007);
                cpu.set_reg(2, 0x000b_fffb);
                cpu.set_reg(3, addend as u32);
                let expected = [7i32, -3][x as usize] * [-5i32, 11][y as usize] + addend;
                let mut ticks = 1;
                assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
                assert_eq!(cpu.reg(0), expected as u32);
                assert_eq!(cpu.reg(15), BASE + 4);
                assert_eq!(ticks, 0);
            }
        }
    }
}

#[test]
fn smlaxy_signed_extremes_set_only_sticky_q_on_overflow() {
    let cases = [
        (i16::MIN, i16::MIN, 0),
        (i16::MIN, i16::MAX, 0),
        (i16::MIN, i16::MIN, i32::MAX),
        (i16::MIN, i16::MAX, i32::MIN),
        (1, 1, i32::MAX),
        (-1, 1, i32::MIN),
        (0, -1, i32::MAX),
        (-1, -1, -1),
    ];
    for (a, b, addend) in cases {
        for initial_q in [0, Q] {
            let (mut cpu, mut mem) = setup(&[smla(0, 1, 2, 3, 0, 0)]);
            cpu.set_reg(1, a as u16 as u32);
            cpu.set_reg(2, b as u16 as u32);
            cpu.set_reg(3, addend as u32);
            let flags = USER | 0xf000_0000 | initial_q;
            cpu.set_cpsr(flags);
            let wide = i64::from(a) * i64::from(b) + i64::from(addend);
            let overflow = wide < i64::from(i32::MIN) || wide > i64::from(i32::MAX);
            assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
            assert_eq!(cpu.reg(0), wide as u32);
            assert_eq!(cpu.cpsr(), flags | if overflow { Q } else { 0 });
        }
    }
}

#[test]
fn smlaxy_all_operand_alias_patterns_read_before_writeback() {
    let (mut cpu, mut mem) = setup(&[0]);
    // Includes Rd==Rn, Rd==Rm/Rs, source/source aliases and all four equal.
    for rd in 0..4 {
        for rm in 0..4 {
            for rs in 0..4 {
                for rn in 0..4 {
                    let values = [0xfffd_0007u32, 0x000b_fffb, 0x8000_7fff, 0xffff_ffff];
                    for (r, value) in values.into_iter().enumerate() { cpu.set_reg(r, value); }
                    mem.write(MutPtr::from_bits(BASE), smla(rd, rm, rs, rn, 1, 0));
                    cpu.set_reg(15, BASE);
                    cpu.set_cpsr(USER);
                    let wide = i64::from((values[rm as usize] >> 16) as i16)
                        * i64::from(values[rs as usize] as i16)
                        + i64::from(values[rn as usize] as i32);
                    assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
                    assert_eq!(cpu.reg(rd as usize), wide as u32);
                    for r in 0..4 {
                        if r != rd { assert_eq!(cpu.reg(r as usize), values[r as usize]); }
                    }
                }
            }
        }
    }
}

#[test]
fn smlaxy_obeys_all_conditions_and_nzcv_combinations() {
    let (mut cpu, mut mem) = setup(&[0]);
    for flags in 0u32..16 {
        let n = flags & 8 != 0;
        let z = flags & 4 != 0;
        let c = flags & 2 != 0;
        let v = flags & 1 != 0;
        let expected = [z, !z, c, !c, n, !n, v, !v, c && !z, !c || z,
            n == v, n != v, !z && n == v, z || n != v, true];
        for (condition, pass) in expected.into_iter().enumerate() {
            let word = (smla(0, 1, 2, 3, 0, 0) & 0x0fff_ffff) | (condition as u32) << 28;
            mem.write(MutPtr::from_bits(BASE), word);
            cpu.set_cpsr(USER | flags << 28);
            cpu.set_reg(15, BASE);
            cpu.set_reg(0, 999);
            cpu.set_reg(1, 1);
            cpu.set_reg(2, 1);
            cpu.set_reg(3, i32::MAX as u32);
            assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
            assert_eq!(cpu.reg(0), if pass { 0x8000_0000 } else { 999 });
            assert_eq!(cpu.cpsr(), USER | flags << 28 | if pass { Q } else { 0 });
            assert_eq!(cpu.reg(15), BASE + 4);
        }
    }
}

#[test]
fn smlaxy_rejects_every_pc_operand_and_reserved_condition() {
    for word in [smla(15, 1, 2, 3, 0, 0), smla(0, 15, 2, 3, 0, 0),
        smla(0, 1, 15, 3, 0, 0), smla(0, 1, 2, 15, 0, 0),
        smla(0, 1, 2, 3, 0, 0) | 0xf000_0000] {
        let (mut cpu, mut mem) = setup(&[word]);
        assert!(!step1(&mut cpu, &mut mem));
        assert_eq!(cpu.cpu.mode(), Mode::Undefined);
        assert_eq!(cpu.cpu.reg_get(Mode::Undefined, reg::PC), 4);
        assert_eq!(cpu.cpu.reg_get(Mode::Undefined, reg::LR), BASE + 4);
    }
}

#[test]
fn smlaxy_failed_condition_skips_pc_validation_and_all_side_effects() {
    let (mut cpu, mut mem) = setup(&[smla(15, 15, 15, 15, 0, 0) & 0x0fff_ffff]);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(15), BASE + 4);
    assert_eq!(cpu.cpsr(), USER);
}

#[test]
fn smlaxy_uses_current_mode_banked_operands_and_destination() {
    let (mut cpu, mut mem) = setup(&[smla(13, 13, 14, 8, 0, 0)]);
    cpu.set_reg(13, 100);
    cpu.set_reg(14, 200);
    cpu.set_cpsr(0x13); // Supervisor bank has distinct r13/r14.
    cpu.cpu.reg_set(Mode::Supervisor, 13, 6);
    cpu.cpu.reg_set(Mode::Supervisor, 14, 7);
    cpu.cpu.reg_set(Mode::Supervisor, 8, 5);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.cpu.reg_get(Mode::Supervisor, 13), 47);
    assert_eq!(cpu.cpu.reg_get(Mode::User, 13), 100);
    assert_eq!(cpu.cpu.reg_get(Mode::User, 14), 200);
    assert_eq!(cpu.cpsr(), 0x13);
}

#[test]
fn smlaxy_does_not_swallow_adjacent_mul_encodings() {
    // SMULxy and SMULW/SMLAL share the top bits; only the halfword forms may
    // be intercepted, and the others must still execute normally.
    let (mut cpu, mut mem) = setup(&[0xe000_0001u32]); // and r0, r0, r1
    cpu.set_reg(0, 0xff);
    cpu.set_reg(1, 0x0f);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(0), 0x0f);
    // MLA r0, r1, r2, r3 still accumulates through the upstream Multiply arm.
    mem.write(MutPtr::from_bits(BASE), 0xe020_3291u32);
    cpu.set_reg(15, BASE);
    cpu.set_reg(1, 6);
    cpu.set_reg(2, 7);
    cpu.set_reg(3, 5);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(0), 47);
}

#[test]
fn smlaxy_fetch_matches_rotated_unaligned_arm_fetch() {
    let (mut cpu, mut mem) = setup(&[0]);
    for offset in 0..4 {
        mem.write(MutPtr::from_bits(BASE), smla(0, 1, 2, 3, 0, 0).rotate_left(offset * 8));
        cpu.set_reg(15, BASE + offset);
        cpu.set_reg(1, 6);
        cpu.set_reg(2, 7);
        cpu.set_reg(3, 5);
        assert!(step1(&mut cpu, &mut mem));
        assert_eq!(cpu.reg(0), 47);
        assert_eq!(cpu.reg(15), BASE + offset + 4);
    }
}

#[test]
fn smlaxy_zero_budget_and_svc_resume_preserve_sticky_q() {
    let (mut cpu, mut mem) = setup(&[smla(0, 1, 2, 3, 0, 0), smla(0, 1, 2, 1, 0, 0), 0xef00_0077]);
    cpu.set_reg(1, 1);
    cpu.set_reg(2, 1);
    cpu.set_reg(3, i32::MAX as u32);
    assert!(matches!(cpu.run(&mut mem, &mut 0), CpuState::Normal));
    assert_eq!(cpu.reg(15), BASE);
    assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
    assert_eq!(cpu.reg(0), 0x8000_0000);
    assert_eq!(cpu.cpsr(), USER | Q);
    assert_eq!(cpu.reg(15), BASE + 4);
    let mut ticks = 2;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x77)));
    assert_eq!(ticks, 0);
    assert_eq!(cpu.reg(0), 2);
    assert_eq!(cpu.cpsr(), USER | Q);
    assert_eq!(cpu.reg(15), BASE + 12);
}
