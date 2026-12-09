/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::abi::GuestFunction;
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
use crate::mem::{ConstPtr, MutPtr, Ptr, SafeRead, SafeWrite};
use crate::mem::{GuestUSize, Memory, LINEAR_MEMORY_SIZE};
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
use crate::mem::PAGE_SIZE;
use std::fmt::Write as _;

mod interpreter;
pub(crate) mod sampling;
pub mod jit;
use interpreter::InterpreterCpu;

// Import functions from C++
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
use skymrp_dynarmic_wrapper::*;

type VAddr = u32;

#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
fn skymrp_cpu_read_impl<T: SafeRead + Default>(
    mem: *mut skymrp_Memory,
    addr: VAddr,
    error: *mut bool,
) -> T {
    // TODO: Disable this in debug mode?
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mem = unsafe { &mut *mem.cast::<Memory>() };
        let ptr: ConstPtr<T> = Ptr::from_bits(addr);
        mem.read(ptr)
    }));
    unsafe {
        error.write(res.is_err());
    }
    res.unwrap_or_default()
}

#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
fn skymrp_cpu_write_impl<T: SafeWrite>(mem: *mut skymrp_Memory, addr: VAddr, value: T) -> bool {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mem = unsafe { &mut *mem.cast::<Memory>() };
        let ptr: MutPtr<T> = Ptr::from_bits(addr);
        mem.write(ptr, value)
    }));
    res.is_err()
}

