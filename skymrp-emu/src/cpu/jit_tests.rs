//! Scheduling/cache integration tests, explicitly NOT host native execution.
use super::{CpuContext, Engine};
use crate::{cpu::{Cpu, CpuBackend, CpuState, interpreter::InterpreterCpu}, mem::{ConstPtr, Memory, MutPtr}};

const BASE: u32 = 0x1000;
fn program(mem: &mut Memory, pc: u32, count: usize, word: u32) {
    for i in 0..count { mem.write(MutPtr::from_bits(pc + i as u32 * 4), word); }
    mem.write(MutPtr::from_bits(pc + count as u32 * 4), 0xef00_0042u32);
}
fn cpu(oracle: bool) -> InterpreterCpu {
    let mut cpu = InterpreterCpu::new();
    cpu.set_cpsr(0x10);
    cpu.set_reg(15, BASE);
    if oracle { cpu.jit.enable_test_oracle(); }
    cpu
}
fn context(pc: u32) -> CpuContext {
    let mut ctx = CpuContext::default();
    ctx.regs[15] = pc;
    ctx
}
fn engine() -> Engine { let mut jit = Engine::default(); jit.enable_test_oracle(); jit }
fn counter(jit: &Engine, name: &str) -> u64 {
    jit.report().split_whitespace().find_map(|field| field.strip_prefix(&format!("{name}=")))
        .unwrap().parse().unwrap()
}

#[test]
fn startup_selfcheck_fixture_is_validated_by_test_only_oracle() {
    // This validates manual expectations, NOT native selfcheck execution.
    let mut jit = engine();
    jit.native_selfcheck().unwrap();
    assert!(jit.report().contains("selfcheck=not-run"));
    assert!(jit.report().contains("TEST-ONLY-interpreter-oracle-NOT-native"));
}

#[test]
fn production_default_off_and_host_never_claims_native_success() {
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    assert!(cpu.jit_report().contains("enabled=false"));
    #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
    {
        assert!(cpu.set_jit_enabled(true).contains("enabled=false"));
        assert!(cpu.jit_report().contains("native backend unavailable"));
        cpu.set_jit_enabled(false);
        assert!(cpu.set_jit_enabled(true).contains("enabled=false"));
    }
}

#[test]
fn oracle_scheduling_zero_small_exact_and_svc_final_tick() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    for budget in [0, 1, 2, 3, 4, 5, 100] {
        let mut reference = cpu(false);
        let mut candidate = cpu(true);
        let (mut a, mut b) = (budget, budget);
        let left = reference.run(&mut mem, &mut a);
        let right = candidate.run(&mut mem, &mut b);
        assert_eq!(format!("{left:?}"), format!("{right:?}"));
        assert_eq!(a, b);
        for i in 0..16 { assert_eq!(reference.reg(i), candidate.reg(i)); }
        assert_eq!(reference.cpsr(), candidate.cpsr());
        assert_eq!(counter(&candidate.jit, "blocks"), u64::from(budget >= 4));
        if budget == 5 { assert!(matches!(right, CpuState::Svc(0x42))); assert_eq!(b, 0); }
    }
}

#[test]
fn cached_block_never_overruns_a_smaller_budget() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 8, 0xe280_0001);
    let mut cpu = cpu(true);
    let mut ticks = 8;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
    cpu.set_reg(15, BASE);
    ticks = 5;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
    assert_eq!(cpu.reg(0), 13);
    assert_eq!(cpu.reg(15), BASE + 20);
    assert_eq!(ticks, 0);
    assert_eq!(counter(&cpu.jit, "blocks"), 1);
    assert!(counter(&cpu.jit, "fallback_budget") > 0);
}

#[test]
fn first_and_interior_host_writes_cannot_execute_stale_bytes() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut jit = engine();
    for (offset, word, expected) in [(0, 0xe280_0001, 4), (0, 0xe280_0008, 11),
        (8, 0xe280_0010, 26), (0, 0xe280_0001, 19)] {
        // Deliberately bypass CPU notifications and Memory::write itself.
        unsafe { (mem.as_mut_ptr().add((BASE + offset) as usize) as *mut u32).write_unaligned(word); }
        let mut ctx = context(BASE);
        assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
        assert_eq!(ctx.regs[0], expected);
    }
    assert_eq!(counter(&jit, "mismatch"), 3);
    assert_eq!(counter(&jit, "compile"), 4);
    // A newly unsupported interior opcode must not execute the old snapshot.
    mem.write(MutPtr::from_bits(BASE + 4), 0xef00_0007u32);
    let mut ctx = context(BASE);
    let before = ctx;
    assert_eq!(jit.execute(&mut mem, &mut ctx, 64, false, false), 0);
    assert_eq!(ctx, before);
    assert_eq!(counter(&jit, "mismatch"), 4);
}

#[test]
fn page_dirty_code_epoch_ignores_data_pages_and_invalidates_code_pages() {
    let mut mem = Memory::new();
    let code_pc = 0x2000u32;
    let data_addr = 0x40000u32; // distinct 4KB page
    program(&mut mem, code_pc, 4, 0xe280_0001);
    let mut jit = engine();

    let mut ctx = context(code_pc);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(ctx.regs[0], 4);
    let epoch_after_compile = mem.code_epoch();

    // Writing to an unrelated data page MUST NOT bump code_epoch!
    mem.write(MutPtr::from_bits(data_addr), 0xdead_beefu32);
    assert_eq!(mem.code_epoch(), epoch_after_compile);
    let mut ctx = context(code_pc);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(counter(&jit, "hits"), 1);
    assert_eq!(counter(&jit, "mismatch"), 0);

    // Writing to the compiled code page MUST bump code_epoch and force validation/recompile!
    mem.write(MutPtr::from_bits(code_pc + 4), 0xe280_0005u32);
    assert_ne!(mem.code_epoch(), epoch_after_compile);
    let mut ctx = context(code_pc);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(ctx.regs[0], 8);
    assert_eq!(counter(&jit, "mismatch"), 1);
}

