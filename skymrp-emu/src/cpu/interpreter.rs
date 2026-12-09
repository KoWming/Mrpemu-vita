/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use super::sampling::{PcSampler, SvcSampler};
use super::CpuState;
use crate::mem::{ConstPtr, Memory, MutPtr, LINEAR_MEMORY_SIZE};
use arm32_cpu::{reg, Cpu as ArmCpu, Memory as ArmMemory, Mode};

pub struct InterpreterCpu {
    cpu: ArmCpu,
    pub(crate) sampler: PcSampler,
    pub(crate) svc_sampler: SvcSampler,
    pub(crate) jit: super::jit::Engine,
    class_sampling: bool,
}

impl InterpreterCpu {
    pub fn new() -> Self {
        Self {
            cpu: ArmCpu::new(),
            sampler: PcSampler::default(),
            svc_sampler: SvcSampler::default(),
            jit: super::jit::Engine::default(),
            class_sampling: false,
        }
    }

    /// Sampling costs one predictable branch per instruction while disabled.
    pub(crate) fn enable_sampling(&mut self, enabled: bool) {
        self.sampler.enabled = enabled;
        self.svc_sampler.enabled = enabled;
    }

    pub(crate) fn enable_class_sampling(&mut self, enabled: bool) {
        self.class_sampling = enabled;
        self.cpu.enable_class_sampling(enabled);
    }

    pub(crate) fn class_counts(&self, thumb: bool) -> &[u32; 32] {
        self.cpu.class_counts(thumb)
    }

    pub fn reg(&self, index: usize) -> u32 {
        self.cpu.reg_get(Mode::User, index.try_into().unwrap())
    }

    pub fn set_reg(&mut self, index: usize, value: u32) {
        self.cpu
            .reg_set(Mode::User, index.try_into().unwrap(), value);
    }

    pub fn cpsr(&self) -> u32 {
        self.cpu.reg_get(Mode::User, reg::CPSR)
    }

    pub fn set_cpsr(&mut self, cpsr: u32) {
        self.cpu.reg_set(Mode::User, reg::CPSR, cpsr);
    }

    #[inline(always)]
    pub fn is_sampling(&self) -> bool {
        self.sampler.enabled || self.svc_sampler.enabled || self.class_sampling
    }

    fn svc(&mut self, mem: &Memory) -> Option<u32> {
        if !self.cpu.pending_svc() && (self.cpu.mode() != Mode::Supervisor || self.reg(reg::PC.into()) != 0x08) {
            return None;
        }

        let lr = self.cpu.reg_get(Mode::Supervisor, reg::LR);
        let spsr = self.cpu.reg_get(Mode::Supervisor, reg::SPSR);
        let svc = if let Some(imm) = self.cpu.take_pending_svc_imm() {
            imm
        } else if spsr & super::Cpu::CPSR_THUMB != 0 {
            let address = lr.checked_sub(2)?;
            if address > crate::mem::LINEAR_MEMORY_SIZE - 2 {
                self.cpu.set_pending_svc(false);
                return None;
            }
            let instruction = mem.read::<u16, false>(ConstPtr::from_bits(address));
            if instruction & 0xff00 != 0xdf00 {
                self.cpu.set_pending_svc(false);
                return None;
            }
            u32::from(instruction & 0xff)
        } else {
            let address = lr.checked_sub(4)? & !3;
            if address > crate::mem::LINEAR_MEMORY_SIZE - 4 {
                self.cpu.set_pending_svc(false);
                return None;
            }
            let instruction = mem.read::<u32, false>(ConstPtr::from_bits(address));
            if instruction & 0x0f00_0000 != 0x0f00_0000 {
                self.cpu.set_pending_svc(false);
                return None;
            }
            instruction & 0x00ff_ffff
        };

        self.cpu.set_pending_svc(false);
        self.set_cpsr(spsr);
        self.set_reg(reg::PC.into(), lr);
        Some(svc)
    }

    #[must_use]
    #[allow(dead_code)]
    pub fn run(&mut self, mem: &mut Memory, ticks: &mut u64) -> CpuState {
        self.run_batch(mem, ticks, 0)
    }

