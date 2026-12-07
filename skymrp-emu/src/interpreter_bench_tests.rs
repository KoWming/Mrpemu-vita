//! Host throughput bench for the embedded interpreter path.
//!
//! Ignored by default: it reports timings, which are machine- and
//! load-dependent. Run explicitly with release optimisation:
//!
//! ```text
//! cargo test --release --manifest-path skymrp-emu/Cargo.toml \
//!   --no-default-features --features embedded \
//!   -- --ignored --nocapture interpreter_throughput
//! ```
//!
//! These numbers are host MIPS, not Vita MIPS, and are not a device
//! performance claim. They exist to compare interpreter changes under an
//! identical instruction stream.
use crate::cpu::{Cpu, CpuBackend, CpuState};
use crate::mem::{ConstPtr, Memory, MutPtr};
use std::time::Instant;

const BUDGET: u64 = 20_000_000;
const CODE: u32 = 0x1000;
const SCRATCH: u32 = 0x2000;

/// ARM loop: load/add/store + ALU + conditional move + branch (7 instructions).
const ARM_MIXED: [u32; 7] = [
    0xe590_1000, // ldr   r1, [r0]
    0xe281_1001, // add   r1, r1, #1
    0xe580_1000, // str   r1, [r0]
    0xe351_0064, // cmp   r1, #100
    0x11a0_2001, // movne r2, r1
    0xe083_3001, // add   r3, r3, r1
    0xeaff_fff8, // b     CODE
];

/// ARM ALU-heavy loop: no data loads/stores, but still includes fetch,
/// register access, flags, decode, dispatch and interpreter-loop overhead.
const ARM_ALU: [u32; 7] = [
    0xe281_1001, // add   r1, r1, #1
    0xe003_3001, // and   r3, r3, r1
    0xe183_4002, // orr   r4, r3, r2
    0xe153_0002, // cmp   r3, r2
    0x01a0_5001, // moveq r5, r1
    0xe1a0_7003, // mov   r7, r3
    0xeaff_fff8, // b     CODE
];

/// ARM memory loop: load/add/store pairs, isolating the data path.
const ARM_MEM: [u32; 7] = [
    0xe590_1000, // ldr  r1, [r0]
    0xe281_1001, // add  r1, r1, #1
    0xe580_1000, // str  r1, [r0]
    0xe590_2004, // ldr  r2, [r0, #4]
    0xe282_2002, // add  r2, r2, #2
    0xe580_2004, // str  r2, [r0, #4]
    0xeaff_fff8, // b    CODE
];

/// The same shape using 16-bit Thumb encodings (7 instructions).
const THUMB_MIXED: [u16; 7] = [
    0x6801, // ldr  r1, [r0]
    0x3101, // add  r1, #1
    0x6001, // str  r1, [r0]
    0x2964, // cmp  r1, #100
    0x460a, // mov  r2, r1
    0x185b, // add  r3, r3, r1
    0xe7f8, // b    CODE  (PC+4, -8*2 => CODE)
];

fn cpu_at(pc: u32, cpsr: u32, mem: &mut Memory) -> Cpu {
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    cpu.set_cpsr(cpsr);
    cpu.set_reg(Cpu::PC, pc);
    cpu.set_reg(0, SCRATCH);
    cpu.set_reg(1, 0);
    cpu.set_reg(2, 0);
    cpu.set_reg(3, 0);
    mem.write(MutPtr::from_bits(SCRATCH), 0u32);
    cpu
}

/// How many times the incrementing instruction runs when `budget` instructions
/// are executed from the start of a seven-instruction loop.
fn increments(budget: u64, index: u64) -> u32 {
    if budget <= index { 0 } else { (((budget - 1 - index) / 7) + 1) as u32 }
}

/// A benchmark that silently runs the wrong instructions measures nothing, so
/// the timed loop is checked against the state its instruction stream implies.
/// Assertions run outside the timing interval.
fn measure(mut cpu: Cpu, mut mem: Memory, increment_index: u64, writes_scratch: bool) -> f64 {
    let mut ticks = BUDGET;
    let start = Instant::now();
    while ticks > 0 {
        match cpu.run(&mut mem, &mut ticks) {
            CpuState::Normal => {}
            CpuState::Svc(svc) => panic!("bench program hit SVC {svc:#x}"),
            CpuState::UndefinedInstruction(pc) => panic!("bench program hit UndefinedInstruction at {pc:#x}"),
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let expected = increments(BUDGET, increment_index);
    let pc = cpu.reg(Cpu::PC);
    assert!((CODE..CODE + 28).contains(&pc), "loop left its body: pc={pc:#x}");
    assert_eq!(cpu.reg(1), expected, "r1 does not match the loop iteration count");
    if writes_scratch {
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(SCRATCH)), expected,
            "guest store did not reach the scratch word");
    }
    elapsed
}

fn arm_program_with(words: &[u32]) -> (Cpu, Memory) {
    let mut mem = Memory::new();
    for (index, word) in words.iter().enumerate() {
        mem.write(MutPtr::from_bits(CODE + index as u32 * 4), *word);
    }
    let cpu = cpu_at(CODE, Cpu::CPSR_USER_MODE, &mut mem);
    (cpu, mem)
}