#[test]
fn burst_chains_thumb_bl_callee_bx_lr_in_single_dispatch() {
    let mut mem = Memory::new();
    // 0x2000: ADDS r0, #1; ADDS r0, #2; BL 0x2020 (f000 f80c)
    // 0x2008: ADDS r0, #100; ADDS r0, #200; SWI 0
    // 0x2020: ADDS r0, #10; BX lr (4770)
    for (addr, hw) in [
        (0x2000u32, 0x3001u16), (0x2002, 0x3002), (0x2004, 0xf000), (0x2006, 0xf80c),
        (0x2008, 0x3064), (0x200a, 0x30c8), (0x200c, 0xdf00),
        (0x2020, 0x300a), (0x2022, 0x4770),
    ] {
        mem.write(MutPtr::from_bits(addr), hw);
    }
    let mut cpu = InterpreterCpu::new();
    cpu.jit = engine();
    cpu.set_cpsr(0x30); // User + Thumb
    cpu.set_reg(15, 0x2000);
    let mut ticks = 300;
    let state = cpu.run(&mut mem, &mut ticks);
    assert!(matches!(state, CpuState::Svc(0)));
    assert_eq!(cpu.reg(0), 313);
    assert_eq!(cpu.reg(14), 0x2009);
    assert_eq!(cpu.reg(15), 0x200e);

    // Run a second time: all 3 blocks are already in fast_table -> ONE burst chains all 3!
    let bursts_before = counter(&cpu.jit, "bursts");
    let chained_before = counter(&cpu.jit, "chained");
    cpu.set_reg(0, 0);
    cpu.set_reg(15, 0x2000);
    cpu.set_cpsr(0x30);
    let mut ticks = 300;
    let state = cpu.run(&mut mem, &mut ticks);
    assert!(matches!(state, CpuState::Svc(0)));
    assert_eq!(cpu.reg(0), 313);
    assert_eq!(counter(&cpu.jit, "bursts"), bursts_before + 1);
    assert_eq!(counter(&cpu.jit, "chained"), chained_before + 2);
}

#[test]
fn set_associative_replace_clear_and_no_negative_cache() {
    let mut mem = Memory::new();
    let target_set = super::engine::Engine::set_index(BASE, false);
    // Find CACHE_WAYS + 1 distinct ARM PCs that all map to the exact same cache set.
    let mut colliding = vec![BASE];
    let mut candidate = BASE + 0x100;
    while colliding.len() <= super::engine::CACHE_WAYS {
        if super::engine::Engine::set_index(candidate, false) == target_set {
            colliding.push(candidate);
        }
        candidate += 0x100;
    }
    for (idx, &pc) in colliding.iter().enumerate() {
        program(&mut mem, pc, 4, 0xe280_0001 + idx as u32);
    }

    let mut jit = engine();
    // First CACHE_WAYS colliding PCs must ALL stay resident with zero replacements!
    for &pc in &colliding[..super::engine::CACHE_WAYS] {
        let mut ctx = context(pc);
        assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    }
    assert_eq!(counter(&jit, "replace"), 0);
    // Revisiting all CACHE_WAYS PCs hits every single one without eviction.
    for (idx, &pc) in colliding[..super::engine::CACHE_WAYS].iter().enumerate() {
        let mut ctx = context(pc);
        assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
        assert_eq!(ctx.regs[0], 4 * (1 + idx as u32));
    }
    assert_eq!(counter(&jit, "hits"), super::engine::CACHE_WAYS as u64);
    assert_eq!(counter(&jit, "replace"), 0);

    // The (CACHE_WAYS + 1)th PC in the same set evicts way 0 (BASE).
    let overflow = colliding[super::engine::CACHE_WAYS];
    let mut ctx = context(overflow);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(counter(&jit, "replace"), 1);

    // Re-executing BASE evicts way 1 (second replacement).
    let mut ctx = context(BASE);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(ctx.regs[0], 4);
    assert_eq!(counter(&jit, "replace"), 2);

    jit.clear();
    let mut ctx = context(BASE);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(counter(&jit, "compile"), (super::engine::CACHE_WAYS + 3) as u64);

    let other = colliding[1];
    program(&mut mem, other, 0, 0);
    let mut ctx = context(other);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 0);
    program(&mut mem, other, 4, 0xe280_0003);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(ctx.regs[0], 12);
}

#[test]
fn arm_user_only_pending_svc_and_sampling_gates_are_transactional() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut jit = engine();
    for cpsr in [0x30, 0x13, 0x1f, 0x11, 0, 0x0100_0010] {
        let mut ctx = context(BASE); ctx.cpsr = cpsr;
        let before = ctx;
        assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 0);
        assert_eq!(ctx, before);
    }
    for (pending, sampled) in [(true, false), (false, true)] {
        let mut ctx = context(BASE); let before = ctx;
        assert_eq!(jit.execute(&mut mem, &mut ctx, 4, pending, sampled), 0);
        assert_eq!(ctx, before);
    }
    assert_eq!(counter(&jit, "compile"), 0);
    for sampling in 0..3 {
        let mut cpu = cpu(true);
        match sampling { 0 => cpu.enable_sampling(true), 1 => cpu.enable_class_sampling(true),
            _ => cpu.svc_sampler.enabled = true }
        let mut ticks = 5;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(counter(&cpu.jit, "blocks"), 0);
        assert!(counter(&cpu.jit, "fallback_sampled") > 0);
    }
}

#[test]
fn thumb_and_privileged_execution_stays_in_interpreter() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut privileged = cpu(true);
    privileged.set_cpsr(0x1f);
    let mut ticks = 4;
    assert!(matches!(privileged.run(&mut mem, &mut ticks), CpuState::Normal));
    assert_eq!(privileged.reg(0), 4);
    assert_eq!(counter(&privileged.jit, "blocks"), 0);
    mem.write(MutPtr::from_bits(BASE), 0x2001u16);
    mem.write(MutPtr::from_bits(BASE + 2), 0xdf42u16);
    let mut thumb = cpu(true);
    thumb.set_cpsr(0x30);
    ticks = 2;
    assert!(matches!(thumb.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(ticks, 0);
    assert_eq!(thumb.reg(0), 1);
    assert_eq!(counter(&thumb.jit, "blocks"), 0);
}

#[test]
fn install_error_permanently_disables_without_guest_mutation() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut jit = engine(); jit.fail_test_install();
    let mut ctx = context(BASE); let before = ctx;
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 0);
    assert_eq!(ctx, before);
    assert!(!jit.enabled());
    assert!(jit.report().contains("injected install failure"));
    jit.set_enabled(false);
    assert!(jit.set_enabled(true).contains("enabled=false"));
    assert_eq!(counter(&jit, "blocks"), 0);
    // Integrated dispatch still consumes the ordinary interpreter budget.
    let mut cpu = cpu(true); cpu.jit.fail_test_install();
    let mut ticks = 5;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 4);
    assert_eq!(ticks, 0);
    assert!(!cpu.jit.enabled());
}

#[test]
fn cutoff_preserves_valid_hits_but_never_reuses_mismatched_code() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut jit = engine();
    assert_eq!(jit.execute(&mut mem, &mut context(BASE), 4, false, false), 4);
    jit.reach_test_cutoff();
    assert_eq!(jit.execute(&mut mem, &mut context(BASE), 4, false, false), 4);
    mem.write(MutPtr::from_bits(BASE + 4), 0xe280_0002u32);
    let mut ctx = context(BASE); let before = ctx;
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 0);
    assert_eq!(ctx, before);
    assert_eq!(counter(&jit, "fallback_cutoff"), 1);
}

