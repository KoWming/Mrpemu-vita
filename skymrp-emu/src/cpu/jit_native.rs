//! Vita-only VM owner. No host substitute exists in this module.
//! Allocation and domain access remain on one thread (!Send + !Sync). The
//! process guard covers every instance of this backend; other VM users must
//! coordinate with it rather than opening the process domain independently.
use super::{CpuContext, FastLookupEntry, CACHE_SLOTS, SLOT_BYTES};
#[cfg(not(test))]
use std::sync::Mutex;
use std::{ffi::c_void, marker::PhantomData, ptr, rc::Rc, sync::atomic::{AtomicBool, Ordering}};

#[cfg(test)]
#[path = "jit_native_tests.rs"]
mod tests;
#[cfg(test)]
use tests::*;

static DOMAIN_OWNED: AtomicBool = AtomicBool::new(false);
/// Reusable process-wide VM block (uid, base) on PS Vita.
/// `sceKernelAllocMemBlockForVM` memory is process-wide while `sceKernelOpenVMDomain`
/// / `sceKernelCloseVMDomain` control per-thread DACR access, so we always close on
/// the old worker thread and re-open on the new worker thread.
#[cfg(not(test))]
static VM_POOL: Mutex<Option<(i32, usize)>> = Mutex::new(None);
const MIB: usize = 1024 * 1024;
pub(super) const VM_SIZE: usize = 8 * MIB;
const _: () = assert!(CACHE_SLOTS * SLOT_BYTES <= VM_SIZE);
const _: () = assert!(std::mem::size_of::<FastLookupEntry>() == 8);

// Leave archive resolution to the final Vita link (SDK supplies its -L path),
// rather than trying to bundle the SDK archive while compiling this rlib.
#[cfg(not(test))]
#[link(name = "SceSysmem_stub", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn sceKernelAllocMemBlockForVM(name: *const u8, size: u32) -> i32;
    fn sceKernelGetMemBlockBase(uid: i32, base: *mut *mut c_void) -> i32;
    fn sceKernelOpenVMDomain() -> i32;
    fn sceKernelSyncVMDomain(uid: i32, base: *mut c_void, size: u32) -> i32;
    fn sceKernelCloseVMDomain() -> i32;
    fn sceKernelFreeMemBlockForVM(uid: i32) -> i32;
    fn skymrp_jit_execute_burst(
        ctx: *mut CpuContext,
        first_code: *const u8,
        fast_table: *const FastLookupEntry,
        is_thumb: u32,
    ) -> u32;
}