/// (program, index of the incrementing instruction, whether it stores to
/// SCRATCH) — the timed check needs the same facts.
const ARM_MIXED_META: (u64, bool) = (1, true);
const ARM_ALU_META: (u64, bool) = (0, false);
const ARM_MEM_META: (u64, bool) = (1, true);
const THUMB_META: (u64, bool) = (1, true);

/// Same program with every sampler turned on, to price the diagnostic.
fn arm_program_sampled() -> (Cpu, Memory) {
    let (mut cpu, mem) = arm_program_with(&ARM_MIXED);
    cpu.enable_pc_sampling(true);
    cpu.enable_svc_sampling(true);
    cpu.enable_class_sampling(true);
    (cpu, mem)
}

fn arm_program() -> (Cpu, Memory) { arm_program_with(&ARM_MIXED) }
fn arm_alu_program() -> (Cpu, Memory) { arm_program_with(&ARM_ALU) }
fn arm_mem_program() -> (Cpu, Memory) { arm_program_with(&ARM_MEM) }

fn thumb_program() -> (Cpu, Memory) {
    let mut mem = Memory::new();
    for (index, word) in THUMB_MIXED.iter().enumerate() {
        mem.write(MutPtr::from_bits(CODE + index as u32 * 2), *word);
    }
    let cpu = cpu_at(CODE, Cpu::CPSR_USER_MODE | Cpu::CPSR_THUMB, &mut mem);
    (cpu, mem)
}

fn report(name: &str, seconds: f64) {
    println!(
        "{name:<28} {:8.2} MIPS  {:6.2} ns/instr",
        BUDGET as f64 / seconds / 1_000_000.0,
        seconds * 1e9 / BUDGET as f64
    );
}

/// Report the best of three runs: the minimum is the least noisy estimator on
/// a shared host, where other processes inflate but never deflate a run.
fn best_of_three(name: &str, build: fn() -> (Cpu, Memory), meta: (u64, bool)) {
    let mut best = f64::MAX;
    for _ in 0..3 {
        let (cpu, mem) = build();
        best = best.min(measure(cpu, mem, meta.0, meta.1));
    }
    report(name, best);
}

/// Proves each workload really is the instruction stream the comments claim,
/// with exact architectural state after two complete iterations. Without this,
/// a mistyped branch silently changes what the timing measures.
#[test]
fn bench_programs_execute_the_documented_stream() {
    fn run_two_loops(mut cpu: Cpu, mut mem: Memory) -> (Cpu, Memory) {
        let mut ticks = 14;
        while ticks > 0 {
            match cpu.run(&mut mem, &mut ticks) {
                CpuState::Normal => {}
                CpuState::Svc(svc) => panic!("unexpected SVC {svc:#x}"),
                CpuState::UndefinedInstruction(pc) => panic!("unexpected UndefinedInstruction at {pc:#x}"),
            }
        }
        (cpu, mem)
    }
    let read = |mem: &Memory, addr: u32| mem.read::<u32, false>(ConstPtr::from_bits(addr));

    let (cpu, mem) = run_two_loops(arm_program().0, arm_program().1);
    assert_eq!(cpu.reg(Cpu::PC), CODE, "ARM mixed must return to CODE");
    assert_eq!((cpu.reg(1), cpu.reg(2), cpu.reg(3)), (2, 2, 3));
    assert_eq!(read(&mem, SCRATCH), 2);

    let (cpu, mem) = run_two_loops(arm_alu_program().0, arm_alu_program().1);
    assert_eq!(cpu.reg(Cpu::PC), CODE, "ARM ALU loop must return to CODE");
    assert_eq!((cpu.reg(1), cpu.reg(3), cpu.reg(4), cpu.reg(7)), (2, 0, 0, 0));

    let (cpu, mem) = run_two_loops(arm_mem_program().0, arm_mem_program().1);
    assert_eq!(cpu.reg(Cpu::PC), CODE, "ARM memory loop must return to CODE");
    assert_eq!((cpu.reg(1), cpu.reg(2)), (2, 4));
    assert_eq!((read(&mem, SCRATCH), read(&mem, SCRATCH + 4)), (2, 4));

    let (cpu, mem) = run_two_loops(thumb_program().0, thumb_program().1);
    assert_eq!(cpu.reg(Cpu::PC), CODE, "Thumb mixed must return to CODE");
    assert_eq!((cpu.reg(1), cpu.reg(2), cpu.reg(3)), (2, 2, 3));
    assert_eq!(read(&mem, SCRATCH), 2);
}