#[test]
fn oracle_integration_preserves_reserved_registers_and_nonflag_cpsr() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe290_0001); // ADDS r0,r0,#1
    let mut reference = cpu(false);
    let mut candidate = cpu(true);
    for cpu in [&mut reference, &mut candidate] {
        cpu.set_cpsr(0x0800_00d0); // sticky Q and interrupt masks, ARM User
        cpu.set_reg(0, 0xffff_fffe);
        for i in 10..15 { cpu.set_reg(i, 0xcafe_0000 + i as u32); }
    }
    let mut a = 4; let mut b = 4;
    assert!(matches!(reference.run(&mut mem, &mut a), CpuState::Normal));
    assert!(matches!(candidate.run(&mut mem, &mut b), CpuState::Normal));
    for i in 0..16 { assert_eq!(candidate.reg(i), reference.reg(i)); }
    assert_eq!(candidate.cpsr(), reference.cpsr());
    assert_eq!(candidate.cpsr() & 0x0fff_ffff, 0x0800_00d0);
    assert_eq!(counter(&candidate.jit, "blocks"), 1);
}

#[test]
fn cpu_clear_cache_recompiles_and_budget_above_u32_is_not_truncated() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    let crate::cpu::Backend::Interpreter(interpreter) = &mut cpu.backend else { unreachable!() };
    interpreter.jit.enable_test_oracle();
    cpu.set_cpsr(0x10);
    for clear in [false, true] {
        if clear { cpu.clear_cache(&mut mem); }
        cpu.set_reg(15, BASE);
        let mut ticks = u64::from(u32::MAX) + 17;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(ticks, u64::from(u32::MAX) + 12);
    }
    assert!(cpu.jit_report().contains("compile=2"));
    assert!(cpu.jit_report().contains("hits=0"));
}

#[test]
fn hybrid_flags_condition_failures_and_branch_match_interpreter() {
    let mut mem = Memory::new();
    let words = [0xe350_0000u32, 0x1281_1001, 0x0281_1002, 0xe3b0_202a,
        0xe328_f004, // MSR CPSR_f,#0x40000000 (rotated immediate below overwritten)
        0x0a00_0000, // BEQ next+8, skip one instruction
        0xe281_1040, 0xe281_1001, 0xe281_1001, 0xe281_1001, 0xe281_1001,
        0xef00_0042];
    for (i, word) in words.into_iter().enumerate() { mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word); }
    mem.write(MutPtr::from_bits(BASE + 16), 0xe328_f101u32); // rotate #1 right 2 => Z
    let mut reference = cpu(false); let mut candidate = cpu(true);
    let mut a = 11; let mut b = 11;
    assert!(matches!(reference.run(&mut mem, &mut a), CpuState::Svc(0x42)));
    assert!(matches!(candidate.run(&mut mem, &mut b), CpuState::Svc(0x42)));
    assert_eq!((a,b), (0,0));
    for i in 0..16 { assert_eq!(reference.reg(i), candidate.reg(i)); }
    assert_eq!(reference.cpsr(), candidate.cpsr());
    assert_eq!(candidate.reg(1), 6);
    assert_eq!(counter(&candidate.jit, "instructions"), 9); // 4 + 1 (standalone BEQ now JIT-compiled) + 4
}

#[test]
fn hybrid_guest_store_invalidates_cached_target_snapshot() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let mut cpu = cpu(true);
    let mut ticks = 4;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
    let patch = BASE + 0x100;
    mem.write(MutPtr::from_bits(patch), 0xe581_2000u32); // STR r2,[r1]
    mem.write(MutPtr::from_bits(patch + 4), 0xe12f_ff13u32); // BX r3
    cpu.set_reg(1, BASE + 8); cpu.set_reg(2, 0xe280_0008); cpu.set_reg(3, BASE);
    cpu.set_reg(15, patch); ticks = 7;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 15); // old 4 + new block 11
    assert_eq!(ticks, 0);
    assert_eq!(counter(&cpu.jit, "mismatch"), 1);
}

#[test]
fn hybrid_bx_thumb_to_arm_returns_to_cached_native_schedule() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 4, 0xe280_0001);
    let thumb = BASE + 0x100;
    mem.write(MutPtr::from_bits(thumb), 0x3002u16); // ADDS r0,#2
    mem.write(MutPtr::from_bits(thumb + 2), 0x4718u16); // BX r3
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); cpu.set_reg(15, thumb); cpu.set_reg(3, BASE);
    let mut ticks = 7;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 6); assert_eq!(ticks, 0); assert_eq!(cpu.cpsr() & 0x3f, 0x10);
    // Both the 2-instruction Thumb block (`ADDS r0,#2; BX r3`) and the 4-instruction ARM block run in JIT!
    assert_eq!(counter(&cpu.jit, "instructions"), 6);
}

#[test]
fn end_of_memory_and_unaligned_entry_do_not_overread() {
    let mut mem = Memory::new();
    let pc = crate::mem::LINEAR_MEMORY_SIZE - 16;
    for i in 0..4 { mem.write(MutPtr::from_bits(pc + i * 4), 0xe280_0001u32); }
    let mut jit = engine();
    let mut ctx = context(pc);
    assert_eq!(jit.execute(&mut mem, &mut ctx, 4, false, false), 4);
    assert_eq!(ctx.regs[15], crate::mem::LINEAR_MEMORY_SIZE);
    for pc in [pc + 1, pc + 2, crate::mem::LINEAR_MEMORY_SIZE, u32::MAX] {
        let mut ctx = context(pc); let before = ctx;
        assert_eq!(jit.execute(&mut mem, &mut ctx, 64, false, false), 0);
        assert_eq!(ctx, before);
    }
}

#[test]
fn maximum_block_boundary_charges_64_then_interprets_final_svc() {
    let mut mem = Memory::new();
    program(&mut mem, BASE, 64, 0xe280_0001);
    let mut cpu = cpu(true);
    let mut ticks = 65;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 64);
    assert_eq!(ticks, 0);
    assert_eq!(counter(&cpu.jit, "instructions"), 64);
}

#[test]
fn jit_compiles_and_executes_mixed_alu_and_load_store() {
    let mut mem = Memory::new();
    let data_addr = 0x2000;
    mem.write(MutPtr::from_bits(data_addr), 42u32);
    mem.write(MutPtr::from_bits(data_addr + 4), 100u32);

    let words = [
        0xe591_0000u32, // LDR r0, [r1, #0]
        0xe280_0001u32, // ADD r0, r0, #1
        0xe591_2004u32, // LDR r2, [r1, #4]
        0xe080_0002u32, // ADD r0, r0, r2
        0xe581_0000u32, // STR r0, [r1, #0]
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }

    let mut cpu = cpu(true);
    cpu.set_reg(1, data_addr);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 143); // 42 + 1 + 100
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(data_addr)), 143);
    assert_eq!(ticks, 4); // 5 guest instructions + 1 SVC
    assert_eq!(counter(&cpu.jit, "instructions"), 5);
}