// Native ARMv7 burst dispatcher.
// Keeps guest r0-r9 live in hardware registers across consecutive compiled blocks
// using an L2-resident direct-mapped FastLookupEntry table (16,384 entries, 128 KiB)
// with ZERO VM code patching and ZERO extra sceKernelSyncVMDomain calls.
// Every compiled block self-accounts ctx.ticks_remaining -= L, writes ctx.regs[15],
// and returns with r12 = even next_pc (chainable) or odd sentinel (mode-switch exit).
// Passing fast_table == NULL executes exactly 1 block (single-block / selfcheck mode).
#[cfg(not(test))]
core::arch::global_asm!(r#"
.syntax unified
.arm
.text
.align 2
.global skymrp_jit_execute_burst
.type skymrp_jit_execute_burst, %function
skymrp_jit_execute_burst:
    push {r4-r12, lr}
    mrs r12, APSR
    sub sp, sp, #24
    str r2, [sp, #0]            @ fast_table (NULL => single-block mode)
    str r3, [sp, #4]            @ is_thumb (0 or 1)
    str r12, [sp, #8]           @ saved host APSR
    mov r12, #1
    str r12, [sp, #20]          @ blocks_executed = 1
    mov r10, r0                 @ r10 = ctx
    ldr r11, [r10, #72]         @ r11 = mem_base
    mov r12, r1                 @ r12 = first_code
    ldr r0, [r10, #64]          @ guest cpsr
    msr APSR_nzcvq, r0
    ldmia r10, {r0-r9}
    blx r12

.Ljit_dispatch:
    @ Capture guest NZCVQ into host stack slot [sp, #12] without touching r0-r9 or ctx.scratch.
    mrs lr, APSR
    str lr, [sp, #12]
    @ NULL fast_table means single-block mode (selfcheck / single-slot execute).
    ldr lr, [sp, #0]
    cmp lr, #0
    beq .Ljit_exit_burst
    @ Spill r0 to L1 stack slot while probing fast_table & tick budget (>= max_block 64).
    str r0, [sp, #16]
    ldr r0, [r10, #68]          @ ctx.ticks_remaining
    cmp r0, #64
    blo .Ljit_exit_restore_r0
    ldr r0, [r10, #80]          @ ctx.svc_num == JIT-store SMC dirty flag
    cmp r0, #0
    bne .Ljit_exit_restore_r0
    tst r12, #1
    beq .Ljit_same_mode
    @ Interworking transition (Thumb <-> ARM) or unaligned MOV pc, Rm:
    @ Reload exact next_pc from ctx.regs[15] and updated CPSR.T into [sp, #4].
    ldr r12, [r10, #60]         @ ctx.regs[15]
    tst r12, #1
    bne .Ljit_exit_restore_r0
    ldr r0, [r10, #64]          @ ctx.cpsr
    ubfx r0, r0, #5, #1         @ r0 = (ctx.cpsr >> 5) & 1 (new is_thumb)
    str r0, [sp, #4]
    b .Ljit_have_mode
.Ljit_same_mode:
    ldr r0, [sp, #4]            @ is_thumb (0 or 1)
.Ljit_have_mode:
    orr r0, r12, r0             @ r0 = expected tag = (next_pc & !1) | is_thumb
    eor r12, r0, r0, lsr #1
    eor r12, r12, r0, lsr #15
    ubfx r12, r12, #1, #14      @ r12 = fast_index(tag) in 0..16384
    add r12, lr, r12, lsl #3    @ r12 = &fast_table[idx]
    ldr lr, [r12, #0]           @ entry.tag
    cmp lr, r0
    bne .Ljit_exit_restore_r0
    ldr r12, [r12, #4]          @ entry.code_ptr
    cmp r12, #0
    beq .Ljit_exit_restore_r0
    @ Record chained block hit, restore r0 & guest APSR, jump straight to next native block.
    ldr r0, [sp, #20]
    add r0, r0, #1
    str r0, [sp, #20]
    ldr r0, [sp, #16]
    ldr lr, [sp, #12]
    msr APSR_nzcvq, lr
    blx r12
    b .Ljit_dispatch

.Ljit_exit_restore_r0:
    ldr r0, [sp, #16]
.Ljit_exit_burst:
    stmia r10, {r0-r9}
    @ Merge guest NZCVQ from [sp, #12] into ctx.cpsr while preserving any T-bit change.
    ldr r12, [sp, #12]
    and r12, r12, #0xf8000000
    ldr r0, [r10, #64]
    bic r0, r0, #0xf8000000
    orr r0, r0, r12
    str r0, [r10, #64]
    ldr r0, [sp, #20]           @ return blocks_executed
    ldr r12, [sp, #8]           @ restore host APSR
    msr APSR_nzcvq, r12
    add sp, sp, #24
    pop {r4-r12, lr}
    bx lr
.size skymrp_jit_execute_burst, .-skymrp_jit_execute_burst
"#, options(raw));

fn check(api: &str, rc: i32) -> Result<(), String> {
    if rc < 0 { Err(format!("{api} rc=0x{:08x}", rc as u32)) } else { Ok(()) }
}

pub(super) struct Native {
    uid: i32,
    base: *mut u8,
    opened: bool,
    owns_guard: bool,
    readback_verified: bool,
    published: Box<[bool]>,
    _single_thread: PhantomData<Rc<()>>,
}
impl Native {
    pub(super) fn allocate() -> Result<Self, String> {
        DOMAIN_OWNED.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "VM domain already owned or poisoned".to_string())?;
        let mut vm = Self { uid: -1, base: ptr::null_mut(), opened: false,
            owns_guard: true, readback_verified: false,
            published: vec![false; CACHE_SLOTS].into_boxed_slice(), _single_thread: PhantomData };
        let result: Result<(), String> = (|| {
            #[cfg(not(test))]
            let reused = VM_POOL.lock().ok().and_then(|mut g| g.take());
            #[cfg(test)]
            let reused: Option<(i32, usize)> = None;

            if let Some((uid, base_addr)) = reused {
                vm.uid = uid;
                vm.base = base_addr as *mut u8;
            } else {
                vm.uid = unsafe { sceKernelAllocMemBlockForVM(b"SkyMrpJit\0".as_ptr(), VM_SIZE as u32) };
                check("AllocMemBlockForVM", vm.uid)?;
                let mut base = ptr::null_mut();
                check("GetMemBlockBase", unsafe { sceKernelGetMemBlockBase(vm.uid, &mut base) })?;
                if base.is_null() || base as usize & 3 != 0 { return Err("invalid VM base".into()); }
                vm.base = base.cast();
            }
            check("OpenVMDomain", unsafe { sceKernelOpenVMDomain() })?;
            vm.opened = true;
            Ok(())
        })();
        if let Err(error) = result {
            let cleanup = vm.cleanup();
            return Err(format!("{error}; cleanup={cleanup:?}"));
        }
        Ok(vm)
    }

    pub(super) fn install(&mut self, slot: usize, words: &[u32]) -> Result<(), String> {
        if slot >= CACHE_SLOTS { return Err("invalid cache slot".into()); }
        self.published[slot] = false;
        if !self.opened || words.is_empty() || words.len() > SLOT_BYTES / 4 {
            return Err("invalid VM image/state".into());
        }
        // Fixed disjoint per-slot storage; no entry pointer escapes this owner.
        let address = unsafe { self.base.add(slot * SLOT_BYTES) };
        unsafe { ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), address, words.len() * 4); }
        if !self.readback_verified {
            if unsafe { std::slice::from_raw_parts(address.cast::<u32>(), words.len()) } != words {
                return Err("VM write/readback mismatch".into());
            }
            self.readback_verified = true;
        }
        let sync_bytes = (((words.len() * 4) + 31) & !31).min(SLOT_BYTES) as u32;
        check("SyncVMDomain", unsafe { sceKernelSyncVMDomain(self.uid, address.cast(), sync_bytes) })?;
        self.published[slot] = true;
        Ok(())
    }

    #[allow(dead_code)]
    #[inline(always)]
    pub(super) fn slot_code_ptr(&self, slot: usize) -> u32 {
        if !self.opened || slot >= CACHE_SLOTS || !self.published[slot] {
            0
        } else {
            unsafe { self.base.add(slot * SLOT_BYTES) as usize as u32 }
        }
    }

    pub(super) fn execute(&mut self, slot: usize, ctx: &mut CpuContext) -> Result<(), String> {
        if !self.opened || slot >= CACHE_SLOTS || !self.published[slot] {
            return Err("unpublished VM entry".into());
        }
        #[cfg(not(test))]
        {
            unsafe {
                skymrp_jit_execute_burst(ctx, self.base.add(slot * SLOT_BYTES), ptr::null(), 0);
            }
            Ok(())
        }
        #[cfg(test)]
        { let _ = ctx; Err("TEST ONLY VM seam has no native executor".into()) }
    }

    #[allow(dead_code)]
    pub(super) fn execute_burst(
        &mut self,
        slot: usize,
        ctx: &mut CpuContext,
        fast_table: *const FastLookupEntry,
        is_thumb: bool,
    ) -> Result<u32, String> {
        if !self.opened || slot >= CACHE_SLOTS || !self.published[slot] {
            return Err("unpublished VM entry".into());
        }
        #[cfg(not(test))]
        {
            let blocks = unsafe {
                skymrp_jit_execute_burst(
                    ctx,
                    self.base.add(slot * SLOT_BYTES),
                    fast_table,
                    u32::from(is_thumb),
                )
            };
            Ok(blocks)
        }
        #[cfg(test)]
        {
            let _ = (ctx, fast_table, is_thumb);
            Err("TEST ONLY VM seam has no native executor".into())
        }
    }

    fn cleanup(&mut self) -> Result<(), String> {
        self.published.fill(false);
        let close = if self.opened {
            self.opened = false;
            check("CloseVMDomain", unsafe { sceKernelCloseVMDomain() })
        } else { Ok(()) };
        let free = if self.uid >= 0 {
            let uid = self.uid;
            let _base = self.base;
            self.uid = -1;
            self.base = ptr::null_mut();
            #[cfg(not(test))]
            {
                if close.is_ok() && !_base.is_null() {
                    if let Ok(mut pool) = VM_POOL.lock() {
                        if pool.is_none() {
                            *pool = Some((uid, _base as usize));
                            // Returned cleanly to process pool; keep VM block allocated for next game.
                            if self.owns_guard {
                                self.owns_guard = false;
                                DOMAIN_OWNED.store(false, Ordering::Release);
                            }
                            return Ok(());
                        }
                    }
                }
            }
            check("FreeMemBlockForVM", unsafe { sceKernelFreeMemBlockForVM(uid) })
        } else { Ok(()) };
        // A failed cleanup poisons the process guard permanently: opening a
        // second domain after an uncertain Close/Free is never safe.
        if self.owns_guard {
            self.owns_guard = false;
            if close.is_ok() && free.is_ok() { DOMAIN_OWNED.store(false, Ordering::Release); }
        }
        match (close, free) {
            (Ok(()), Ok(())) => Ok(()),
            (close, free) => Err(format!("cleanup close={close:?} free={free:?}")),
        }
    }
    pub(super) fn release(mut self) -> Result<(), String> { self.cleanup() }
}
impl Drop for Native {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() { log!("jit {error}; VM domain poisoned"); }
    }
}
