use super::*;

const BASE: u32 = 0x1000;
const USER: u32 = super::super::Cpu::CPSR_USER_MODE;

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

fn smul(rd: u32, rm: u32, rs: u32, x: u32, y: u32) -> u32 {
    0xe160_0080 | rd << 16 | rs << 8 | y << 6 | x << 5 | rm
}

#[test]
fn vendored_decoder_writes_back_smulbb_instead_of_reading_memory() {
    // Regression guard for the vendored fork: upstream 0.1.2 decoded this as a
    // single data transfer, which touched guest memory and never wrote Rd.
    let (_, mut mem) = setup(&[0xe160_0c83]);
    let mut cpu = ArmCpu::new();
    cpu.reg_set(Mode::User, reg::CPSR, USER);
    cpu.reg_set(Mode::User, reg::PC, BASE);
    cpu.reg_set(Mode::User, 0, 0x1234);
    cpu.reg_set(Mode::User, 3, 14);
    cpu.reg_set(Mode::User, 12, 16);
    assert!(cpu.step(&mut mem));
    // SMULBB r0, r3, r12 => 14 * 16, and no data memory access happened.
    assert_eq!(cpu.reg_get(Mode::User, 0), 224);
}

#[test]
fn smulxy_selects_all_four_signed_halfword_pairs() {
    for x in 0..2 {
        for y in 0..2 {
            let (mut cpu, mut mem) = setup(&[smul(0, 1, 2, x, y)]);
            cpu.set_reg(1, 0xfffd_0007); // bottom=7, top=-3
            cpu.set_reg(2, 0x000b_fffb); // bottom=-5, top=11
            let mut ticks = 1;
            assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
            let expected = [7i32, -3][x as usize] * [-5i32, 11][y as usize];
            assert_eq!(cpu.reg(0), expected as u32);
            assert_eq!(cpu.reg(15), BASE + 4);
            assert_eq!(ticks, 0);
        }
    }
}

#[test]
fn smulxy_handles_signed_extremes_and_preserves_all_flags() {
    for (a, b) in [(i16::MIN, i16::MIN), (i16::MIN, i16::MAX), (0, -1), (-1, -1)] {
        let (mut cpu, mut mem) = setup(&[smul(0, 1, 2, 0, 0)]);
        cpu.set_reg(1, a as u16 as u32);
        cpu.set_reg(2, b as u16 as u32);
        let flags = 0xf800_0000 | USER; // includes sticky Q
        cpu.set_cpsr(flags);
        assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
        assert_eq!(cpu.reg(0), (i32::from(a) * i32::from(b)) as u32);
        assert_eq!(cpu.cpsr(), flags);
    }
}

#[test]
fn smulxy_allows_destination_to_overlap_either_source() {
    for rd in [1, 2] {
        let (mut cpu, mut mem) = setup(&[smul(rd, 1, 2, 0, 0)]);
        cpu.set_reg(1, 13);
        cpu.set_reg(2, (-9i32) as u32);
        assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
        assert_eq!(cpu.reg(rd as usize), (-117i32) as u32);
    }
}

#[test]
fn smulxy_obeys_every_condition_and_flag_combination() {
    let (mut cpu, mut mem) = setup(&[0]);
    for flags in 0u32..16 {
        let n = flags & 8 != 0;
        let z = flags & 4 != 0;
        let c = flags & 2 != 0;
        let v = flags & 1 != 0;
        let expected = [z, !z, c, !c, n, !n, v, !v, c && !z, !c || z,
            n == v, n != v, !z && n == v, z || n != v, true];
        for (condition, pass) in expected.into_iter().enumerate() {
            let word = (smul(0, 1, 2, 0, 0) & 0x0fff_ffff) | (condition as u32) << 28;
            mem.write(MutPtr::from_bits(BASE), word);
            cpu.set_cpsr(USER | flags << 28);
            cpu.set_reg(15, BASE);
            cpu.set_reg(0, 999);
            cpu.set_reg(1, 6);
            cpu.set_reg(2, 7);
            assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
            assert_eq!(cpu.reg(0), if pass { 42 } else { 999 });
            assert_eq!(cpu.cpsr(), USER | flags << 28);
            assert_eq!(cpu.reg(15), BASE + 4);
        }
    }
}