#[test]
fn jit_compiles_and_executes_sp_and_pc_relative_load_store() {
    let mut mem = Memory::new();
    let stack_addr = 0x700000;
    mem.write(MutPtr::from_bits(stack_addr + 8), 999u32);

    let literal_addr = BASE + 0x20;
    mem.write(MutPtr::from_bits(literal_addr), 12345u32);

    let words = [
        0xe59d_0008u32, // LDR r0, [sp, #8]
        0xe59f_2014u32, // LDR r2, [pc, #20] (loads 12345 from literal pool at BASE + 0x20: 0x1004 + 8 + 20 = 0x1020)
        0xe080_0002u32, // ADD r0, r0, r2
        0xe58d_0008u32, // STR r0, [sp, #8]
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }

    let mut cpu = cpu(true);
    cpu.set_reg(13, stack_addr);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 13344);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(stack_addr + 8)), 13344);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_local_backward_branch_loop() {
    let mut mem = Memory::new();
    let words = [
        0xe253_3001u32, // subs r3, r3, #1
        0xe280_0005u32, // add r0, r0, #5
        0x1aff_fffcu32, // bne BASE (0x1000)
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }

    let mut cpu = cpu(true);
    cpu.set_reg(3, 10);
    cpu.set_reg(0, 0);
    let mut ticks = 100;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 50);
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(ticks, 100 - 30 - 1);
}

#[test]
fn jit_compiles_and_executes_register_offset_load_store() {
    let mut mem = Memory::new();
    let data_base = 0x20000;
    mem.write(MutPtr::from_bits(data_base + 8), 777u32);

    let words = [
        0xe791_0102u32, // LDR r0, [r1, r2, LSL #2]
        0xe280_0001u32, // ADD r0, r0, #1
        0xe280_0002u32, // ADD r0, r0, #2
        0xe781_0102u32, // STR r0, [r1, r2, LSL #2]
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }

    let mut cpu = cpu(true);
    cpu.set_reg(1, data_base);
    cpu.set_reg(2, 2);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 780);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(data_base + 8)), 780);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_multiply_and_mla() {
    let mut mem = Memory::new();
    let words = [
        0xe000_0291u32, // MUL r0, r1, r2 (r0 = r1 * r2 = 6 * 7 = 42)
        0xe020_3291u32, // MLA r0, r1, r2, r3 (r0 = r1 * r2 + r3 = 42 + 8 = 50)
        0xe280_0001u32, // ADD r0, r0, #1 (51)
        0xe280_0001u32, // ADD r0, r0, #1 (52)
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }
    let mut cpu = cpu(true);
    cpu.set_reg(1, 6);
    cpu.set_reg(2, 7);
    cpu.set_reg(3, 8);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 52);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_halfword_load_store() {
    let mut mem = Memory::new();
    let data_base = 0x20000;
    mem.write(MutPtr::from_bits(data_base + 4), 0x1234u16);

    let words = [
        0xe1d1_00b4u32, // LDRH r0, [r1, #4] (load 0x1234)
        0xe280_0001u32, // ADD r0, r0, #1 (0x1235)
        0xe1c1_00b8u32, // STRH r0, [r1, #8] (store 0x1235 to data_base + 8)
        0xe1d1_20b8u32, // LDRH r2, [r1, #8] (load 0x1235 into r2)
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }
    let mut cpu = cpu(true);
    cpu.set_reg(1, data_base);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 0x1235);
    assert_eq!(cpu.reg(2), 0x1235);
    assert_eq!(mem.read::<u16, false>(ConstPtr::from_bits(data_base + 8)), 0x1235);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_stack_push_pop() {
    let mut mem = Memory::new();
    let stack_top = 0x30000;

    let words = [
        0xe92d_0030u32, // STMDB sp!, {r4, r5} (push r4, r5)
        0xe3a0_4000u32, // MOV r4, #0
        0xe3a0_5000u32, // MOV r5, #0
        0xe8bd_0030u32, // LDMIA sp!, {r4, r5} (pop r4, r5)
        0xef00_0042u32, // SVC 0x42
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(BASE + i as u32 * 4), word);
    }
    let mut cpu = cpu(true);
    cpu.set_reg(13, stack_top);
    cpu.set_reg(4, 0xaaaa);
    cpu.set_reg(5, 0xbbbb);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(4), 0xaaaa);
    assert_eq!(cpu.reg(5), 0xbbbb);
    assert_eq!(cpu.reg(13), stack_top);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(stack_top - 8)), 0xaaaa);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(stack_top - 4)), 0xbbbb);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_thumb_alu() {
    let mut mem = Memory::new();
    let thumb_base = 0x2000;
    let hwords = [
        0x202au16, // MOVS r0, #42
        0x3005u16, // ADDS r0, #5 (47)
        0x0081u16, // LSLS r1, r0, #2 (188)
        0x3908u16, // SUBS r1, #8 (180)
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    // Enter in Thumb mode (CPSR_THUMB = 0x20, Mode User = 0x10 -> 0x30)
    cpu.set_cpsr(0x30);
    cpu.set_reg(15, thumb_base);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 47);
    assert_eq!(cpu.reg(1), 180);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_thumb_multiply_and_logic() {
    let mut mem = Memory::new();
    let thumb_base = 0x2000;

    let hwords = [
        0x200au16, // MOVS r0, #10
        0x2106u16, // MOVS r1, #6
        0x4348u16, // MULS r0, r1 (60)
        0x4048u16, // EORS r0, r1 (58)
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 58);
    assert_eq!(cpu.reg(1), 6);
    assert_eq!(ticks, 5);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
fn jit_compiles_and_executes_compact_2_instruction_thumb_block() {
    let mut mem = Memory::new();
    let thumb_base = 0x3000;
    let hwords = [
        0x200au16, // MOVS r0, #10
        0x3014u16, // ADDS r0, #20 (30)
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 30);
    assert_eq!(ticks, 7);
    assert_eq!(counter(&cpu.jit, "instructions"), 2);
}

#[test]
fn jit_compiles_and_executes_compact_3_instruction_thumb_block() {
    let mut mem = Memory::new();
    let thumb_base = 0x3000;
    let hwords = [
        0x200au16, // MOVS r0, #10
        0x3014u16, // ADDS r0, #20 (30)
        0x0040u16, // LSLS r0, r0, #1 (60)
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 60);
    assert_eq!(ticks, 6);
    assert_eq!(counter(&cpu.jit, "instructions"), 3);
}

#[test]
fn jit_compiles_and_executes_thumb_backward_loop() {
    let mut mem = Memory::new();
    let thumb_base = 0x3000;
    let hwords = [
        0x3801u16, // SUBS r0, #1
        0xd1fdu16, // BNE 0x3000
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    cpu.set_reg(0, 10); // Loop 10 times
    let mut ticks = 100;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 0);
    assert_eq!(ticks, 79);
    assert_eq!(counter(&cpu.jit, "instructions"), 20);
}

#[test]
fn jit_compiles_and_executes_thumb_load_store() {
    let mut mem = Memory::new();
    let thumb_base = 0x3000;
    let data_addr = 0x4000;
    mem.write(MutPtr::from_bits(data_addr), 0x1234_5678u32);

    let hwords = [
        0x6808u16, // LDR r0, [r1, #0]
        0x3001u16, // ADDS r0, #1
        0x6048u16, // STR r0, [r1, #4]
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    cpu.set_reg(1, data_addr);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 0x1234_5679);
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(data_addr + 4)), 0x1234_5679);
    assert_eq!(ticks, 6);
    assert_eq!(counter(&cpu.jit, "instructions"), 3);
}