// Export functions for use by C++
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_read_u8(mem: *mut skymrp_Memory, addr: VAddr, error: *mut bool) -> u8 {
    skymrp_cpu_read_impl(mem, addr, error)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_read_u16(mem: *mut skymrp_Memory, addr: VAddr, error: *mut bool) -> u16 {
    skymrp_cpu_read_impl(mem, addr, error)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_read_u32(mem: *mut skymrp_Memory, addr: VAddr, error: *mut bool) -> u32 {
    skymrp_cpu_read_impl(mem, addr, error)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_read_u64(mem: *mut skymrp_Memory, addr: VAddr, error: *mut bool) -> u64 {
    skymrp_cpu_read_impl(mem, addr, error)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_write_u8(mem: *mut skymrp_Memory, addr: VAddr, value: u8) -> bool {
    skymrp_cpu_write_impl(mem, addr, value)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_write_u16(mem: *mut skymrp_Memory, addr: VAddr, value: u16) -> bool {
    skymrp_cpu_write_impl(mem, addr, value)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_write_u32(mem: *mut skymrp_Memory, addr: VAddr, value: u32) -> bool {
    skymrp_cpu_write_impl(mem, addr, value)
}
#[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[no_mangle]
extern "C" fn skymrp_cpu_write_u64(mem: *mut skymrp_Memory, addr: VAddr, value: u64) -> bool {
    skymrp_cpu_write_impl(mem, addr, value)
}

pub struct Cpu {
    backend: Backend,
    #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
    executable_pages: Vec<bool>,
}

enum Backend {
    #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
    Dynarmic(*mut skymrp_DynarmicWrapper),
    Interpreter(InterpreterCpu),
}

#[derive(Clone, Copy)]
pub enum CpuBackend {
    #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
    Dynarmic,
    Interpreter,
}

impl Drop for Cpu {
    fn drop(&mut self) {
        #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
        if let Backend::Dynarmic(dynarmic_wrapper) = self.backend {
            unsafe { skymrp_DynarmicWrapper_delete(dynarmic_wrapper) }
        }
    }
}

/// Why CPU execution ended.
#[derive(Debug)]
pub enum CpuState {
    /// Execution halted due to using up all remaining ticks.
    Normal,
    /// SVC instruction encountered.
    Svc(u32),
    /// Undefined instruction encountered (or branch to null on game exit).
    UndefinedInstruction(u32),
}

impl Cpu {
    /// The register number of the stack pointer.
    pub const SP: usize = 13;
    /// The register number of the link register.
    #[allow(unused)]
    pub const LR: usize = 14;
    /// The register number of the program counter.
    pub const PC: usize = 15;
    /// When this bit is set in CPSR, the CPU is in Thumb mode.
    pub const CPSR_THUMB: u32 = 0x00000020;

    /// When this bit is set in CPSR, the CPU is in user mode.
    pub const CPSR_USER_MODE: u32 = 0x00000010;

    pub fn new(backend: CpuBackend) -> Cpu {
        let backend = match backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            CpuBackend::Dynarmic => Backend::Dynarmic(unsafe { skymrp_DynarmicWrapper_new() }),
            CpuBackend::Interpreter => Backend::Interpreter(InterpreterCpu::new()),
        };
        Cpu {
            backend,
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            executable_pages: vec![false; (LINEAR_MEMORY_SIZE / PAGE_SIZE) as usize],
        }
    }

    /// Opt in to restricted ARM User-mode ALU execution on Vita only. Default
    /// is OFF; any VM/API error permanently disables this engine. Sampling
    /// bypasses JIT so instruction and PC profiles remain complete.
    /// Returns the same status/counters/error string as `jit_report`.
    pub fn set_jit_enabled(&mut self, enabled: bool) -> String {
        match &mut self.backend {
            Backend::Interpreter(cpu) => cpu.jit.set_enabled(enabled),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => "jit enabled=false backend=dynarmic error=restricted-backend-unavailable".into(),
        }
    }

    /// Variant that reuses an untouched guest `Memory` buffer for the one-time
    /// native selfcheck so Vita avoids allocating a second simultaneous 24 MiB block.
    pub fn set_jit_enabled_with_mem(&mut self, enabled: bool, mem: &mut Memory) -> String {
        match &mut self.backend {
            Backend::Interpreter(cpu) => cpu.jit.set_enabled_with_mem(enabled, Some(mem)),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => {
                let _ = mem;
                "jit enabled=false backend=dynarmic error=restricted-backend-unavailable".into()
            }
        }
    }

    /// Aggregated restricted-JIT execution/cache/fallback statistics and error.
    pub fn jit_report(&self) -> String {
        match &self.backend {
            Backend::Interpreter(cpu) => cpu.jit.report(),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => "jit enabled=false backend=dynarmic error=restricted-backend-unavailable".into(),
        }
    }

    pub fn jit_enabled(&self) -> bool {
        match &self.backend {
            Backend::Interpreter(cpu) => cpu.jit.enabled(),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => true,
        }
    }

    /// Enable the opt-in PC/mode sampler (interpreter backend only).
    /// Enable the opt-in instruction-class histogram.
    pub fn enable_class_sampling(&mut self, enabled: bool) {
        if let Backend::Interpreter(cpu) = &mut self.backend {
            cpu.enable_class_sampling(enabled);
        }
    }

    /// Diagnostic summary of dispatched instruction classes for whichever
    /// instruction set dominated, with names resolved from the fork's tables.
    pub fn class_report(&self, limit: usize) -> String {
        let Backend::Interpreter(cpu) = &self.backend else { return String::new() };
        let thumb = cpu.sampler.thumb > cpu.sampler.arm;
        let counts = cpu.class_counts(thumb);
        let total: u64 = counts.iter().map(|count| u64::from(*count)).sum();
        if total == 0 {
            return String::new();
        }
        // Numeric class indices keep the string tables out of the binary; the
        // mapping is the decoder enum order, documented in perf-00.28.md.
        let mut line = format!(
            "perf classes isa={} sampled={total} top=",
            if thumb { "thumb" } else { "arm" }
        );
        // Repeated maximum scan: no allocation, no sort, and the tables stay
        // out of the binary (indices map to the decoder enum order).
        let mut used = [false; 32];
        for slot in 0..limit {
            let mut best = usize::MAX;
            for (class, count) in counts.iter().enumerate() {
                if *count != 0 && !used[class] && (best == usize::MAX || *count > counts[best]) {
                    best = class;
                }
            }
            let Some(class) = (best != usize::MAX).then_some(best) else { break };
            used[class] = true;
            if slot != 0 {
                line.push(',');
            }
            let _ = write!(line, "c{class}:{:.2}%", f64::from(counts[class]) / total as f64 * 100.0);
        }
        line
    }

    /// Enable the opt-in per-SVC histogram.
    pub fn enable_svc_sampling(&mut self, enabled: bool) {
        if let Backend::Interpreter(cpu) = &mut self.backend {
            cpu.svc_sampler.enabled = enabled;
        }
    }

    /// Count one dispatched SVC (no-op unless sampling is enabled).
    #[inline]
    pub fn record_svc(&mut self, svc: u32) {
        if let Backend::Interpreter(cpu) = &mut self.backend {
            cpu.svc_sampler.record(svc);
        }
    }

    /// Diagnostic summary of host API call frequencies.
    pub fn svc_report(&self, limit: usize) -> String {
        match &self.backend {
            Backend::Interpreter(cpu) => cpu.svc_sampler.report(limit),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => String::new(),
        }
    }

    pub fn enable_pc_sampling(&mut self, enabled: bool) {
        if let Backend::Interpreter(cpu) = &mut self.backend {
            cpu.enable_sampling(enabled);
        }
    }

    #[inline(always)]
    pub fn is_sampling(&self) -> bool {
        match &self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => false,
            Backend::Interpreter(cpu) => cpu.is_sampling(),
        }
    }

    /// Diagnostic summary of sampled guest addresses; empty when nothing was
    /// sampled or the backend does not support it.
    pub fn pc_hotspots(&self, limit: usize) -> String {
        match &self.backend {
            Backend::Interpreter(cpu) => cpu.sampler.report(limit),
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(_) => String::new(),
        }
    }

    pub fn reg(&self, index: usize) -> u32 {
        assert!(index < 16);
        match &self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => unsafe {
                *skymrp_DynarmicWrapper_regs_const(*dynarmic_wrapper).add(index)
            },
            Backend::Interpreter(cpu) => cpu.reg(index),
        }
    }

    pub fn set_reg(&mut self, index: usize, value: u32) {
        assert!(index < 16);
        match &mut self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => unsafe {
                *skymrp_DynarmicWrapper_regs_mut(*dynarmic_wrapper).add(index) = value;
            },
            Backend::Interpreter(cpu) => cpu.set_reg(index, value),
        }
    }

    pub fn dump_regs(&self) {
        for row in 0..4 {
            for col in 0..4 {
                let reg_idx = row * 4 + col;
                match reg_idx {
                    Self::SP => eprint!("\t SP: "),
                    Self::LR => eprint!("\t LR: "),
                    Self::PC => eprint!("\t PC: "),
                    _ if reg_idx <= 9 => eprint!("\t R{}: ", reg_idx),
                    _ => eprint!("\tR{}: ", reg_idx),
                };
                eprint!("{:#010x}", self.reg(reg_idx));
            }
            eprintln!();
        }
    }

    pub fn cpsr(&self) -> u32 {
        match &self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => unsafe {
                skymrp_DynarmicWrapper_cpsr(*dynarmic_wrapper)
            },
            Backend::Interpreter(cpu) => cpu.cpsr(),
        }
    }

    pub fn set_cpsr(&mut self, cpsr: u32) {
        match &mut self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => unsafe {
                skymrp_DynarmicWrapper_set_cpsr(*dynarmic_wrapper, cpsr)
            },
            Backend::Interpreter(cpu) => cpu.set_cpsr(cpsr),
        }
    }

    pub fn clear_cache(&mut self, mem: &mut Memory) {
        if let Backend::Interpreter(cpu) = &mut self.backend {
            cpu.jit.clear();
            mem.clear_code_pages();
        }
        #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
        if let Backend::Dynarmic(dynarmic_wrapper) = self.backend {
            let _ = mem;
            unsafe { skymrp_DynarmicWrapper_clear_cache(dynarmic_wrapper) }
        }
    }

    pub fn invalidate_cache_range(&mut self, mem: &mut Memory, start_address: VAddr, length: usize) {
        match &mut self.backend {
            Backend::Interpreter(cpu) => {
                cpu.jit.invalidate_range(Some(mem), start_address, length);
            }
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => {
                let _ = mem;
                if length != 0 && start_address < LINEAR_MEMORY_SIZE {
                    let size = length.min(u32::MAX as usize) as u32;
                    let end = start_address.saturating_add(size).min(LINEAR_MEMORY_SIZE);
                    let first_page = (start_address / PAGE_SIZE) as usize;
                    let last_page = ((end - 1) / PAGE_SIZE) as usize;
                    self.executable_pages[first_page..=last_page].fill(true);
                }
                unsafe {
                    skymrp_DynarmicWrapper_invalidate_cache_range(
                        *dynarmic_wrapper,
                        start_address,
                        length,
                    )
                }
            }
        }
    }

    /// Notify the CPU backend after host code writes guest memory.
    /// JIT backends invalidate only translated blocks actually overlapping `[start, start + size)`.
    pub fn notify_memory_write(&mut self, mem: &mut Memory, start: VAddr, size: GuestUSize) {
        if size == 0 || start >= LINEAR_MEMORY_SIZE {
            return;
        }

        match &mut self.backend {
            Backend::Interpreter(cpu) => {
                cpu.jit.invalidate_written_range(Some(mem), start, size);
            }
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => {
                let _ = mem;
                let end = start.saturating_add(size).min(LINEAR_MEMORY_SIZE);
                let first_page = (start / PAGE_SIZE) as usize;
                let last_page = ((end - 1) / PAGE_SIZE) as usize;
                if self.executable_pages[first_page..=last_page]
                    .iter()
                    .any(|executable| *executable)
                {
                    let page_start = first_page as VAddr * PAGE_SIZE;
                    let page_end = (last_page as VAddr + 1) * PAGE_SIZE;
                    unsafe {
                        skymrp_DynarmicWrapper_invalidate_cache_range(
                            *dynarmic_wrapper,
                            page_start,
                            (page_end - page_start) as usize,
                        )
                    }
                }
            }
        }
    }

    /// Evict JIT blocks overlapping `[start, start + size)` if that range intersects any
    /// 32-byte line known to hold JIT-compiled code (e.g. when `mr_free` releases a
    /// dynamically unloaded `.ext` plugin that may be overwritten by guest `inflate`).
    pub fn invalidate_if_code(&mut self, mem: &mut Memory, start: VAddr, size: GuestUSize) {
        if size == 0 || start >= LINEAR_MEMORY_SIZE {
            return;
        }
        match &mut self.backend {
            Backend::Interpreter(cpu) => {
                cpu.jit.invalidate_written_range(Some(mem), start, size);
            }
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => {
                let end = start.saturating_add(size).min(LINEAR_MEMORY_SIZE);
                let first_page = (start / PAGE_SIZE) as usize;
                let last_page = ((end - 1) / PAGE_SIZE) as usize;
                let touches_exec = mem.has_code_in_range(start, size)
                    || self.executable_pages[first_page..=last_page]
                        .iter()
                        .any(|executable| *executable);
                if touches_exec {
                    mem.bump_code_epoch();
                    unsafe {
                        skymrp_DynarmicWrapper_invalidate_cache_range(
                            *dynarmic_wrapper,
                            start,
                            (end - start) as usize,
                        )
                    }
                }
            }
        }
    }

    /// Get PC with the Thumb bit appropriately set.
    pub fn pc_with_thumb_bit(&self) -> GuestFunction {
        let pc = self.reg(Self::PC);
        let thumb = (self.cpsr() & Self::CPSR_THUMB) == Self::CPSR_THUMB;
        GuestFunction::from_addr_and_thumb_flag(pc, thumb)
    }

    /// Set PC and the Thumb flag for executing a guest function. Note that this
    /// does not touch LR.
    pub fn branch(&mut self, new_pc: GuestFunction) {
        let pc = new_pc.addr_without_thumb_bit();
        let aligned_pc = if new_pc.is_thumb() { pc } else { pc & !3 };
        self.set_reg(Self::PC, aligned_pc);
        let cpsr_without_thumb = self.cpsr() & (!Self::CPSR_THUMB);
        self.set_cpsr(cpsr_without_thumb | ((new_pc.is_thumb() as u32) * Self::CPSR_THUMB))
    }

    /// Set the PC and Thumb flag (like [Self::branch]), but also set the LR,
    /// and return the original PC and LR.
    pub fn branch_with_link(
        &mut self,
        new_pc: GuestFunction,
        new_lr: GuestFunction,
    ) -> (GuestFunction, GuestFunction) {
        let old_pc = self.pc_with_thumb_bit();
        let old_lr = GuestFunction::from_addr_with_thumb_bit(self.reg(Self::LR));
        self.branch(new_pc);
        self.set_reg(Self::LR, new_lr.addr_with_thumb_bit());
        (old_pc, old_lr)
    }

    /// Execute up to the remaining instruction budget. The decrease in `ticks`
    /// counts actual guest steps, including an SVC even on the final tick.
    /// Host syscall dispatch is outside this method and consumes no ticks.
    #[must_use]
    pub fn run(&mut self, mem: &mut Memory, ticks: &mut u64) -> CpuState {
        self.run_batch(mem, ticks, 0)
    }

    /// Like [`Self::run`], but allows `InterpreterCpu` to return `CpuState::Normal`
    /// once `*ticks <= min_tail_ticks` so `Environment` can replenish its batch budget
    /// before native JIT bursts fall below `MAX_BLOCK_INSTRUCTIONS` (64).
    #[must_use]
    pub fn run_batch(&mut self, mem: &mut Memory, ticks: &mut u64, min_tail_ticks: u64) -> CpuState {
        match &mut self.backend {
            #[cfg(all(feature = "dynarmic", not(feature = "embedded"), any(target_arch = "x86_64", target_arch = "aarch64")))]
            Backend::Dynarmic(dynarmic_wrapper) => unsafe {
                let res = skymrp_DynarmicWrapper_run(
                    *dynarmic_wrapper,
                    mem as *mut Memory as *mut skymrp_Memory,
                    ticks,
                );
                match res {
                    -1 => {
                        assert!(*ticks == 0);
                        CpuState::Normal
                    }
                    -2 => {
                        panic!("Memory error during CPU execution!");
                    }
                    _ if res < -1 => panic!("Unexpected CPU execution result"),
                    svc => CpuState::Svc(svc as u32),
                }
            },
            Backend::Interpreter(cpu) => cpu.run_batch(mem, ticks, min_tail_ticks),
        }
    }
}