    #[must_use]
    pub fn run_batch(&mut self, mem: &mut Memory, ticks: &mut u64, min_tail_ticks: u64) -> CpuState {
        // Handle any pending SVC from entry or previous tick before starting execution.
        if self.cpu.pending_svc() || (self.cpu.mode() == Mode::Supervisor && self.reg(reg::PC.into()) == 0x08) {
            if let Some(svc) = self.svc(mem) {
                return CpuState::Svc(svc);
            }
        }

        while *ticks > min_tail_ticks {
            // Fast Thumb loop: with JIT acceleration
            if self.cpu.thumb_mode() {
                while *ticks > min_tail_ticks {
                    let pc = self.reg(15) & !1;
                    let cpsr = self.cpsr();
                    let sampling = self.sampler.enabled || self.svc_sampler.enabled || self.class_sampling;

                    if self.jit.enabled() && self.jit.can_attempt_thumb(cpsr, pc, *ticks, self.cpu.pending_svc(), sampling) {
                        if let Some((slot, _count, _end_pc)) = self.jit.prepare_thumb_execution(mem, pc, *ticks) {
                            #[cfg(test)]
                            super::jit::TEST_MEM_BASE.with(|c| c.set(mem.raw_data_ptr_mut()));
                            let mut context = super::jit::CpuContext {
                                cpsr,
                                mem_base: mem.raw_data_ptr_mut() as u32,
                                ticks_remaining: (*ticks).min(u32::MAX as u64) as u32,
                                ..Default::default()
                            };
                            {
                                let uregs = self.cpu.user_regs();
                                context.regs[..15].copy_from_slice(&uregs[..15]);
                                context.regs[15] = pc;
                            }
                            match self.jit.execute_burst_from_slot(slot, &mut context, true) {
                                Ok((ticks_used, _blocks)) => {
                                    {
                                        let uregs = self.cpu.user_regs_mut();
                                        uregs.copy_from_slice(&context.regs);
                                    }
                                    // Preserve NZCVQ flags AND Thumb bit (T = 0x20) from interworking BLX/BX/POP {pc}.
                                    let new_cpsr = (cpsr & !0xf800_0020) | (context.cpsr & 0xf800_0020);
                                    self.set_cpsr(new_cpsr);
                                    if context.svc_num != 0 {
                                        // A JIT-compiled store wrote to a 32-byte line containing cached code:
                                        // surgically evict only modified blocks and scrub their code_line_flags.
                                        self.jit.handle_smc_exit(mem, context.svc_num);
                                    }
                                    *ticks = ticks.saturating_sub(ticks_used);
                                    if !self.cpu.thumb_mode() {
                                        break;
                                    }
                                    continue;
                                }
                                Err(err) => {
                                    self.jit.disable_on_error(err);
                                }
                            }
                        }
                    }

                    if pc > LINEAR_MEMORY_SIZE - 2 {
                        log!(
                            "CPU fault: Thumb PC out of bounds pc={:#x} lr={:#x} sp={:#x} cpsr={:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x}",
                            pc,
                            self.reg(14),
                            self.reg(13),
                            cpsr,
                            self.reg(0),
                            self.reg(1),
                            self.reg(2),
                            self.reg(3),
                        );
                        return CpuState::UndefinedInstruction(pc);
                    }
                    if self.sampler.enabled {
                        self.sampler.record(pc, true);
                    }
                    let decoded = self.cpu.step(mem);
                    *ticks -= 1;

                    if !decoded {
                        return CpuState::UndefinedInstruction(self.reg(reg::PC.into()));
                    }

                    if self.cpu.pending_svc() {
                        if let Some(svc) = self.svc(mem) {
                            return CpuState::Svc(svc);
                        }
                        return CpuState::UndefinedInstruction(self.reg(reg::PC.into()));
                    }

                    // If an instruction switched mode from Thumb to ARM (e.g. BX), return to outer loop!
                    if !self.cpu.thumb_mode() {
                        break;
                    }
                }
                if *ticks <= min_tail_ticks { break; }
            }

            // ARM mode path
            let pc = self.reg(15);
            let cpsr = self.cpsr();
            let sampling = self.sampler.enabled || self.svc_sampler.enabled || self.class_sampling;

            if self.jit.enabled() && self.jit.can_attempt(cpsr, pc, *ticks, self.cpu.pending_svc(), sampling) {
                if let Some((slot, _count, _end_pc)) = self.jit.prepare_execution(mem, pc, *ticks) {
                    #[cfg(test)]
                    super::jit::TEST_MEM_BASE.with(|c| c.set(mem.raw_data_ptr_mut()));
                    let mut context = super::jit::CpuContext {
                        cpsr,
                        mem_base: mem.raw_data_ptr_mut() as u32,
                        ticks_remaining: (*ticks).min(u32::MAX as u64) as u32,
                        ..Default::default()
                    };
                    {
                        let uregs = self.cpu.user_regs();
                        context.regs[..15].copy_from_slice(&uregs[..15]);
                        context.regs[15] = pc;
                    }
                    match self.jit.execute_burst_from_slot(slot, &mut context, false) {
                        Ok((ticks_used, _blocks)) => {
                            {
                                let uregs = self.cpu.user_regs_mut();
                                uregs.copy_from_slice(&context.regs);
                            }
                            let new_cpsr = (cpsr & !0xf800_0020) | (context.cpsr & 0xf800_0020);
                            self.set_cpsr(new_cpsr);
                            if context.svc_num != 0 {
                                // A JIT-compiled store wrote to a 32-byte line containing cached code:
                                // surgically evict only modified blocks and scrub their code_line_flags.
                                self.jit.handle_smc_exit(mem, context.svc_num);
                            }
                            *ticks = ticks.saturating_sub(ticks_used);
                            continue;
                        }
                        Err(err) => {
                            self.jit.disable_on_error(err);
                        }
                    }
                }
            }

            if pc > LINEAR_MEMORY_SIZE - 4 {
                log!(
                    "CPU fault: ARM PC out of bounds pc={:#x} lr={:#x} sp={:#x} cpsr={:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x}",
                    pc,
                    self.reg(14),
                    self.reg(13),
                    cpsr,
                    self.reg(0),
                    self.reg(1),
                    self.reg(2),
                    self.reg(3),
                );
                return CpuState::UndefinedInstruction(pc);
            }
            if self.sampler.enabled {
                let pc = self.cpu.reg_get(Mode::User, reg::PC);
                self.sampler.record(pc, false);
            }
            let decoded = self.cpu.step(mem);
            *ticks -= 1;

            if !decoded {
                return CpuState::UndefinedInstruction(self.reg(reg::PC.into()));
            }

            // Exception-before-budget ordering: an SVC on the final tick still returns
            // to host. Only check when an actual exception occurred.
            if self.cpu.pending_svc() {
                if let Some(svc) = self.svc(mem) {
                    return CpuState::Svc(svc);
                }
                return CpuState::UndefinedInstruction(self.reg(reg::PC.into()));
            }
        }

        CpuState::Normal
    }
}