#[test]
fn jit_compiles_and_executes_thumb_strh_ldrh_register_offset() {
    let mut mem = Memory::new();
    let thumb_base = 0x3000;
    let data_addr = 0x4000;
    // Pre-populate memory with 0xdeadbeef
    mem.write(MutPtr::from_bits(data_addr), 0xdead_beefu32);

    let hwords = [
        0x2042u16, // MOVS r0, #0x42
        0x2200u16, // MOVS r2, #0 (offset)
        0x5288u16, // STRH r0, [r1, r2] (0101_001_010_001_000 -> op=1, rm=2, rb=1, rd=0)
        0xdf42u16, // SVC 0x42
    ];
    for (i, hw) in hwords.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(thumb_base + i as u32 * 2), hw);
    }
    let mut cpu = cpu(true);
    cpu.set_cpsr(0x30); // Thumb User mode
    cpu.set_reg(15, thumb_base);
    cpu.set_reg(1, data_addr);
    let mut ticks = 10;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    // Low 16 bits should be 0x0042, high 16 bits MUST REMAIN 0xdead (not overwritten by 32-bit store!)
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(data_addr)), 0xdead_0042);
}

#[test]
fn interpreter_run_marshals_r10_r11_r12_into_jit_blocks() {
    let mut mem = Memory::new();
    let code_base = 0x3000u32;
    let r10_base = 0x4000u32;
    let r11_base = 0x4100u32;
    let r12_base = 0x4200u32;
    mem.write(MutPtr::from_bits(r10_base + 8), 0x1122_3344u32);
    mem.write(MutPtr::from_bits(r11_base), 0xffe0u16); // -32 as i16
    mem.write(MutPtr::from_bits(r12_base + 4), 0u32);

    let words = [
        0xe79a_0101u32, // LDR   r0, [r10, r1, lsl #2]  (r1 = 2 -> r10 + 8)
        0xe1db_20f0u32, // LDRSH r2, [r11, #0]          (-32 -> 0xffff_ffe0)
        0xe080_3002u32, // ADD   r3, r0, r2
        0xe58c_3004u32, // STR   r3, [r12, #4]
        0xef00_0042u32, // SVC   #0x42
    ];
    for (i, w) in words.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(code_base + i as u32 * 4), w);
    }

    let mut cpu = cpu(true);
    cpu.set_cpsr(0x10); // ARM User mode
    cpu.set_reg(1, 2);
    cpu.set_reg(10, r10_base);
    cpu.set_reg(11, r11_base);
    cpu.set_reg(12, r12_base);
    cpu.set_reg(15, code_base);

    let mut ticks = 20;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    let expected = 0x1122_3344u32.wrapping_add((-32i32) as u32);
    assert_eq!(cpu.reg(0), 0x1122_3344);
    assert_eq!(cpu.reg(2), (-32i32) as u32);
    assert_eq!(cpu.reg(3), expected);
    assert_eq!(cpu.reg(10), r10_base, "r10 must stay preserved across JIT burst");
    assert_eq!(cpu.reg(11), r11_base, "r11 must stay preserved across JIT burst");
    assert_eq!(cpu.reg(12), r12_base, "r12 must stay preserved across JIT burst");
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(r12_base + 4)), expected);
    assert_eq!(counter(&cpu.jit, "instructions"), 4);
}