#[test]
fn smulxy_rejects_pc_operands_and_reserved_condition() {
    for word in [smul(15, 1, 2, 0, 0), smul(0, 15, 2, 0, 0),
        smul(0, 1, 15, 0, 0), smul(0, 1, 2, 0, 0) | 0xf000_0000] {
        let (mut cpu, mut mem) = setup(&[word]);
        assert!(!step1(&mut cpu, &mut mem));
        assert_eq!(cpu.cpu.mode(), Mode::Undefined);
        assert_eq!(cpu.cpu.reg_get(Mode::Undefined, reg::PC), 4);
        assert_eq!(cpu.cpu.reg_get(Mode::Undefined, reg::LR), BASE + 4);
    }
}

#[test]
fn smulxy_failed_condition_skips_unpredictable_operands() {
    let (mut cpu, mut mem) = setup(&[smul(15, 15, 15, 0, 0) & 0x0fff_ffff]); // EQ with Z clear
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(15), BASE + 4);
    assert_eq!(cpu.cpsr(), USER);
}

#[test]
fn smulxy_does_not_swallow_unrelated_arm_encodings() {
    // Data processing, large multiply, and an SVC must keep their own
    // semantics now that the multiply is decoded inside the CPU.
    let (mut cpu, mut mem) = setup(&[0xe3a0_002au32]);
    cpu.set_reg(0, 0);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(0), 42, "MOV must still execute");
    mem.write(MutPtr::from_bits(BASE), 0xe000_0001u32); // and r0, r0, r1
    cpu.set_reg(0, 0xff);
    cpu.set_reg(1, 0x0f);
    cpu.set_reg(15, BASE);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(0), 0x0f, "AND must still execute");
    // 0xe160_0c83 is SMULBT, the encoding that used to be a guest load.
    mem.write(MutPtr::from_bits(BASE), 0xe160_0c83u32);
    cpu.set_reg(15, BASE);
    cpu.set_reg(0, 0);
    cpu.set_reg(12, 4);
    cpu.set_reg(3, 5);
    assert!(step1(&mut cpu, &mut mem));
    assert_eq!(cpu.reg(0), 20);
}

#[test]
fn smulbb_chain_computes_cell_density_independent_of_old_destination() {
    // Signed halfword product followed by floor(product * 40 / 256).
    let words = [0xe160_0c83, 0xe080_2100, 0xe1a0_2182, 0xe1a0_2422, 0xef00_0042];
    let (mut cpu, mut mem) = setup(&words);
    for old_r0 in [0, 0x1234, u32::MAX] {
        cpu.set_reg(15, BASE);
        cpu.set_reg(0, old_r0);
        cpu.set_reg(3, 14);
        cpu.set_reg(12, 16);
        let mut ticks = 10;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(cpu.reg(0), 224);
        assert_eq!(cpu.reg(2), 35);
        assert_eq!(ticks, 5);
        assert_eq!(cpu.reg(15), BASE + 20);
    }
}

#[test]
fn smulxy_fetch_matches_upstream_unaligned_rotation() {
    let (mut cpu, mut mem) = setup(&[0]);
    for offset in 0..4 {
        mem.write(MutPtr::from_bits(BASE), smul(0, 1, 2, 0, 0).rotate_left(offset * 8));
        cpu.set_reg(15, BASE + offset);
        cpu.set_reg(1, 6);
        cpu.set_reg(2, 7);
        assert!(step1(&mut cpu, &mut mem));
        assert_eq!(cpu.reg(0), 42);
        assert_eq!(cpu.reg(15), BASE + offset + 4);
    }
}

#[test]
fn smulxy_respects_zero_budget_and_resumes_before_svc() {
    let (mut cpu, mut mem) = setup(&[smul(0, 1, 2, 0, 0), 0xef00_0077]);
    cpu.set_reg(1, 6);
    cpu.set_reg(2, 7);
    assert!(matches!(cpu.run(&mut mem, &mut 0), CpuState::Normal));
    assert_eq!(cpu.reg(15), BASE);
    assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Normal));
    assert_eq!(cpu.reg(0), 42);
    assert_eq!(cpu.reg(15), BASE + 4);
    assert!(matches!(cpu.run(&mut mem, &mut 1), CpuState::Svc(0x77)));
    assert_eq!(cpu.reg(15), BASE + 8);
}