fn arm_condition_passed(condition: u32, cpsr: u32) -> bool {
    let n = cpsr & (1 << 31) != 0;
    let z = cpsr & (1 << 30) != 0;
    let c = cpsr & (1 << 29) != 0;
    let v = cpsr & (1 << 28) != 0;
    match condition {
        0 => z,
        1 => !z,
        2 => c,
        3 => !c,
        4 => n,
        5 => !n,
        6 => v,
        7 => !v,
        8 => c && !z,
        9 => !c || z,
        10 => n == v,
        11 => n != v,
        12 => !z && n == v,
        13 => z || n != v,
        14 => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "interpreter_smul_tests.rs"]
mod smul_tests;

#[cfg(test)]
#[path = "interpreter_smla_tests.rs"]
mod smla_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jit_oracle_pending_svc_precedes_zero_budget() {
        let mut mem = Memory::new();
        mem.write(MutPtr::from_bits(0x1000), 0xef00_0042u32);
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(0x10);
        cpu.set_reg(15, 0x1000);
        cpu.jit.enable_test_oracle();
        // Enter through a real interpreter exception, without run() consuming
        // the pending SVC, then test the next run's zero-budget entry ordering.
        assert!(cpu.cpu.step(&mut mem));
        assert!(cpu.cpu.pending_svc());
        let mut ticks = 0;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(ticks, 0);
        assert_eq!(cpu.reg(15), 0x1004);
        assert_eq!(cpu.cpsr(), 0x10);
        assert!(!cpu.cpu.pending_svc());
        assert!(cpu.jit.report().contains("blocks=0"));
    }

    #[test]
    fn executes_arm_arithmetic_and_svc() {
        let mut mem = Memory::new();
        let base = 0x1000;
        // mov r0, #40; add r0, r0, #2; svc #0x42
        for (i, instruction) in [0xe3a00028u32, 0xe2800002, 0xef000042].into_iter().enumerate() {
            mem.write(MutPtr::from_bits(base + i as u32 * 4), instruction);
        }
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(super::super::Cpu::CPSR_USER_MODE);
        cpu.set_reg(15, base);
        let mut ticks = 100;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(cpu.reg(0), 42);
        assert_eq!(cpu.reg(15), base + 12);
        assert_eq!(ticks, 97);
    }

    #[test]
    fn arm_conditional_svc_obeys_condition_and_last_tick() {
        let mut mem = Memory::new();
        let base = 0x1000;
        mem.write(MutPtr::from_bits(base), 0x0f000042u32); // SVCEQ #0x42
        mem.write(MutPtr::from_bits(base + 4), 0xe3a0002au32);
        for z in [0, 1 << 30] {
            let mut cpu = InterpreterCpu::new();
            let cpsr = super::super::Cpu::CPSR_USER_MODE | z;
            cpu.set_cpsr(cpsr);
            cpu.set_reg(15, base);
            let mut ticks = 1;
            let state = cpu.run(&mut mem, &mut ticks);
            assert!(if z == 0 { matches!(state, CpuState::Normal) }
                else { matches!(state, CpuState::Svc(0x42)) });
            assert_eq!(ticks, 0);
            assert_eq!(cpu.reg(15), base + 4);
            assert_eq!(cpu.cpsr(), cpsr);
            ticks = 1;
            assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
            assert_eq!(cpu.reg(0), 42);
            assert_eq!(cpu.reg(15), base + 8);
        }
    }

    #[test]
    fn arm_classifier_observes_modified_instruction_bytes() {
        let mut mem = Memory::new();
        let base = 0x1000;
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(super::super::Cpu::CPSR_USER_MODE);
        for (instruction, expected) in [(0xe3a00001u32, 1), (0xe2800002, 3)] {
            mem.write(MutPtr::from_bits(base), instruction);
            cpu.set_reg(15, base);
            let mut ticks = 1;
            assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
            assert_eq!(cpu.reg(0), expected);
            assert_eq!(cpu.reg(15), base + 4);
            assert_eq!(ticks, 0);
        }
    }

    #[test]
    fn thumb_svc_on_last_tick_returns_and_resumes() {
        let mut mem = Memory::new();
        let base = 0x1000;
        mem.write(MutPtr::from_bits(base), 0xdf42u16);
        mem.write(MutPtr::from_bits(base + 2), 0x202au16); // movs r0,#42
        let mut cpu = InterpreterCpu::new();
        let cpsr = super::super::Cpu::CPSR_USER_MODE | super::super::Cpu::CPSR_THUMB;
        cpu.set_cpsr(cpsr);
        cpu.set_reg(15, base);
        let mut ticks = 1;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(ticks, 0);
        assert_eq!(cpu.reg(15), base + 2);
        assert_eq!(cpu.cpsr(), cpsr);
        ticks = 1;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
        assert_eq!(cpu.reg(0), 42);
        assert_eq!(cpu.reg(15), base + 4);
        assert_eq!(ticks, 0);
    }

    #[test]
    fn thumb_classifier_observes_modified_instruction_bytes() {
        let mut mem = Memory::new();
        let base = 0x1000;
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(super::super::Cpu::CPSR_USER_MODE | super::super::Cpu::CPSR_THUMB);
        for (instruction, expected) in [(0x2001u16, 1), (0x3002, 3)] {
            mem.write(MutPtr::from_bits(base), instruction);
            cpu.set_reg(15, base);
            let mut ticks = 1;
            assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
            assert_eq!(cpu.reg(0), expected);
            assert_eq!(cpu.reg(15), base + 2);
            assert_eq!(ticks, 0);
        }
    }

    #[test]
    fn executes_thumb_arithmetic_and_svc() {
        let mut mem = Memory::new();
        let base = 0x1000;
        // movs r0, #40; adds r0, #2; svc #0x42
        for (i, instruction) in [0x2028u16, 0x3002, 0xdf42].into_iter().enumerate() {
            mem.write(MutPtr::from_bits(base + i as u32 * 2), instruction);
        }
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(super::super::Cpu::CPSR_USER_MODE | super::super::Cpu::CPSR_THUMB);
        cpu.set_reg(15, base);
        let mut ticks = 100;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(cpu.reg(0), 42);
        assert_eq!(cpu.reg(15), base + 6);
        assert_eq!(ticks, 97);
    }
}