#[test]
#[ignore]
fn lockstep_repro_2012_mrp() {
    use std::time::{Duration, Instant};
    let path = std::env::var("LOCKSTEP_MRP")
        .unwrap_or_else(|_| "../.work-data/tmp/repro-2012-lockstep/2012末日之战.mrp".into());
    struct LockstepHost {
        started: Instant,
        deadline: Instant,
        last_frame_at: Instant,
        // (min_frame, min_idle_ms, key_event)
        script: Vec<(u64, u64, crate::Event)>,
        idx: usize,
        frames: u64,
    }
    impl crate::Host for LockstepHost {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {
            self.frames += 1;
            self.last_frame_at = Instant::now();
        }
        fn poll_event(&mut self) -> Option<crate::Event> {
            if let Some((min_f, idle_ms, ev)) = self.script.get(self.idx) {
                let trigger = if *idle_ms > 0 {
                    self.frames >= *min_f && self.last_frame_at.elapsed() >= Duration::from_millis(*idle_ms)
                } else {
                    self.frames >= *min_f
                };
                if trigger {
                    eprintln!("[lockstep] injecting step {} at frame={} t={}ms: {:?}", self.idx, self.frames, self.started.elapsed().as_millis(), ev);
                    self.idx += 1;
                    self.last_frame_at = Instant::now();
                    return Some(ev.clone());
                }
            }
            None
        }
        fn should_stop(&mut self) -> bool { Instant::now() >= self.deadline || self.frames >= 520 }
        fn jit_enabled(&self) -> bool { true }
        fn heap_size_kb(&self) -> Option<usize> { Some(8192) }
        fn on_jit_report(&mut self, report: &str, final_sample: bool) {
            eprintln!("[lockstep-jit final={final_sample} t={}ms frames={}] {report}", self.started.elapsed().as_millis(), self.frames);
        }
    }
    let started = Instant::now();
    let max_secs: u64 = std::env::var("LOCKSTEP_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(45);
    let script = vec![
        (75, 0, crate::Event::KeyDown(crate::MrKey::SoftLeft)),
        (77, 0, crate::Event::KeyUp(crate::MrKey::SoftLeft)),
        (125, 0, crate::Event::KeyDown(crate::MrKey::Select)),
        (127, 0, crate::Event::KeyUp(crate::MrKey::Select)),
        (165, 0, crate::Event::KeyDown(crate::MrKey::SoftLeft)),
        (167, 0, crate::Event::KeyUp(crate::MrKey::SoftLeft)),
        (210, 0, crate::Event::KeyDown(crate::MrKey::Select)),
        (212, 0, crate::Event::KeyUp(crate::MrKey::Select)),
        // netpay modal stops submitting frames at ~212 -> idle triggers SoftLeft to confirm & restore dump0!
        (212, 800, crate::Event::KeyDown(crate::MrKey::SoftLeft)),
        (212, 100, crate::Event::KeyUp(crate::MrKey::SoftLeft)),
        (235, 0, crate::Event::KeyDown(crate::MrKey::Select)),
        (237, 0, crate::Event::KeyUp(crate::MrKey::Select)),
        (275, 0, crate::Event::KeyDown(crate::MrKey::SoftLeft)),
        (277, 0, crate::Event::KeyUp(crate::MrKey::SoftLeft)),
        (315, 0, crate::Event::KeyDown(crate::MrKey::Select)),
        (317, 0, crate::Event::KeyUp(crate::MrKey::Select)),
        (360, 0, crate::Event::KeyDown(crate::MrKey::SoftLeft)),
        (362, 0, crate::Event::KeyUp(crate::MrKey::SoftLeft)),
    ];
    let host = LockstepHost { started, deadline: started + Duration::from_secs(max_secs), last_frame_at: started, script, idx: 0, frames: 0 };
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let res = crate::run_hosted(&path, host);
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
    println!("lockstep_repro_2012_mrp finished: {res:?} elapsed={}ms", started.elapsed().as_millis());
    res.unwrap();
}

#[test]
fn invalidate_cache_range_evicts_jit_written_self_modifying_code_and_oversized_tail() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
        }
    }
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let _guard = LockstepGuard;

    let mut mem = Memory::new();
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    {
        let crate::cpu::Backend::Interpreter(interpreter) = &mut cpu.backend else { unreachable!() };
        interpreter.jit.enable_test_oracle();
    }
    assert!(cpu.jit_report().contains("enabled=true"));

    // Block A at 0x2000 (within the explicit invalidation length) and Block B at 0x2400
    // (simulating an uncompressed `.ext` tail beyond a compressed-length `mrc_clearCache`).
    // Both execute MOVS r0, #11; ADDS r0, #1; SVC #0x42.
    let old_thumb: [u16; 3] = [0x200b, 0x3001, 0xdf42];
    let new_thumb: [u16; 3] = [0x2063, 0x3002, 0xdf42]; // MOVS r0, #99; ADDS r0, #2; SVC #0x42
    let write_raw = |mem: &mut Memory, base: u32, words: &[u16; 3]| {
        // Write directly via raw_data_ptr_mut to simulate JIT-compiled STRB/STR
        // (such as `cfunction.ext`'s in-guest gzip `inflate`) that bypasses `mem.note_write()`.
        let mut bytes = [0u8; 6];
        for (i, w) in words.iter().enumerate() {
            bytes[i * 2..i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), mem.raw_data_ptr_mut().add(base as usize), bytes.len());
        }
    };

    write_raw(&mut mem, 0x2000, &old_thumb);
    write_raw(&mut mem, 0x2400, &old_thumb);

    let exec_block = |cpu: &mut Cpu, mem: &mut Memory, pc: u32| -> u32 {
        cpu.set_cpsr(0x30); // Thumb User mode
        cpu.set_reg(0, 0);
        cpu.set_reg(15, pc);
        let mut ticks = 20;
        assert!(matches!(cpu.run(mem, &mut ticks), CpuState::Svc(0x42)));
        cpu.reg(0)
    };

    // Prime JIT cache slots + fast_table at both 0x2000 and 0x2400.
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2000), 12);
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2400), 12);
    let epoch_before = mem.code_epoch();

    // Overwrite both code locations via raw JIT-style stores (code_epoch stays unchanged!).
    write_raw(&mut mem, 0x2000, &new_thumb);
    write_raw(&mut mem, 0x2400, &new_thumb);
    assert_eq!(mem.code_epoch(), epoch_before);

    // Explicit `mrc_clearCache(0x2000, 0x200)` covers 0x2000 directly; 0x2400 lies in the tail.
    cpu.invalidate_cache_range(&mut mem, 0x2000, 0x200);

    // Both must execute the newly written code (99 + 2 = 101), never stale cached blocks (12).
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2000), 101);
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2400), 101);

    // Zero-length flush must also invalidate cleanly.
    write_raw(&mut mem, 0x2000, &old_thumb);
    cpu.invalidate_cache_range(&mut mem, 0, 0);
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2000), 12);

    // `notify_memory_write` and `invalidate_if_code` (used on `mr_free`) must also evict JIT blocks.
    write_raw(&mut mem, 0x2000, &new_thumb);
    cpu.notify_memory_write(&mut mem, 0x2000, 8);
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2000), 101);

    write_raw(&mut mem, 0x2000, &old_thumb);
    cpu.invalidate_if_code(&mut mem, 0x2000, 16);
    assert_eq!(exec_block(&mut cpu, &mut mem, 0x2000), 12);
}

#[test]
fn co_page_data_writes_do_not_evict_or_bump_epoch_for_adjacent_jit_blocks() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
        }
    }
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let _guard = LockstepGuard;

    let mut mem = Memory::new();
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    {
        let crate::cpu::Backend::Interpreter(interpreter) = &mut cpu.backend else { unreachable!() };
        interpreter.jit.enable_test_oracle();
    }

    // Place a hot ARM block at 0x2000..0x2010 inside the same 4 KiB page as RW data at 0x2800.
    // This mirrors non-page-aligned `.ext` modules (`mpc/game.ext`, `opysfx/game.ext`) whose
    // code and heap/data share 4 KiB pages.
    let prog: [u32; 4] = [0xe280_0001, 0xe280_0002, 0xe280_0003, 0xef00_0042];
    for (i, w) in prog.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(0x2000 + i as u32 * 4), w);
    }
    // Simulate `mr_testCom(800)` loading the full `.ext` image covering `[0x2000..0x3000)`.
    cpu.invalidate_cache_range(&mut mem, 0x2000, 0x1000);

    let exec_block = |cpu: &mut Cpu, mem: &mut Memory| -> u32 {
        cpu.set_cpsr(0x10);
        cpu.set_reg(0, 0);
        cpu.set_reg(15, 0x2000);
        let mut ticks = 20;
        assert!(matches!(cpu.run(mem, &mut ticks), CpuState::Svc(0x42)));
        cpu.reg(0)
    };

    assert_eq!(exec_block(&mut cpu, &mut mem), 6);
    let epoch_after_prime = mem.code_epoch();
    let compiled_after_prime = {
        let crate::cpu::Backend::Interpreter(interpreter) = &cpu.backend else { unreachable!() };
        counter(&interpreter.jit, "compile")
    };
    assert_eq!(compiled_after_prime, 1);

    // Hammer the same 4 KiB page outside the compiled 32-byte line with both guest memory writes
    // (`mem.write` -> `note_write`) and host copy notifications (`notify_memory_write`, e.g. `mr_memcpy`).
    for i in 0..64u32 {
        let data_addr = 0x2800 + (i & 0x3c);
        mem.write(MutPtr::from_bits(data_addr), i);
        cpu.notify_memory_write(&mut mem, data_addr, 4);
    }

    assert_eq!(
        mem.code_epoch(),
        epoch_after_prime,
        "co-page data writes outside the compiled 32B line must not bump code_epoch"
    );
    assert_eq!(exec_block(&mut cpu, &mut mem), 6);
    let (compiled_after_writes, hits_after_writes) = {
        let crate::cpu::Backend::Interpreter(interpreter) = &cpu.backend else { unreachable!() };
        (
            counter(&interpreter.jit, "compile"),
            counter(&interpreter.jit, "hits"),
        )
    };
    assert_eq!(
        compiled_after_writes, compiled_after_prime,
        "co-page data writes must not evict or recompile adjacent JIT blocks"
    );
    assert!(hits_after_writes >= 1, "adjacent JIT block must stay hot in cache");
}