/// Classification-only A/B workload. All diagnostics stay OFF. Expected state
/// is computed independently of the decoder and checked after timing, including every
/// user register, CPSR, scratch writes and the unchanged instruction stream.
#[test]
#[ignore = "timing bench: run release builds with/without thumb-decode-reference"]
fn thumb_decoder_ab_checked() {
    let (mut cpu, mut mem) = thumb_program();
    for reg in 4..15 { cpu.set_reg(reg, 0); }
    let before: [u32; 16] = std::array::from_fn(|i| cpu.reg(i));
    let n = BUDGET / 7;
    let rem = BUDGET % 7;
    assert_eq!(rem, 6, "update final-state oracle for a changed budget");
    let iterations = (n + 1) as u32;
    let mut expected = before;
    expected[1] = iterations;
    expected[2] = iterations;
    expected[3] = ((u64::from(iterations) * (u64::from(iterations) + 1) / 2) & 0xffff_ffff) as u32;
    expected[15] = CODE + (rem as u32) * 2;
    let previous = ((n * (n + 1) / 2) & 0xffff_ffff) as u32;
    let wide = u64::from(previous) + u64::from(iterations);
    let result = wide as u32;
    let overflow = (!(previous ^ iterations) & (previous ^ result) & 0x8000_0000) != 0;
    let flags = (result & 0x8000_0000)
        | (u32::from(result == 0) << 30)
        | (u32::from(wide > u64::from(u32::MAX)) << 29)
        | (u32::from(overflow) << 28);
    let expected_cpsr = Cpu::CPSR_USER_MODE | Cpu::CPSR_THUMB | flags;
    let mut ticks = std::hint::black_box(BUDGET);
    let start = Instant::now();
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(ticks, 0);
    for reg in 0..16 { assert_eq!(cpu.reg(reg), expected[reg], "r{reg}"); }
    assert_eq!(cpu.cpsr(), expected_cpsr);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(SCRATCH)), iterations);
    for (i, word) in THUMB_MIXED.iter().enumerate() {
        assert_eq!(mem.read::<u16, false>(ConstPtr::from_bits(CODE + i as u32 * 2)), *word);
    }
    let decoder = if cfg!(feature = "thumb-decode-reference") { "scan" } else { "lookup" };
    println!("thumb_ab decoder={decoder} instructions={BUDGET} elapsed_s={elapsed:.9} mips={:.3} final_r3={result:08x} final_cpsr={expected_cpsr:08x}", BUDGET as f64 / elapsed / 1e6);
}

/// ARM mixed workload: independently check all user registers, flags, exact
/// PC, scratch and code after a fixed number of instructions. Diagnostics off.
#[test]
#[ignore = "release A/B: build with/without arm-decode-reference"]
fn arm_decoder_ab_checked() {
    let (mut cpu, mut mem) = arm_program();
    for reg in 4..15 { cpu.set_reg(reg, 0); }
    let mut expected: [u32; 16] = std::array::from_fn(|i| cpu.reg(i));
    assert_eq!(BUDGET % 7, 6);
    let iterations = (BUDGET / 7 + 1) as u32;
    assert!(iterations > 100 && iterations < i32::MAX as u32);
    expected[1] = iterations;
    expected[2] = iterations; // Last MOVNE runs because r1 != 100.
    expected[3] = (u64::from(iterations) * (u64::from(iterations) + 1) / 2) as u32;
    expected[15] = CODE + 24;
    // CMP r1,#100 is the last flag writer: positive, nonzero, no borrow/overflow.
    let expected_cpsr = Cpu::CPSR_USER_MODE | (1 << 29);
    let mut ticks = std::hint::black_box(BUDGET);
    let start = Instant::now();
    let state = cpu.run(&mut mem, &mut ticks);
    let elapsed = start.elapsed().as_secs_f64();
    assert!(matches!(state, CpuState::Normal));
    assert_eq!(ticks, 0);
    for reg in 0..16 { assert_eq!(cpu.reg(reg), expected[reg], "r{reg}"); }
    assert_eq!(cpu.cpsr(), expected_cpsr);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(SCRATCH)), iterations);
    for (i, word) in ARM_MIXED.iter().enumerate() {
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(CODE + i as u32 * 4)), *word);
    }
    let decoder = if cfg!(feature = "arm-decode-reference") { "scan" } else { "lookup" };
    println!("arm_ab decoder={decoder} instructions={BUDGET} elapsed_s={elapsed:.9} mips={:.3} final_r3={:08x} final_cpsr={expected_cpsr:08x}", BUDGET as f64 / elapsed / 1e6, expected[3]);
}

#[test]
#[ignore = "timing bench: run explicitly with --release --ignored --nocapture"]
fn interpreter_throughput_baseline() {
    // Warm up so page faults on the 8 MiB guest memory are not charged to the
    // first measurement.
    let (mut cpu, mut mem) = arm_program();
    let mut ticks = 1_000_000;
    while ticks > 0 {
        let _ = cpu.run(&mut mem, &mut ticks);
    }
    best_of_three("arm mixed", arm_program, ARM_MIXED_META);
    best_of_three("arm mixed, samplers on", arm_program_sampled, ARM_MIXED_META);
    best_of_three("arm alu-only", arm_alu_program, ARM_ALU_META);
    best_of_three("arm memory-only", arm_mem_program, ARM_MEM_META);
    best_of_three("thumb mixed", thumb_program, THUMB_META);
}