impl ArmMemory for Memory {
    #[inline(always)]
    fn r8(&mut self, addr: u32) -> u8 {
        if addr < LINEAR_MEMORY_SIZE {
            unsafe { *self.as_ptr().add(addr as usize) }
        } else {
            0
        }
    }

    #[inline(always)]
    fn r16(&mut self, addr: u32) -> u16 {
        if addr <= LINEAR_MEMORY_SIZE - 2 {
            unsafe { (self.as_ptr().add(addr as usize) as *const u16).read_unaligned() }
        } else {
            0
        }
    }

    #[inline(always)]
    fn r32(&mut self, addr: u32) -> u32 {
        if addr <= LINEAR_MEMORY_SIZE - 4 {
            unsafe { (self.as_ptr().add(addr as usize) as *const u32).read_unaligned() }
        } else {
            0
        }
    }

    #[inline(always)]
    fn w8(&mut self, addr: u32, val: u8) {
        if addr < LINEAR_MEMORY_SIZE {
            self.note_write(addr, 1);
            unsafe { *self.raw_data_ptr_mut().add(addr as usize) = val; }
        }
    }

    #[inline(always)]
    fn w16(&mut self, addr: u32, val: u16) {
        if addr <= LINEAR_MEMORY_SIZE - 2 {
            self.note_write(addr, 2);
            unsafe { (self.raw_data_ptr_mut().add(addr as usize) as *mut u16).write_unaligned(val); }
        }
    }