#[test]
fn exact_code_line_write_and_mr_free_evict_and_scrub_coverage() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
        }
    }
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let _guard = LockstepGuard;

    let mut mem = Memory::new();
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    {
        let crate::cpu::Backend::Interpreter(interpreter) = &mut cpu.backend else { unreachable!() };
        interpreter.jit.enable_test_oracle();
    }

    let write_arm = |mem: &mut Memory, base: u32, words: &[u32; 4]| {
        for (i, &w) in words.iter().enumerate() {
            mem.write(MutPtr::from_bits(base + i as u32 * 4), w);
        }
    };
    let prog_a: [u32; 4] = [0xe280_0001, 0xe280_0002, 0xe280_0003, 0xef00_0042]; // +6
    let prog_b: [u32; 4] = [0xe280_000a, 0xe280_000b, 0xe280_000c, 0xef00_0042]; // +33
    write_arm(&mut mem, 0x3000, &prog_a);

    let exec_block = |cpu: &mut Cpu, mem: &mut Memory| -> u32 {
        cpu.set_cpsr(0x10);
        cpu.set_reg(0, 0);
        cpu.set_reg(15, 0x3000);
        let mut ticks = 20;
        assert!(matches!(cpu.run(mem, &mut ticks), CpuState::Svc(0x42)));
        cpu.reg(0)
    };

    assert_eq!(exec_block(&mut cpu, &mut mem), 6);
    assert!(mem.has_code_in_range(0x3000, 12));

    // Overwrite an exact word inside the compiled block + notify_memory_write -> must evict!
    unsafe {
        let ptr = mem.raw_data_ptr_mut().add(0x3004);
        std::ptr::copy_nonoverlapping(0xe280_0020u32.to_le_bytes().as_ptr(), ptr, 4);
    }
    cpu.notify_memory_write(&mut mem, 0x3004, 4);
    assert_eq!(exec_block(&mut cpu, &mut mem), 1 + 0x20 + 3);

    // Now simulate unloading an `.ext` via `mr_free` -> `invalidate_if_code`:
    // both cached JIT blocks and `Memory::code_coverage` bits must be scrubbed so
    // subsequent backbuffer reuse (e.g. `opysfx` after `advbar.ext` unload) stops
    // bumping `code_epoch`.
    cpu.invalidate_if_code(&mut mem, 0x3000, 0x100);
    assert!(
        !mem.has_code_in_range(0x3000, 0x100),
        "mr_free / invalidate_if_code must clear code coverage on unloaded code"
    );
    let epoch_after_free = mem.code_epoch();
    write_arm(&mut mem, 0x3000, &prog_b);
    assert_eq!(
        mem.code_epoch(),
        epoch_after_free,
        "reusing freed former-code memory as data must not bump code_epoch"
    );
    assert_eq!(exec_block(&mut cpu, &mut mem), 33);
}

#[test]
fn jit_compiled_store_smc_closes_burst_and_self_modifying_loop_holes() {
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let mut mem = Memory::new();
    let mut cpu = cpu(true);

    // 1. Pre-compile Target block at 0x4020: ADD r0, r0, #1; ADD r0, r0, #2; SVC #0x42 (+3)
    let target_pc = 0x4020u32;
    for (i, w) in [0xe280_0001u32, 0xe280_0002, 0xef00_0042].into_iter().enumerate() {
        mem.write(MutPtr::from_bits(target_pc + i as u32 * 4), w);
    }
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(15, target_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 3);

    // 2. Writer block at 0x4000 overwrites 0x4020 via JIT-compiled STR (no mrc_clearCache!)
    //    with `ADD r0, r0, #100` (0xe280_0064) and branches straight to 0x4020 in the SAME burst!
    let writer_pc = 0x4000u32;
    let writer_prog: [u32; 3] = [
        0xe581_2000, // STR r2, [r1] (r1 = 0x4020, r2 = 0xe280_0064)
        0xe280_0000, // ADD r0, r0, #0 (NOP)
        0xea00_0004, // B   0x4020 (pc=0x4008, pc+8=0x4010, +0x10 => imm24 = 4)
    ];
    for (i, w) in writer_prog.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(writer_pc + i as u32 * 4), w);
    }
    let smc_before_target = counter(&cpu.jit, "smc");
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(1, target_pc);
    cpu.set_reg(2, 0xe280_0064); // ADD r0, r0, #100
    cpu.set_reg(15, writer_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 102, "JIT-store SMC must invalidate cached target before executing it");
    assert!(counter(&cpu.jit, "smc") > smc_before_target, "code-line JIT store must trigger SMC handler");

    // 3. Co-page data store (same 4 KiB page as compiled code at 0x5000, outside its 32B line!)
    //    must NOT trigger SMC, must NOT bump code_epoch, and must NOT break burst chaining!
    let data_writer_pc = 0x5000u32;
    let data_addr = 0x5100u32; // SAME 4 KiB page (0x5000..0x6000), different 32B line!
    for (i, w) in [0xe581_2000u32, 0xe280_0001, 0xef00_0042].into_iter().enumerate() {
        mem.write(MutPtr::from_bits(data_writer_pc + i as u32 * 4), w);
    }
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(1, data_addr);
    cpu.set_reg(2, 0x1234_5678);
    cpu.set_reg(15, data_writer_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    let epoch_after_first = mem.code_epoch();
    let smc_after_first = counter(&cpu.jit, "smc");
    // Run co-page data store a second time (already compiled) and verify ZERO SMC exits & epoch bumps!
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(1, data_addr);
    cpu.set_reg(2, 0x8765_4321);
    cpu.set_reg(15, data_writer_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(mem.code_epoch(), epoch_after_first, "co-page data JIT store must NOT bump code_epoch");
    assert_eq!(counter(&cpu.jit, "smc"), smc_after_first, "co-page data JIT store must NOT trigger SMC");
    assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(data_addr)), 0x8765_4321);

    // 3b. 12-register STMIA spanning 3 consecutive 32-byte lines (0x701c..0x704b: lines 0, 1, 2)
    //     where ONLY the middle 32-byte line (0x7020..0x703f) holds a compiled block MUST trigger SMC!
    let mid_target_pc = 0x7020u32;
    for (i, w) in [0xe280_0001u32, 0xe280_0002, 0xef00_0042].into_iter().enumerate() {
        mem.write(MutPtr::from_bits(mid_target_pc + i as u32 * 4), w);
    }
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(15, mid_target_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 3);

    let stm_writer_pc = 0x7400u32;
    // STMIA r9, {r0-r8, r10-r12} = 12 regs (48 bytes, span=47 > 32) at r9=0x701c -> writes 0x701c..0x704b
    // Overwrites 0x7020 (2nd word = r1) with ADD r0, r0, #55 (0xe280_0037)!
    let stm_prog: [u32; 3] = [
        0xe889_1dff, // STMIA r9, {r0-r8, r10-r12} (12 regs -> 3 lines: 0x7000, 0x7020, 0x7040)
        0xe3a0_0000, // MOV   r0, #0
        0xeaff_ff06, // B     0x7020 (pc=0x7408, pc+8=0x7410, -0x3f0 => -252 => 0xffff04? compute exact!)
    ];
    let b_off = ((mid_target_pc as i32 - (stm_writer_pc as i32 + 16)) >> 2) as u32 & 0x00ff_ffff;
    let stm_prog = [stm_prog[0], stm_prog[1], 0xea00_0000 | b_off];
    for (i, w) in stm_prog.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(stm_writer_pc + i as u32 * 4), w);
    }
    let smc_before_stm = counter(&cpu.jit, "smc");
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0xe1a0_0000); // word at 0x701c (line 0)
    cpu.set_reg(1, 0xe280_0037); // word at 0x7020 (middle line -> ADD r0, r0, #55)
    cpu.set_reg(2, 0xe280_0002); // word at 0x7024 (ADD r0, r0, #2)
    cpu.set_reg(3, 0xef00_0042); // word at 0x7028 (SVC #0x42)
    cpu.set_reg(9, 0x701c);
    cpu.set_reg(15, stm_writer_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 57, "12-reg STM middle-line SMC must invalidate cached block at 0x7020");
    assert!(counter(&cpu.jit, "smc") > smc_before_stm, "12-reg STM middle-line SMC must record smc exit");

    // 4. Self-modifying BackwardLoop: iteration 1 executes ADD r0, #1, overwrites itself with ADD r0, #10,
    //    decrements r3 from 2->1 and loops back; iteration 2 MUST execute ADD r0, #10 (total r0 = 11)!
    let loop_pc = 0x6000u32;
    let loop_prog: [u32; 5] = [
        0xe280_0001, // ADD  r0, r0, #1   (will be overwritten to ADD r0, r0, #10 = 0xe280_000a!)
        0xe581_2000, // STR  r2, [r1]     (r1 = 0x6000, r2 = 0xe280_000a)
        0xe253_3001, // SUBS r3, r3, #1
        0x1aff_fffb, // BNE  0x6000       (pc=0x600c, pc+8=0x6014, -0x14 => -5 = 0xfffffb)
        0xef00_0042, // SVC  #0x42
    ];
    for (i, w) in loop_prog.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(loop_pc + i as u32 * 4), w);
    }
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(1, loop_pc);
    cpu.set_reg(2, 0xe280_000a);
    cpu.set_reg(3, 2);
    cpu.set_reg(15, loop_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 11, "self-modifying BackwardLoop must exit & recompile on SMC store");
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
}

#[test]
fn mixed_code_data_line_quarantines_false_smc_while_real_smc_invalidates() {
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(true));
    let mut mem = Memory::new();
    let mut cpu = cpu(true);

    // Block starts at 0x8010 (line 0x400: 0x8000..0x801f) and extends 2 words into
    // line 0x401 (0x8020..0x803f), where hot global variable `g_var` lives at 0x802c!
    // 0x8010: ADD r0, r0, #1
    // 0x8014: ADD r0, r0, #2
    // 0x8018: ADD r0, r0, #3
    // 0x801c: ADD r0, r0, #4  <-- end of clean line 0x400!
    // 0x8020: STR r2, [r1]    <-- writes `g_var` at 0x802c (SAME 32B line 0x401, unchanged code!)
    // 0x8024: SVC #0x42
    let block_pc = 0x8010u32;
    let hot_global = 0x802cu32;
    let prog: [u32; 6] = [
        0xe280_0001,
        0xe280_0002,
        0xe280_0003,
        0xe280_0004,
        0xe581_2000,
        0xef00_0042,
    ];
    for (i, w) in prog.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(block_pc + i as u32 * 4), w);
    }

    // Run 30 iterations: after 3 unchanged hits on line 0x401, line 0x401 MUST be quarantined,
    // `0x8010..0x8020` recompiles cleanly bounded before 0x8020, and `smc` stops growing forever!
    for iter in 0..30u32 {
        cpu.set_cpsr(0x10);
        cpu.set_reg(0, 0);
        cpu.set_reg(1, hot_global);
        cpu.set_reg(2, 0x1000 + iter);
        cpu.set_reg(15, block_pc);
        let mut ticks = 200;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(cpu.reg(0), 10);
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(hot_global)), 0x1000 + iter);
    }
    let smc_total = counter(&cpu.jit, "smc");
    assert!(
        smc_total <= 4,
        "mixed code+data 32B line must be quarantined after 3 hits instead of storming (got smc={smc_total})"
    );
    assert_eq!(counter(&cpu.jit, "mismatch"), 0);

    // Genuine self-modifying overwrite on the surviving prefix `0x8014` via `[r3, #4]` (`line_reg == 12`!)
    // MUST still invalidate!
    let patcher_pc = 0x8100u32;
    let patcher2: [u32; 3] = [
        0xe583_2004, // STR r2, [r3, #4] (r3 = 0x8010 -> overwrites 0x8014 with ADD r0, r0, #50)
        0xe280_0000,
        0xea00_0000 | (((block_pc as i32 - (patcher_pc as i32 + 16)) >> 2) as u32 & 0x00ff_ffff),
    ];
    for (i, w) in patcher2.into_iter().enumerate() {
        mem.write(MutPtr::from_bits(patcher_pc + i as u32 * 4), w);
    }
    cpu.set_cpsr(0x10);
    cpu.set_reg(0, 0);
    cpu.set_reg(1, hot_global);
    cpu.set_reg(2, 0xe280_0032); // ADD r0, r0, #50
    cpu.set_reg(3, block_pc);
    cpu.set_reg(15, patcher_pc);
    let mut ticks = 200;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
    assert_eq!(cpu.reg(0), 1 + 50 + 3 + 4, "real SMC on prefix line 0x400 must still invalidate");
    assert_eq!(counter(&cpu.jit, "mismatch"), 0);
    super::engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(false));
}