    #[inline(always)]
    fn w32(&mut self, addr: u32, val: u32) {
        if addr <= LINEAR_MEMORY_SIZE - 4 {
            self.note_write(addr, 4);
            unsafe { (self.raw_data_ptr_mut().add(addr as usize) as *mut u32).write_unaligned(val); }
        }
    }
}

#[cfg(test)]
mod oob_and_interworking_tests {
    use super::*;

    #[test]
    fn oob_pc_traps_immediately_instead_of_nop_sliding() {
        let mut mem = Memory::new();
        let mut cpu = InterpreterCpu::new();
        cpu.set_cpsr(0x0000_0010); // ARM User mode
        cpu.set_reg(15, LINEAR_MEMORY_SIZE + 0x100);
        let mut ticks = 10_000;
        let state = cpu.run_batch(&mut mem, &mut ticks, 0);
        assert!(
            matches!(state, CpuState::UndefinedInstruction(pc) if pc == LINEAR_MEMORY_SIZE + 0x100),
            "ARM OOB PC must fault immediately, got {state:?}"
        );
        assert_eq!(ticks, 10_000, "ARM OOB PC must not burn ticks");

        cpu.set_cpsr(0x0000_0030); // Thumb User mode
        cpu.set_reg(15, LINEAR_MEMORY_SIZE + 0x200);
        let state = cpu.run_batch(&mut mem, &mut ticks, 0);
        assert!(
            matches!(state, CpuState::UndefinedInstruction(pc) if pc == LINEAR_MEMORY_SIZE + 0x200),
            "Thumb OOB PC must fault immediately, got {state:?}"
        );
        assert_eq!(ticks, 10_000, "Thumb OOB PC must not burn ticks");
    }

    #[test]
    fn arm_mov_pc_lr_interworks_to_thumb_and_aligns_arm() {
        let mut mem = Memory::new();
        let mut cpu = InterpreterCpu::new();
        // 0x1000: MOV pc, lr (0xe1a0_f00e)
        mem.write(MutPtr::from_bits(0x1000), 0xe1a0_f00eu32);
        // 0x2000: Thumb MOVS r0, #7 (0x2007)
        mem.write(MutPtr::from_bits(0x2000), 0x2007u16);

        cpu.set_cpsr(0x0000_0010); // ARM
        cpu.set_reg(14, 0x2001); // Thumb return address
        cpu.set_reg(15, 0x1000);
        let mut ticks = 2;
        let state = cpu.run_batch(&mut mem, &mut ticks, 0);
        assert!(matches!(state, CpuState::Normal));
        assert_eq!(cpu.cpsr() & 0x20, 0x20, "MOV pc, lr with bit0=1 must enter Thumb");
        assert_eq!(cpu.reg(0), 7, "Thumb instruction at 0x2000 must execute cleanly");
        assert_eq!(cpu.reg(15), 0x2002);

        // Even target with bit1=1 (0x2002) must stay ARM and clear bit1 to 0x2000.
        cpu.set_cpsr(0x0000_0010);
        cpu.set_reg(14, 0x2002);
        cpu.set_reg(15, 0x1000);
        let mut ticks = 1;
        let state = cpu.run_batch(&mut mem, &mut ticks, 0);
        assert!(matches!(state, CpuState::Normal));
        assert_eq!(cpu.cpsr() & 0x20, 0, "MOV pc, lr with bit0=0 must stay ARM");
        assert_eq!(cpu.reg(15), 0x2000, "ARM PC must be 4-byte aligned");
    }
}
