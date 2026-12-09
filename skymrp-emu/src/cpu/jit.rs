//! Restricted ARM ALU JIT: default OFF, executable only on ARM Vita.
//!
//! Strict r0-r9 whitelist, at most 64 instructions, no links or guest memory
//! operations. The scheduler owns bounded images and validates guest bytes on
//! every entry; only its private Vita backend can publish and execute them.
//! Host tests explicitly use an interpreter oracle, never native-success mocks.

#[path = "jit_engine.rs"]
mod engine;
pub(crate) use engine::Engine;

use crate::mem::{ConstPtr, Memory, LINEAR_MEMORY_SIZE};

/// Fixed ARM32 context ABI shared with the device-validated trampoline.
/// Context structure passed to the native execution trampoline.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuContext {
    pub regs: [u32; 16], // 0..64
    pub cpsr: u32, // 64
    pub ticks_remaining: u32, // 68
    pub mem_base: u32, // 72
    pub exit_reason: u32, // 76
    pub svc_num: u32, // 80
    pub scratch: u32, // 84; structure size 88
}

// Compile-time checks also run during the Vita cross-build (not just host tests).
const _: () = {
    assert!(std::mem::size_of::<CpuContext>() == 88);
    assert!(std::mem::align_of::<CpuContext>() == 8);
    assert!(std::mem::offset_of!(CpuContext, regs) == 0);
    assert!(std::mem::offset_of!(CpuContext, cpsr) == 64);
    assert!(std::mem::offset_of!(CpuContext, ticks_remaining) == 68);
    assert!(std::mem::offset_of!(CpuContext, mem_base) == 72);
    assert!(std::mem::offset_of!(CpuContext, exit_reason) == 76);
    assert!(std::mem::offset_of!(CpuContext, svc_num) == 80);
    assert!(std::mem::offset_of!(CpuContext, scratch) == 84);
};

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MEM_BASE: std::cell::Cell<*mut u8> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

impl Default for CpuContext {
    fn default() -> Self {
        Self { regs: [0; 16], cpsr: 0x10, ticks_remaining: 0,
            mem_base: 0, exit_reason: 0, svc_num: 0, scratch: 0 }
    }
}

/// Maximum native ARM32 words per compiled JIT slot (128 * 4 = 512 bytes/slot).
/// 8,192 slots * 512 B = 4,194,304 B (exact 4.00 MiB Vita VM domain, 32 B L1-aligned).
#[cfg(test)]
pub(crate) fn set_test_native_lockstep(enabled: bool) {
    engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(enabled));
}

pub(crate) const MAX_NATIVE_WORDS: usize = 128;

/// Owned non-executable code image. No raw cache pointer can outlive its owner.
/// Only the private scheduler may publish a validated image into its VM slots.
#[derive(Debug)]
pub struct JitBlock {
    guest_start_pc: u32,
    guest_end_pc: u32,
    guest_bytes: Vec<u8>,
    guest_words: Vec<u32>,
    native_words: Vec<u32>,
    is_loop: bool,
    loop_start_idx: usize,
    loop_target_pc: u32,
    writes_pc: bool,
    is_thumb: bool,
    instruction_count: usize,
}

impl JitBlock {
    pub fn guest_start_pc(&self) -> u32 { self.guest_start_pc }
    pub fn guest_end_pc(&self) -> u32 { self.guest_end_pc }
    pub fn guest_bytes(&self) -> &[u8] { &self.guest_bytes }
    pub fn guest_words(&self) -> &[u32] { &self.guest_words }
    pub fn native_words(&self) -> &[u32] { &self.native_words }
    pub fn words(&self) -> &[u32] { &self.native_words }
    pub fn instruction_count(&self) -> usize { self.instruction_count }
    pub fn is_loop(&self) -> bool { self.is_loop }
    pub fn loop_start_idx(&self) -> usize { self.loop_start_idx }
    pub fn loop_target_pc(&self) -> u32 { self.loop_target_pc }
    pub fn writes_pc(&self) -> bool { self.writes_pc }
    pub fn is_thumb(&self) -> bool { self.is_thumb }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExecutionError { BackendUnavailable }

/// Legacy unowned image API remains fail-closed on EVERY platform. Actual
/// execution requires the private scheduler's mode/budget/cache/VM ownership.
pub fn jit_execute_block(_ctx: &mut CpuContext, _block: &JitBlock) -> Result<(), ExecutionError> {
    Err(ExecutionError::BackendUnavailable)
}

/// Only guest r0-r9 may appear in direct-copy ALU images. r10-r12 are reserved
/// for the trampoline; guest SP/LR/PC and memory access are never admitted.
fn allowed_reg(reg: u32) -> bool { reg <= 9 }

fn supported_alu(word: u32) -> bool {
    if word >> 28 == 15 || word & 0x0c00_0000 != 0 { return false; }
    let immediate = word & (1 << 25) != 0;
    let opcode = (word >> 21) & 15;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    let test = (8..=11).contains(&opcode);
    let mov = opcode == 13 || opcode == 15;
    // Test opcodes with S=0 are miscellaneous/status-register encodings,
    // including MRS/MSR, BX, CLZ, saturating arithmetic and DSP multiplies.
    if test && (word & (1 << 20) == 0 || rd != 0) { return false; }
    if mov && rn != 0 { return false; } // reject noncanonical/reserved fields
    if !mov && !allowed_reg(rn) { return false; }
    if !test && !allowed_reg(rd) { return false; }
    if !immediate {
        // bit4=bit7=1 selects multiply, swap, extra load/store, etc., NOT ALU.
        if word & 0x90 == 0x90 { return false; }
        if !allowed_reg(word & 15) { return false; }
        if word & 0x10 != 0 && !allowed_reg((word >> 8) & 15) { return false; }
    }
    true
}

fn supported_high_reg_alu(word: u32) -> bool {
    if word >> 28 == 15 || word & 0x0c00_0000 != 0 { return false; }
    let immediate = word & (1 << 25) != 0;
    let opcode = (word >> 21) & 15;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    let test = (8..=11).contains(&opcode);
    let mov = opcode == 13 || opcode == 15;
    if test && (word & (1 << 20) == 0 || rd != 0) { return false; }
    if mov && rn != 0 { return false; }
    let mut has_high = false;
    if !mov {
        if rn == 15 { return false; }
        has_high |= rn >= 10;
    }
    if !test {
        if rd == 15 { return false; }
        has_high |= rd >= 10;
    }
    if !immediate {
        if word & 0x90 == 0x90 { return false; }
        let rm = word & 15;
        if rm == 15 { return false; }
        has_high |= rm >= 10;
        if word & 0x10 != 0 {
            let rs = (word >> 8) & 15;
            if rs == 15 { return false; }
            has_high |= rs >= 10;
        }
    }
    has_high
}

fn supported_multiply(word: u32) -> bool {
    let cond = word >> 28;
    if cond == 15 { return false; }

    // MUL / MLA: bits[27:22] == 000000, bits[7:4] == 1001
    if (word & 0x0fc0_00f0) == 0x0000_0090 {
        let accumulate = (word >> 21) & 1;
        let rd = (word >> 16) & 15;
        let rn = (word >> 12) & 15;
        let rs = (word >> 8) & 15;
        let rm = word & 15;
        return rd <= 9 && rs <= 9 && rm <= 9 && (accumulate == 0 || rn <= 9);
    }

    // UMULL / UMLAL / SMULL / SMLAL: bits[27:23] == 00001, bits[7:4] == 1001
    // Require distinct RdHi/RdLo (and distinct from Rm for ARMv5/v7 consistency).
    if (word & 0x0f80_00f0) == 0x0080_0090 {
        let rd_hi = (word >> 16) & 15;
        let rd_lo = (word >> 12) & 15;
        let rs = (word >> 8) & 15;
        let rm = word & 15;
        return rd_hi <= 9
            && rd_lo <= 9
            && rs <= 9
            && rm <= 9
            && rd_hi != rd_lo
            && rd_hi != rm
            && rd_lo != rm;
    }

    // ARMv5TE SMULxy (bits[27:20]=0001_0110, bits[15:12]=0, bit7=1, bit4=0)
    if (word & 0x0ff0_f090) == 0x0160_0080 {
        let rd = (word >> 16) & 15;
        let rs = (word >> 8) & 15;
        let rm = word & 15;
        return rd <= 9 && rs <= 9 && rm <= 9;
    }

    // ARMv5TE SMLAxy (bits[27:20]=0001_0000, bit7=1, bit4=0; sticky Q bit preserved by trampoline)
    if (word & 0x0ff0_0090) == 0x0100_0080 {
        let rd = (word >> 16) & 15;
        let rn = (word >> 12) & 15;
        let rs = (word >> 8) & 15;
        let rm = word & 15;
        return rd <= 9 && rn <= 9 && rs <= 9 && rm <= 9;
    }

    // ARMv5 CLZ: cond_0001_0110_1111_Rd_1111_0001_Rm
    if (word & 0x0fff_0ff0) == 0x016f_0f10 {
        let rd = (word >> 12) & 15;
        let rm = word & 15;
        return rd <= 9 && rm <= 9;
    }

    false
}

/// ARM `MUL` / `MLA` involving at least one high register (`r10..=r14`).
fn supported_high_reg_mul(word: u32) -> bool {
    let cond = word >> 28;
    if cond == 15 { return false; }
    if (word & 0x0fc0_00f0) != 0x0000_0090 {
        return false;
    }
    let accumulate = (word >> 21) & 1;
    let rd = (word >> 16) & 15;
    let rn = (word >> 12) & 15;
    let rs = (word >> 8) & 15;
    let rm = word & 15;
    if accumulate == 0 && rn != 0 {
        return false;
    }
    if rd > 14 || rs > 14 || rm > 14 || (accumulate != 0 && rn > 14) {
        return false;
    }
    rd >= 10 || rs >= 10 || rm >= 10 || (accumulate != 0 && rn >= 10)
}

fn supported_load_store(word: u32) -> bool {
    let cond = word >> 28;
    if cond == 15 { return false; } // reject unconditional (PLD, etc.)

    let p = (word >> 24) & 1; // pre-indexed
    let w = (word >> 21) & 1; // writeback
    // Reject LDRT/STRT (P=0, W=1).
    if p == 0 && w == 1 { return false; }

    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;

    // Destination / source register rd must be in r0..=r14 (never PC).
    if rd > 14 { return false; }

    let writeback = p == 0 || w == 1;
    // Writeback / post-index with rn == rd or rn == 15 is UNPREDICTABLE on ARMv5.
    if writeback && (rn > 14 || rn == rd) { return false; }

    let op = (word >> 25) & 7;

    // Form 1: Single data transfer, immediate offset: bits[27:25] == 010 (2)
    if op == 2 {
        if rn <= 14 { return true; }
        if rn == 15 {
            let l = (word >> 20) & 1;
            return l == 1 && !writeback; // PC-relative must be load (LDR/LDRB) without writeback
        }
        return false;
    }

    // Form 2: Single data transfer, register offset: bits[27:25] == 011 (3)
    // bit 4 must be 0 (shift by immediate, not register); exclude RRX (0x0060) which reads C.
    if op == 3 && (word & 0x10 == 0) && (word & 0x0ff0) != 0x0060 {
        let rm = word & 15;
        if rn <= 14 && rm <= 14 {
            // Post-index load where rm == rd would clobber rm before updating rn.
            if p == 0 && ((word >> 20) & 1) == 1 && rm == rd { return false; }
            return true;
        }
        return false;
    }

    // Form 3: Halfword and signed data transfer: bits[27:25] == 000, bit 7 == 1, bit 4 == 1
    if op == 0 && (word & 0x90) == 0x90 {
        let sub_op = (word >> 5) & 3;
        // 1 = unsigned halfword (LDRH/STRH), 2 = signed byte (LDRSB), 3 = signed halfword (LDRSH)
        if sub_op == 0 { return false; }
        let l = (word >> 20) & 1;
        if sub_op >= 2 && l == 0 { return false; } // signed byte/halfword are load only

        let i = (word >> 22) & 1;
        if i == 1 {
            // Immediate offset
            if rn <= 14 { return true; }
        } else {
            // Register offset: bits[11:8] must be 0
            if (word >> 8) & 0xf != 0 { return false; }
            let rm = word & 15;
            if rn <= 14 && rm <= 14 {
                if p == 0 && l == 1 && rm == rd { return false; }
                return true;
            }
        }
    }

    false
}

fn supported_block_transfer(word: u32) -> bool {
    let cond = word >> 28;
    if cond == 15 { return false; }

    // bits[27:25] == 100 (4)
    if (word >> 25) & 7 != 4 { return false; }

    // S bit must be 0 (no PSR / user mode registers)
    if (word >> 22) & 1 != 0 { return false; }

    let reg_list = word & 0xffff;
    // Register list must not be empty; allow r0..=r12 and r14 (LR).
    // Reject r13 (SP) in reg_list and r15 (PC, handled separately by TermArmPopPc).
    if reg_list == 0 || (reg_list & !0x5fff) != 0 { return false; }

    let rn = (word >> 16) & 15;
    let p = (word >> 24) & 1;
    let u = (word >> 23) & 1;
    let w = (word >> 21) & 1;
    let l = (word >> 20) & 1;

    // Case 1: Stack push: STMDB sp!, {regs} (rn == 13, P=1, U=0, W=1, L=0)
    if rn == 13 && p == 1 && u == 0 && w == 1 && l == 0 {
        return true;
    }

    // Case 2: Incrementing block transfers LDMIA/STMIA (P=0, U=1) and LDMIB/STMIB (P=1, U=1)
    // for any base register r0..=r14 (including sp/lr).
    if rn <= 14 && u == 1 {
        // rn must not be in reg_list if writeback is used (UNPREDICTABLE in ARMv5).
        if w == 1 && (reg_list & (1 << rn)) != 0 { return false; }
        return true;
    }

    false
}

/// Decode ARM `LDM{cond}IA sp!, {rlist, pc}` (`P=0, U=1, S=0, W=1, L=1, rn=13`)
/// or single-register `LDR{cond} pc, [sp], #imm12` (`P=0, U=1, B=0, W=0, L=1, rn=13, rd=15`,
/// word-aligned `imm12 <= 1020`, commonly emitted as ARM `POP {pc}`).
/// Returns `(cond, rlist_without_pc, sp_increment)`.
fn decode_arm_pop_pc(word: u32) -> Option<(u32, u16, u32)> {
    let cond = word >> 28;
    if cond == 15 { return None; }
    // Form 1: LDM{cond}IA sp!, {rlist, pc} (bits[27:16] == 0x8bd)
    if (word & 0x0fff_0000) == 0x08bd_0000 {
        let reg_list = (word & 0xffff) as u16;
        if (reg_list & (1 << 15)) == 0 || (reg_list & (1 << 13)) != 0 {
            return None;
        }
        let rlist = reg_list & !(1 << 15);
        let sp_inc = (rlist.count_ones() + 1) * 4;
        return Some((cond, rlist, sp_inc));
    }
    // Form 2: LDR{cond} pc, [sp], #imm12 (bits[27:12] == 0x49df)
    if (word & 0x0fff_f000) == 0x049d_f000 {
        let imm12 = word & 0xfff;
        if (imm12 & 3) == 0 && imm12 <= 1020 {
            return Some((cond, 0, imm12));
        }
    }
    None
}

/// Decode ARM `ADR` (`ADD/SUB{cond} Rd, PC, #imm`, `S=0`, `Rd <= 14`).
fn decode_arm_adr(word: u32, pc: u32) -> Option<(u32, u32, u32)> {
    let cond = word >> 28;
    if cond == 15 || ((word >> 25) & 7) != 1 {
        return None;
    }
    let opcode = (word >> 21) & 15;
    let s = (word >> 20) & 1;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    if s != 0 || rn != 15 || rd > 14 || (opcode != 2 && opcode != 4) {
        return None;
    }
    let rot = ((word >> 8) & 15) * 2;
    let imm = (word & 0xff).rotate_right(rot);
    let base = pc.wrapping_add(8);
    let val = if opcode == 4 { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
    Some((cond, rd, val))
}

/// Decode ARM PC-relative register ALU: `ADD/SUB/RSB{cond} Rd, PC, Rm [, shift_imm]` (`S=0`, `Rd/Rm <= 14`).
/// Emitted constantly by ADS/RVCT PIC `.ext` modules (`ADD r1, pc, r1`) for global/table addressing.
fn decode_arm_pc_rel_alu(word: u32, pc: u32) -> Option<u32> {
    let cond = word >> 28;
    if cond == 15 || ((word >> 25) & 7) != 0 {
        return None;
    }
    // Immediate shift only (bit4 == 0); exclude RRX (0x0060) which reads C.
    if (word & 0x10) != 0 || (word & 0x0ff0) == 0x0060 {
        return None;
    }
    let opcode = (word >> 21) & 15;
    let s = (word >> 20) & 1;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    let rm = word & 15;
    if s != 0 || rn != 15 || rd > 14 || rm > 14 || !matches!(opcode, 2 | 3 | 4) {
        return None;
    }
    Some(pc.wrapping_add(8))
}

/// Decode unshifted ARM `MOV{cond} pc, Rm` (`S=0`, `Rm <= 14`, ARMv7 interworking `BXWritePC`).
fn decode_arm_mov_pc(word: u32) -> Option<(u32, u32)> {
    let cond = word >> 28;
    if cond == 15 { return None; }
    // cond_0001_1010_0000_1111_0000_0000_Rm
    if (word & 0x0fff_fff0) != 0x01a0_f000 {
        return None;
    }
    let rm = word & 15;
    if rm > 14 { return None; }
    Some((cond, rm))
}

/// Decode unshifted ARM `MOV{cond} Rd, pc` (`S=0`, `Rd <= 14`), emitted before
/// indirect calls (`MOV lr, pc; LDR pc, [r9, #imm]` / `MOV lr, pc; BX rX`) in ADS 1.2 / RVCT.
fn decode_arm_mov_rd_pc(word: u32, pc: u32) -> Option<(u32, u32, u32)> {
    let cond = word >> 28;
    if cond == 15 || (word & 0x0fff_0fff) != 0x01a0_000f {
        return None;
    }
    let rd = (word >> 12) & 15;
    if rd > 14 {
        return None;
    }
    Some((cond, rd, pc.wrapping_add(8)))
}

/// Decode ARM `LDR{cond} pc, [Rn, #+/-imm12]` and `LDR{cond} pc, [Rn, +/-Rm, shift_imm]`
/// (`P=1, B=0, W=0, L=1, Rd=15`), used by ADS 1.2 `MR_C_FUNCTION_TABLE` indirect calls,
/// PLT veneers (`LDR pc, [pc, #-4]`), and switch jump tables (`LDRLS pc, [pc, rX, LSL #2]`).
fn decode_arm_ldr_pc(word: u32) -> bool {
    let cond = word >> 28;
    if cond == 15 {
        return false;
    }
    let op = (word >> 25) & 7;
    if op != 2 && op != 3 {
        return false;
    }
    if (word & 0x0170_f000) != 0x0110_f000 {
        return false;
    }
    if op == 3 {
        if (word & 0x10) != 0 || (word & 0x0ff0) == 0x0060 {
            return false;
        }
        let rm = word & 15;
        if rm > 14 {
            return false;
        }
    }
    true
}





pub(crate) fn translate_thumb_instruction(h: u16) -> Option<u32> {
    // Format 1: Shift by immediate
    if (h >> 13) == 0 && (h >> 11) < 3 {
        let op = ((h >> 11) & 3) as u32;
        let imm5 = ((h >> 6) & 0x1f) as u32;
        let rm = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        let shift_types = [0x00u32, 0x20u32, 0x40u32];
        return Some(0xe1b0_0000 | (rd << 12) | (imm5 << 7) | shift_types[op as usize] | rm);
    }

    // Format 2: Add/Subtract
    if (h >> 11) == 3 {
        let i = (h >> 10) & 1;
        let op = (h >> 9) & 1;
        let rn_or_imm3 = ((h >> 6) & 7) as u32;
        let rn = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        return if i == 0 {
            let rm = rn_or_imm3;
            let base_op = if op == 0 { 0xe090_0000 } else { 0xe050_0000 };
            Some(base_op | (rn << 16) | (rd << 12) | rm)
        } else {
            let imm3 = rn_or_imm3;
            let base_op = if op == 0 { 0xe290_0000 } else { 0xe250_0000 };
            Some(base_op | (rn << 16) | (rd << 12) | imm3)
        };
    }

    // Format 3: Move/Compare/Add/Subtract immediate
    if (h >> 13) == 1 {
        let op = (h >> 11) & 3;
        let rd_rn = ((h >> 8) & 7) as u32;
        let imm8 = (h & 0xff) as u32;
        return match op {
            0 => Some(0xe3b0_0000 | (rd_rn << 12) | imm8),
            1 => Some(0xe350_0000 | (rd_rn << 16) | imm8),
            2 => Some(0xe290_0000 | (rd_rn << 16) | (rd_rn << 12) | imm8),
            3 => Some(0xe250_0000 | (rd_rn << 16) | (rd_rn << 12) | imm8),
            _ => None,
        };
    }

    // Format 4: ALU operations
    if (h >> 10) == 0b010000 {
        let op = (h >> 6) & 0xf;
        let rm = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        return match op {
            0 => Some(0xe010_0000 | (rd << 16) | (rd << 12) | rm), // ANDS
            1 => Some(0xe030_0000 | (rd << 16) | (rd << 12) | rm), // EORS
            2 => Some(0xe1b0_0010 | (rd << 12) | (rm << 8) | rd),  // LSLS
            3 => Some(0xe1b0_0030 | (rd << 12) | (rm << 8) | rd),  // LSRS
            4 => Some(0xe1b0_0050 | (rd << 12) | (rm << 8) | rd),  // ASRS
            5 => Some(0xe0b0_0000 | (rd << 16) | (rd << 12) | rm), // ADCS
            6 => Some(0xe0d0_0000 | (rd << 16) | (rd << 12) | rm), // SBCS
            7 => Some(0xe1b0_0070 | (rd << 12) | (rm << 8) | rd),  // RORS
            8 => Some(0xe110_0000 | (rd << 16) | rm),               // TST
            9 => Some(0xe270_0000 | (rm << 16) | (rd << 12)),       // RSBS rd, rm, #0 (NEGS)
            10 => Some(0xe150_0000 | (rd << 16) | rm),              // CMP
            11 => Some(0xe170_0000 | (rd << 16) | rm),              // CMN
            12 => Some(0xe190_0000 | (rd << 16) | (rd << 12) | rm), // ORRS
            13 => Some(0xe010_0090 | (rd << 16) | (rm << 8) | rd),  // MULS
            14 => Some(0xe1d0_0000 | (rd << 16) | (rd << 12) | rm), // BICS
            15 => Some(0xe1f0_0000 | (rd << 12) | rm),               // MVNS
            _ => None,
        };
    }

    // Format 5: High register operations
    if (h >> 10) == 0b010001 {
        let op = (h >> 8) & 3;
        let h1 = (h >> 7) & 1;
        let h2 = (h >> 6) & 1;
        let rm = (((h >> 3) & 7) | (h2 << 3)) as u32;
        let rd = ((h & 7) | (h1 << 3)) as u32;
        if rm > 9 || rd > 9 { return None; }
        return match op {
            0 => Some(0xe080_0000 | (rd << 16) | (rd << 12) | rm), // ADD
            1 => Some(0xe150_0000 | (rd << 16) | rm),               // CMP
            2 => Some(0xe1a0_0000 | (rd << 12) | rm),               // MOV
            _ => None,
        };
    }

    // Format 7 & 8: Load/store with register offset (0101_op3_Rm_Rb_Rd)
    if (h >> 12) == 0b0101 {
        let op = (h >> 9) & 7;
        let rm = ((h >> 6) & 7) as u32;
        let rb = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        return match op {
            0 => Some(0xe780_0000 | (rb << 16) | (rd << 12) | rm), // STR Rd, [Rb, Rm]
            1 => Some(0xe180_00b0 | (rb << 16) | (rd << 12) | rm), // STRH Rd, [Rb, Rm]
            2 => Some(0xe7c0_0000 | (rb << 16) | (rd << 12) | rm), // STRB Rd, [Rb, Rm]
            3 => Some(0xe190_00d0 | (rb << 16) | (rd << 12) | rm), // LDSB Rd, [Rb, Rm]
            4 => Some(0xe790_0000 | (rb << 16) | (rd << 12) | rm), // LDR Rd, [Rb, Rm]
            5 => Some(0xe190_00b0 | (rb << 16) | (rd << 12) | rm), // LDRH Rd, [Rb, Rm]
            6 => Some(0xe7d0_0000 | (rb << 16) | (rd << 12) | rm), // LDRB Rd, [Rb, Rm]
            7 => Some(0xe190_00f0 | (rb << 16) | (rd << 12) | rm), // LDSH Rd, [Rb, Rm]
            _ => None,
        };
    }

    // Format 9: Load/store with immediate offset (011_B_L_imm5_Rb_Rd)
    if (h >> 13) == 0b011 {
        let b = (h >> 12) & 1;
        let l = (h >> 11) & 1;
        let imm5 = ((h >> 6) & 0x1f) as u32;
        let rb = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        let b_bit = if b == 1 { 1 << 22 } else { 0 };
        let l_bit = if l == 1 { 1 << 20 } else { 0 };
        let offset = if b == 1 { imm5 } else { imm5 * 4 };
        return Some(0xe580_0000 | b_bit | l_bit | (rb << 16) | (rd << 12) | offset);
    }

    // Format 10: Load/store halfword with immediate offset (1000_L_imm5_Rb_Rd)
    if (h >> 12) == 0b1000 {
        let l = (h >> 11) & 1;
        let imm5 = ((h >> 6) & 0x1f) as u32;
        let rb = ((h >> 3) & 7) as u32;
        let rd = (h & 7) as u32;
        let offset = imm5 * 2;
        let imm4_h = (offset >> 4) & 0xf;
        let imm4_l = offset & 0xf;
        let l_bit = if l == 1 { 1 << 20 } else { 0 };
        return Some(0xe1c0_00b0 | l_bit | (rb << 16) | (rd << 12) | (imm4_h << 8) | imm4_l);
    }

    // Format 11: SP-relative load/store (1001_L_Rd_imm8) -> LDR/STR Rd, [SP, #(imm8*4)]
    if (h >> 12) == 0b1001 {
        let l = ((h >> 11) & 1) as u32;
        let rd = ((h >> 8) & 7) as u32;
        let offset = ((h & 0xff) as u32) * 4;
        return Some(0xe58d_0000 | (l << 20) | (rd << 12) | offset);
    }

    // Format 14: PUSH/POP registers without LR/PC (1011_L_10_0_rlist)
    if (h & 0xf700) == 0xb400 {
        let l = ((h >> 11) & 1) as u32;
        let rlist = (h & 0xff) as u32;
        if rlist != 0 {
            return if l == 0 {
                Some(0xe92d_0000 | rlist) // STMDB SP!, {rlist}
            } else {
                Some(0xe8bd_0000 | rlist) // LDMIA SP!, {rlist}
            };
        }
    }

    // Format 15: Multiple load/store (1100_L_Rb_rlist) -> LDMIA/STMIA Rb!, {rlist}
    if (h >> 12) == 0b1100 {
        let l = ((h >> 11) & 1) as u32;
        let rb = ((h >> 8) & 7) as u32;
        let rlist = (h & 0xff) as u32;
        if rlist != 0 && (rlist & (1 << rb)) == 0 {
            return Some(0xe8a0_0000 | (l << 20) | (rb << 16) | rlist);
        }
    }

    None
}

/// Returns `true` iff `word` is an unconditional ARM data-processing instruction that
/// does NOT read any CPSR flag and unconditionally overwrites ALL FOUR NZCV flags.
fn arm_overwrites_all_nzcv(word: u32) -> bool {
    if (word >> 28) != 0xe {
        return false;
    }
    if (word & 0x0c00_0000) != 0 {
        return false;
    }
    // S bit must be set.
    if (word & (1 << 20)) == 0 {
        return false;
    }
    let imm = (word & (1 << 25)) != 0;
    if !imm {
        // Reject multiply / extra load-store encodings.
        if (word & 0x90) == 0x90 {
            return false;
        }
        // Reject RRX (shift_type=11, imm5=0, bit4=0) because it reads C.
        if (word & 0x0ff0) == 0x0060 {
            return false;
        }
    }
    let rd = (word >> 12) & 15;
    if rd == 15 {
        return false;
    }
    let opcode = (word >> 21) & 15;
    // SUBS(2), RSBS(3), ADDS(4), CMP(10), CMN(11) unconditionally write N, Z, C, V without reading C.
    matches!(opcode, 2 | 3 | 4 | 10 | 11)
}

/// Returns `true` iff `word` reads CPSR flags (conditional execution, ADC/SBC/RSC, or RRX).
fn arm_reads_flags(word: u32) -> bool {
    if (word >> 28) != 0xe {
        return true;
    }
    if (word & 0x0c00_0000) == 0 {
        let imm = (word & (1 << 25)) != 0;
        if !imm && (word & 0x90) != 0x90 && (word & 0x0ff0) == 0x0060 {
            return true; // RRX reads C
        }
        if imm || (word & 0x90) != 0x90 {
            let opcode = (word >> 21) & 15;
            if matches!(opcode, 5 | 6 | 7) {
                return true; // ADC / SBC / RSC read C
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
enum DecodedOp {
    Alu(u32),
    HighRegAlu(u32),
    HighRegMul(u32),
    PcRelAlu { word: u32, pc_val: u32 },
    LoadStore(u32),
    PcRelLoad { cond: u32, rd: u32, target_addr: u32, is_byte: bool },
    BlockTransfer(u32),
    PushLr { rlist: u8 },
    AddSpToReg { rd: u32, imm8: u32 },
    LoadConst { cond: u32, rd: u32, val: u32 },
    AddConstToReg { rd: u32, val: u32 },
    AdjustSp { is_sub: bool, imm7: u32 },
    BackwardLoop { cond: u32, target_idx: usize, target_pc: u32, fallthrough_pc: u32 },
    TermBranch { cond: u32, target_pc: u32, fallthrough_pc: u32 },
    TermBl { cond: u32, target_pc: u32, return_lr: u32, fallthrough_pc: u32, switch_mode: i8 },
    TermBx { rm: u32, link_lr: Option<u32> },
    TermArmBx { cond: u32, rm: u32, link_lr: Option<u32>, fallthrough_pc: u32 },
    TermArmMovPc { cond: u32, rm: u32, fallthrough_pc: u32 },
    TermArmLdrPc { word: u32, pc_val: u32, fallthrough_pc: u32 },
    TermPopPc { rlist: u8 },
    TermArmPopPc { cond: u32, rlist: u16, sp_inc: u32, fallthrough_pc: u32 },
}

/// Compute `flags_live_after[i]` for every op in `ops`, returning whether CPSR flags
/// are live upon entry to `ops[loop_target_idx]`.
fn compute_flags_live(
    ops: &[DecodedOp],
    loop_target_idx: usize,
    flags_live_after: &mut [bool; 64],
) -> bool {
    let mut live = true;
    let mut live_before_target = true;
    for i in (0..ops.len()).rev() {
        flags_live_after[i] = live;
        match ops[i] {
            DecodedOp::Alu(word) | DecodedOp::HighRegAlu(word) => {
                if arm_reads_flags(word) {
                    live = true;
                } else if arm_overwrites_all_nzcv(word) {
                    live = false;
                }
            }
            DecodedOp::PcRelLoad { cond, .. }
            | DecodedOp::LoadConst { cond, .. }
            | DecodedOp::TermBranch { cond, .. }
            | DecodedOp::TermBl { cond, .. }
            | DecodedOp::TermArmBx { cond, .. }
            | DecodedOp::TermArmMovPc { cond, .. }
            | DecodedOp::TermArmPopPc { cond, .. } => {
                if cond != 0xe {
                    live = true;
                }
            }
            DecodedOp::HighRegMul(word)
            | DecodedOp::PcRelAlu { word, .. }
            | DecodedOp::TermArmLdrPc { word, .. } => {
                if (word >> 28) != 0xe {
                    live = true;
                }
            }
            DecodedOp::BackwardLoop { .. } => {
                live = true;
            }
            DecodedOp::LoadStore(word) | DecodedOp::BlockTransfer(word) => {
                if (word >> 28) != 0xe {
                    live = true;
                }
            }
            DecodedOp::PushLr { .. }
            | DecodedOp::AddSpToReg { .. }
            | DecodedOp::AddConstToReg { .. }
            | DecodedOp::AdjustSp { .. }
            | DecodedOp::TermBx { .. }
            | DecodedOp::TermPopPc { .. } => {}
        }
        if i == loop_target_idx {
            live_before_target = live;
        }
    }
    live_before_target
}

fn decode_thumb_branch(h: u16, pc: u32) -> Option<(u32, u32)> {
    // Format 16: Conditional branch (1101_cond_imm8), cond < 14
    if (h >> 12) == 0b1101 {
        let cond = ((h >> 8) & 0xf) as u32;
        if cond < 14 {
            let imm8 = (h & 0xff) as u32;
            let signed_offset = if imm8 & 0x80 != 0 {
                (imm8 | 0xffff_ff00) as i32
            } else {
                imm8 as i32
            };
            let target = (pc as i32).wrapping_add(4).wrapping_add(signed_offset << 1) as u32;
            return Some((cond, target));
        }
    }
    // Format 18: Unconditional branch (11100_imm11)
    if (h >> 11) == 0b11100 {
        let imm11 = (h & 0x7ff) as u32;
        let signed_offset = if imm11 & 0x400 != 0 {
            (imm11 | 0xffff_f800) as i32
        } else {
            imm11 as i32
        };
        let target = (pc as i32).wrapping_add(4).wrapping_add(signed_offset << 1) as u32;
        return Some((0xe, target));
    }
    None
}

fn decode_arm_branch(word: u32, pc: u32) -> Option<(u32, u32)> {
    let cond = word >> 28;
    // cond <= 14 (exclude 15 = BLX imm) and bits[27:24] == 1010 (B, not BL)
    if cond > 14 || ((word >> 24) & 15) != 10 {
        return None;
    }
    let imm24 = word & 0x00ff_ffff;
    let signed_offset = if imm24 & 0x0080_0000 != 0 {
        (imm24 | 0xff00_0000) as i32
    } else {
        imm24 as i32
    };
    let target = (pc as i32).wrapping_add(8).wrapping_add(signed_offset << 2) as u32;
    Some((cond, target))
}

/// Decode ARM `BL{cond}` (`cond <= 14`) and unconditional `BLX imm` (`cond == 15`, ARM -> Thumb).
/// Returns `(cond, target_pc, switch_to_thumb)`.
fn decode_arm_bl(word: u32, pc: u32) -> Option<(u32, u32, bool)> {
    let cond = word >> 28;
    let imm24 = word & 0x00ff_ffff;
    let signed_offset = if imm24 & 0x0080_0000 != 0 {
        (imm24 | 0xff00_0000) as i32
    } else {
        imm24 as i32
    };
    if cond == 15 && ((word >> 25) & 7) == 5 {
        // BLX imm: 1111_101_H_imm24 (switches unconditionally to Thumb)
        let h = ((word >> 24) & 1) as i32;
        let target = (pc as i32)
            .wrapping_add(8)
            .wrapping_add(signed_offset << 2)
            .wrapping_add(h << 1) as u32;
        return Some((0xe, target, true));
    }
    if cond <= 14 && ((word >> 24) & 15) == 0xb {
        let target = (pc as i32).wrapping_add(8).wrapping_add(signed_offset << 2) as u32;
        return Some((cond, target, false));
    }
    None
}

fn decode_arm_bx(word: u32, pc: u32) -> Option<(u32, u32, Option<u32>)> {
    // Conditional or unconditional ARM BX{cond} Rm / BLX{cond} Rm, cond <= 14, Rm <= 14.
    let cond = word >> 28;
    if cond > 14 || (word & 0x0fff_ffd0) != 0x012f_ff10 {
        return None;
    }
    let rm = word & 15;
    if rm > 14 {
        return None;
    }
    let is_blx = (word & 0x20) != 0;
    Some((cond, rm, if is_blx { Some(pc.wrapping_add(4)) } else { None }))
}

/// Emit an ARM data-processing instruction that references one or more guest high
/// registers (`r10..=r14`, backed in `CpuContext` via host `r10`).
/// Maps the first high register to free host scratch `r12` (zero stack spill), and any
/// additional distinct high registers to unused low registers spilled briefly to host `sp`.
fn emit_high_reg_alu(
    word: u32,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let cond = word >> 28;
    let imm = (word & (1 << 25)) != 0;
    let opcode = (word >> 21) & 15;
    let s_bit = (word & (1 << 20)) != 0;
    let test = (8..=11).contains(&opcode);
    let mov = opcode == 13 || opcode == 15;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    let rm = word & 15;
    let has_rs = !imm && (word & 0x10) != 0;
    let rs = (word >> 8) & 15;

    let mut hi_regs = [0u32; 4];
    let mut is_read = [false; 4];
    let mut is_written = [false; 4];
    let mut hi_count = 0usize;
    let mut used_low_mask = 0u16;

    let mut register_operand = |r: u32, read: bool, write: bool| {
        if r <= 9 {
            used_low_mask |= 1u16 << r;
            return;
        }
        for j in 0..hi_count {
            if hi_regs[j] == r {
                is_read[j] |= read;
                is_written[j] |= write;
                return;
            }
        }
        hi_regs[hi_count] = r;
        is_read[hi_count] = read;
        is_written[hi_count] = write;
        hi_count += 1;
    };

    if !mov {
        register_operand(rn, true, false);
    }
    if !test {
        register_operand(rd, false, true);
    }
    if !imm {
        register_operand(rm, true, false);
    }
    if has_rs {
        register_operand(rs, true, false);
    }

    if hi_count == 0 {
        return None;
    }

    let mut host_reg = [0u32; 4];
    let mut spills = [0u32; 3];
    let mut spill_count = 0usize;
    host_reg[0] = 12; // free scratch r12
    for j in 1..hi_count {
        let mut chosen = None;
        for t in 0..10u32 {
            if (used_low_mask & (1u16 << t)) == 0 {
                used_low_mask |= 1u16 << t;
                chosen = Some(t);
                break;
            }
        }
        let t = chosen?;
        host_reg[j] = t;
        spills[spill_count] = t;
        spill_count += 1;
    }

    let map_reg = |r: u32| -> u32 {
        if r <= 9 {
            return r;
        }
        for j in 0..hi_count {
            if hi_regs[j] == r {
                return host_reg[j];
            }
        }
        r
    };

    let mut rewritten = word;
    if !mov && rn >= 10 {
        rewritten = (rewritten & !(0xf << 16)) | (map_reg(rn) << 16);
    }
    if !test && rd >= 10 {
        rewritten = (rewritten & !(0xf << 12)) | (map_reg(rd) << 12);
    }
    if !imm && rm >= 10 {
        rewritten = (rewritten & !0xf) | map_reg(rm);
    }
    if has_rs && rs >= 10 {
        rewritten = (rewritten & !(0xf << 8)) | (map_reg(rs) << 8);
    }

    let any_high_written = is_written[..hi_count].iter().any(|&w| w);
    let wrap_branch = cond != 0xe && (spill_count > 0 || (s_bit && any_high_written));
    let eff_cond = if wrap_branch { 0xe } else { cond };
    if wrap_branch {
        rewritten = (rewritten & 0x0fff_ffff) | 0xe000_0000;
    }

    let mut tmp = [0u32; 16];
    let mut n = if wrap_branch { 1 } else { 0 };

    for &t in &spills[..spill_count] {
        tmp[n] = 0xe52d_0004 | (t << 12); // STR t, [sp, #-4]!
        n += 1;
    }
    for j in 0..hi_count {
        if is_read[j] {
            tmp[n] = (eff_cond << 28) | 0x059a_0000 | (host_reg[j] << 12) | (hi_regs[j] * 4);
            n += 1;
        }
    }
    tmp[n] = rewritten;
    n += 1;
    for j in 0..hi_count {
        if is_written[j] {
            tmp[n] = (eff_cond << 28) | 0x058a_0000 | (host_reg[j] << 12) | (hi_regs[j] * 4);
            n += 1;
        }
    }
    for &t in spills[..spill_count].iter().rev() {
        tmp[n] = 0xe49d_0004 | (t << 12); // LDR t, [sp], #4
        n += 1;
    }
    if wrap_branch {
        let inv_cond = cond ^ 1;
        let off = (n as i32 - 2) as u32 & 0x00ff_ffff;
        tmp[0] = (inv_cond << 28) | 0x0a00_0000 | off;
    }

    if native_count + n > max_words {
        return None;
    }
    native_image[native_count..native_count + n].copy_from_slice(&tmp[..n]);
    Some(native_count + n)
}

/// Emit ARM `MUL` / `MLA` involving high guest registers (`r10..=r14`).
fn emit_high_reg_mul(
    word: u32,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let cond = word >> 28;
    let accumulate = ((word >> 21) & 1) != 0;
    let s_bit = ((word >> 20) & 1) != 0;
    let rd = (word >> 16) & 15;
    let rn = (word >> 12) & 15;
    let rs = (word >> 8) & 15;
    let rm = word & 15;

    let mut hi_regs = [0u32; 4];
    let mut is_read = [false; 4];
    let mut is_written = [false; 4];
    let mut hi_count = 0usize;
    let mut used_low_mask = 0u16;

    let mut register_operand = |r: u32, read: bool, write: bool| {
        if r <= 9 {
            used_low_mask |= 1u16 << r;
            return;
        }
        for j in 0..hi_count {
            if hi_regs[j] == r {
                is_read[j] |= read;
                is_written[j] |= write;
                return;
            }
        }
        hi_regs[hi_count] = r;
        is_read[hi_count] = read;
        is_written[hi_count] = write;
        hi_count += 1;
    };

    register_operand(rd, false, true);
    if accumulate {
        register_operand(rn, true, false);
    }
    register_operand(rs, true, false);
    register_operand(rm, true, false);

    if hi_count == 0 {
        return None;
    }

    let mut host_reg = [0u32; 4];
    let mut spills = [0u32; 3];
    let mut spill_count = 0usize;
    host_reg[0] = 12;
    for j in 1..hi_count {
        let mut chosen = None;
        for t in 0..10u32 {
            if (used_low_mask & (1u16 << t)) == 0 {
                used_low_mask |= 1u16 << t;
                chosen = Some(t);
                break;
            }
        }
        let t = chosen?;
        host_reg[j] = t;
        spills[spill_count] = t;
        spill_count += 1;
    }

    let map_reg = |r: u32| -> u32 {
        if r <= 9 {
            return r;
        }
        for j in 0..hi_count {
            if hi_regs[j] == r {
                return host_reg[j];
            }
        }
        r
    };

    let mut rewritten = word;
    if rd >= 10 {
        rewritten = (rewritten & !(0xf << 16)) | (map_reg(rd) << 16);
    }
    if accumulate && rn >= 10 {
        rewritten = (rewritten & !(0xf << 12)) | (map_reg(rn) << 12);
    }
    if rs >= 10 {
        rewritten = (rewritten & !(0xf << 8)) | (map_reg(rs) << 8);
    }
    if rm >= 10 {
        rewritten = (rewritten & !0xf) | map_reg(rm);
    }

    let any_high_written = is_written[..hi_count].iter().any(|&w| w);
    let wrap_branch = cond != 0xe && (spill_count > 0 || (s_bit && any_high_written));
    let eff_cond = if wrap_branch { 0xe } else { cond };
    if wrap_branch {
        rewritten = (rewritten & 0x0fff_ffff) | 0xe000_0000;
    }

    let mut tmp = [0u32; 16];
    let mut n = if wrap_branch { 1 } else { 0 };

    for &t in &spills[..spill_count] {
        tmp[n] = 0xe52d_0004 | (t << 12); // STR t, [sp, #-4]!
        n += 1;
    }
    for j in 0..hi_count {
        if is_read[j] {
            tmp[n] = (eff_cond << 28) | 0x059a_0000 | (host_reg[j] << 12) | (hi_regs[j] * 4);
            n += 1;
        }
    }
    tmp[n] = rewritten;
    n += 1;
    for j in 0..hi_count {
        if is_written[j] {
            tmp[n] = (eff_cond << 28) | 0x058a_0000 | (host_reg[j] << 12) | (hi_regs[j] * 4);
            n += 1;
        }
    }
    for &t in spills[..spill_count].iter().rev() {
        tmp[n] = 0xe49d_0004 | (t << 12); // LDR t, [sp], #4
        n += 1;
    }
    if wrap_branch {
        let inv_cond = cond ^ 1;
        let off = (n as i32 - 2) as u32 & 0x00ff_ffff;
        tmp[0] = (inv_cond << 28) | 0x0a00_0000 | off;
    }

    if native_count + n > max_words {
        return None;
    }
    native_image[native_count..native_count + n].copy_from_slice(&tmp[..n]);
    Some(native_count + n)
}

/// Emit ARM `ADD/SUB/RSB{cond} Rd, PC, Rm [, shift_imm]` (`S=0`, `Rd/Rm <= 14`).
fn emit_pc_rel_alu(
    word: u32,
    pc_val: u32,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let cond = word >> 28;
    let rd = (word >> 12) & 15;
    let rm = word & 15;

    let mut used_low_mask = 0u16;
    if rd <= 9 { used_low_mask |= 1u16 << rd; }
    if rm <= 9 { used_low_mask |= 1u16 << rm; }

    let mut alloc_low = || -> Option<u32> {
        for t in 0..10u32 {
            if (used_low_mask & (1u16 << t)) == 0 {
                used_low_mask |= 1u16 << t;
                return Some(t);
            }
        }
        None
    };

    let spill_rm = if rm >= 10 { Some(alloc_low()?) } else { None };
    let spill_rd = if rd >= 10 {
        if rd == rm { spill_rm } else { Some(alloc_low()?) }
    } else {
        None
    };

    let eff_rm = spill_rm.unwrap_or(rm);
    let eff_rd = spill_rd.unwrap_or(rd);
    let wrap_branch = cond != 0xe && (spill_rm.is_some() || spill_rd.is_some());
    let eff_cond = if wrap_branch { 0xe } else { cond };

    let mut tmp = [0u32; 12];
    let mut n = if wrap_branch { 1 } else { 0 };

    if let Some(t) = spill_rm {
        tmp[n] = 0xe52d_0004 | (t << 12); // STR t, [sp, #-4]!
        n += 1;
    }
    if let Some(t) = spill_rd {
        if spill_rm != Some(t) {
            tmp[n] = 0xe52d_0004 | (t << 12); // STR t, [sp, #-4]!
            n += 1;
        }
    }
    if let Some(t) = spill_rm {
        tmp[n] = (eff_cond << 28) | 0x059a_0000 | (t << 12) | (rm * 4);
        n += 1;
    }

    tmp[n] = encode_movw(eff_cond, 12, pc_val & 0xffff);
    n += 1;
    if pc_val > 0xffff {
        tmp[n] = encode_movt(eff_cond, 12, pc_val >> 16);
        n += 1;
    }
    // Replace cond, Rn(15)->r12, Rd->eff_rd, Rm->eff_rm while preserving opcode & imm shift.
    tmp[n] = (eff_cond << 28)
        | (word & 0x0ff0_0ff0)
        | (12 << 16)
        | (eff_rd << 12)
        | eff_rm;
    n += 1;

    if let Some(t) = spill_rd {
        tmp[n] = (eff_cond << 28) | 0x058a_0000 | (t << 12) | (rd * 4);
        n += 1;
        if spill_rm != Some(t) {
            tmp[n] = 0xe49d_0004 | (t << 12); // LDR t, [sp], #4
            n += 1;
        }
    }
    if let Some(t) = spill_rm {
        tmp[n] = 0xe49d_0004 | (t << 12); // LDR t, [sp], #4
        n += 1;
    }
    if wrap_branch {
        let inv_cond = cond ^ 1;
        let off = (n as i32 - 2) as u32 & 0x00ff_ffff;
        tmp[0] = (inv_cond << 28) | 0x0a00_0000 | off;
    }

    if native_count + n > max_words {
        return None;
    }
    native_image[native_count..native_count + n].copy_from_slice(&tmp[..n]);
    Some(native_count + n)
}

#[inline(always)]
fn encode_movw(cond: u32, rd: u32, imm16: u32) -> u32 {
    (cond << 28) | 0x0300_0000 | (rd << 12) | ((imm16 & 0xf000) << 4) | (imm16 & 0x0fff)
}

#[inline(always)]
fn encode_movt(cond: u32, rd: u32, imm16: u32) -> u32 {
    (cond << 28) | 0x0340_0000 | (rd << 12) | ((imm16 & 0xf000) << 4) | (imm16 & 0x0fff)
}

fn emit_offset_adjust(
    tmp: &mut [u32],
    n: &mut usize,
    dst: u32,
    src: u32,
    u: u32,
    op: u32,
    word: u32,
    eff_rm: u32,
) -> bool {
    if op == 2 {
        let imm12 = word & 0xfff;
        if imm12 == 0 {
            if dst != src {
                tmp[*n] = 0xe1a0_0000 | (dst << 12) | src;
                *n += 1;
            }
            return false;
        }
        let dp_op = if u == 1 { 0xe280_0000 } else { 0xe240_0000 };
        if imm12 <= 0xff {
            tmp[*n] = dp_op | (src << 16) | (dst << 12) | imm12;
            *n += 1;
        } else if (imm12 & 0xf) == 0 {
            tmp[*n] = dp_op | (src << 16) | (dst << 12) | (14 << 8) | (imm12 >> 4);
            *n += 1;
        } else {
            tmp[*n] = dp_op | (src << 16) | (dst << 12) | (14 << 8) | (imm12 >> 4);
            *n += 1;
            tmp[*n] = dp_op | (dst << 16) | (dst << 12) | (imm12 & 0xf);
            *n += 1;
        }
        true
    } else if op == 3 {
        let dp_op = if u == 1 { 0xe080_0000 } else { 0xe040_0000 };
        tmp[*n] = dp_op | (src << 16) | (dst << 12) | (word & 0xff0) | eff_rm;
        *n += 1;
        true
    } else {
        let i = (word >> 22) & 1;
        if i == 1 {
            let imm8 = ((word >> 4) & 0xf0) | (word & 0xf);
            if imm8 == 0 {
                if dst != src {
                    tmp[*n] = 0xe1a0_0000 | (dst << 12) | src;
                    *n += 1;
                }
                return false;
            }
            let dp_op = if u == 1 { 0xe280_0000 } else { 0xe240_0000 };
            tmp[*n] = dp_op | (src << 16) | (dst << 12) | imm8;
            *n += 1;
            true
        } else {
            let dp_op = if u == 1 { 0xe080_0000 } else { 0xe040_0000 };
            tmp[*n] = dp_op | (src << 16) | (dst << 12) | eff_rm;
            *n += 1;
            true
        }
    }
}

/// Emit a bounds-checked ARM32 load/store sequence into `native_image`.
/// Computes the full 32-bit wrapping guest effective address `EA` (including `imm12` / `rm` / high regs
/// and pre/post-index writeback), applies guest ARMv5 alignment (word loads also ROR by `8 * (EA & 3)`),
/// checks the aligned access against `LINEAR_MEMORY_SIZE` without wrapping, preserves guest NZCV
/// flags across the check ONLY when `preserve_flags` is true (dead-flag elimination avoids costly
/// Cortex-A9 MRS/MSR pipeline stalls), and emits zero-on-OOB loads / ignored OOB stores.
#[inline]
fn smc_check_span_words(span: u32) -> usize {
    if span <= 3 {
        7
    } else if span <= 32 {
        11
    } else {
        17
    }
}

#[inline]
fn emit_smc_check_single(buf: &mut [u32], n: &mut usize) {
    // 32-byte-line SMC detector (7 words, zero RAM writes on non-code lines):
    // Expects CC == in-bounds and r12 == r11 + eff_addr.
    // Reads 1-byte code_line_flags[eff_addr >> 5] at [r11 + 0x01800000 + line].
    // Sets ctx.svc_num ([r10, #80]) = r10 ONLY when the 32-byte line holds compiled code.
    buf[*n] = 0x2a00_0005;     // BCS   +5 (OOB -> skip 6 insns)
    buf[*n + 1] = 0xe04c_c00b; // SUB   r12, r12, r11
    buf[*n + 2] = 0xe08b_c2ac; // ADD   r12, r11, r12, LSR #5
    buf[*n + 3] = 0xe28c_c506; // ADD   r12, r12, #0x01800000
    buf[*n + 4] = 0xe5dc_c000; // LDRB  r12, [r12]
    buf[*n + 5] = 0xe35c_0000; // CMP   r12, #0
    buf[*n + 6] = 0x158a_a050; // STRNE r10, [r10, #80]
    *n += 7;
}

/// Multi-line 32-byte SMC check for block stores (`STM`/`PUSH`) where `r0` is already spilled.
/// Expects CC == in-bounds, `r12 == r11 + end_addr`, and `span == end_addr - start_addr <= 63`.
/// For `span <= 32` (2..=8 regs) checks `start_line` and `end_line` (11 words).
/// For `33 <= span <= 63` (9..=16 regs) also checks `(end_addr - 32) >> 5` (17 words).
#[inline]
fn emit_smc_check_span_r0_free(buf: &mut [u32], n: &mut usize, span: u32) {
    debug_assert!(span <= 63);
    if span <= 32 {
        buf[*n] = 0x2a00_0009;            // BCS   +9 (OOB -> skip 10 insns)
        buf[*n + 1] = 0xe04c_c00b;        // SUB   r12, r12, r11 (end_addr)
        buf[*n + 2] = 0xe24c_0000 | span; // SUB   r0, r12, #span (start_addr)
        buf[*n + 3] = 0xe08b_c2ac;        // ADD   r12, r11, r12, LSR #5
        buf[*n + 4] = 0xe28c_c506;        // ADD   r12, r12, #0x01800000
        buf[*n + 5] = 0xe5dc_c000;        // LDRB  r12, [r12]
        buf[*n + 6] = 0xe08b_02a0;        // ADD   r0, r11, r0, LSR #5
        buf[*n + 7] = 0xe280_0506;        // ADD   r0, r0, #0x01800000
        buf[*n + 8] = 0xe5d0_0000;        // LDRB  r0, [r0]
        buf[*n + 9] = 0xe19c_c000;        // ORRS  r12, r12, r0
        buf[*n + 10] = 0x158a_a050;       // STRNE r10, [r10, #80]
        *n += 11;
    } else {
        buf[*n] = 0x2a00_000f;            // BCS   +15 (OOB -> skip 16 insns)
        buf[*n + 1] = 0xe04c_c00b;        // SUB   r12, r12, r11 (end_addr)
        buf[*n + 2] = 0xe24c_0020;        // SUB   r0, r12, #32 (mid_addr)
        buf[*n + 3] = 0xe08b_02a0;        // ADD   r0, r11, r0, LSR #5
        buf[*n + 4] = 0xe280_0506;        // ADD   r0, r0, #0x01800000
        buf[*n + 5] = 0xe5d0_0000;        // LDRB  r0, [r0]
        buf[*n + 6] = 0xe350_0000;        // CMP   r0, #0
        buf[*n + 7] = 0x158a_a050;        // STRNE r10, [r10, #80]
        buf[*n + 8] = 0xe24c_0000 | span; // SUB   r0, r12, #span (start_addr)
        buf[*n + 9] = 0xe08b_c2ac;        // ADD   r12, r11, r12, LSR #5
        buf[*n + 10] = 0xe28c_c506;       // ADD   r12, r12, #0x01800000
        buf[*n + 11] = 0xe5dc_c000;       // LDRB  r12, [r12]
        buf[*n + 12] = 0xe08b_02a0;       // ADD   r0, r11, r0, LSR #5
        buf[*n + 13] = 0xe280_0506;       // ADD   r0, r0, #0x01800000
        buf[*n + 14] = 0xe5d0_0000;       // LDRB  r0, [r0]
        buf[*n + 15] = 0xe19c_c000;       // ORRS  r12, r12, r0
        buf[*n + 16] = 0x158a_a050;       // STRNE r10, [r10, #80]
        *n += 17;
    }
}

fn emit_safe_load_store(
    word: u32,
    preserve_flags: bool,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let cond = word >> 28;
    if cond == 15 {
        return None;
    }
    let p = (word >> 24) & 1;
    let u = (word >> 23) & 1;
    let w = (word >> 21) & 1;
    let l = (word >> 20) & 1;
    if p == 0 && w == 1 {
        return None;
    }
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    if rn > 14 || rd > 14 {
        return None;
    }
    let op = (word >> 25) & 7;
    let has_rm = (op == 3) || (op == 0 && ((word >> 22) & 1) == 0);
    let rm = word & 15;
    if has_rm && rm > 14 {
        return None;
    }

    let mut used_low_mask = 0u16;
    if rn <= 9 {
        used_low_mask |= 1u16 << rn;
    }
    if rd <= 9 {
        used_low_mask |= 1u16 << rd;
    }
    if has_rm && rm <= 9 {
        used_low_mask |= 1u16 << rm;
    }
    let mut alloc_temp = || -> Option<u32> {
        for t in 0..10u32 {
            if (used_low_mask & (1u16 << t)) == 0 {
                used_low_mask |= 1u16 << t;
                return Some(t);
            }
        }
        None
    };

    let mut tmp = [0u32; 48];
    let mut n = if cond != 0xe { 1 } else { 0 }; // reserve tmp[0] for B{cond^1} skip when conditional

    // 0. Spill temporaries for high guest Rd and/or high guest Rm.
    let spill_rd = if rd >= 10 {
        let t = alloc_temp()?;
        tmp[n] = 0xe52d_0004 | (t << 12); // STR t, [sp, #-4]!
        n += 1;
        if l == 0 {
            tmp[n] = 0xe59a_0000 | (t << 12) | (rd * 4); // LDR t, [r10, #(rd * 4)]
            n += 1;
        }
        Some(t)
    } else {
        None
    };
    let eff_rd = spill_rd.unwrap_or(rd);

    let (spill_rm, eff_rm) = if has_rm && rm >= 10 {
        if let Some(t_rd) = spill_rd {
            if rm == rd && l == 0 {
                (None, t_rd)
            } else {
                let t = alloc_temp()?;
                tmp[n] = 0xe52d_0004 | (t << 12);
                tmp[n + 1] = 0xe59a_0000 | (t << 12) | (rm * 4);
                n += 2;
                (Some(t), t)
            }
        } else {
            let t = alloc_temp()?;
            tmp[n] = 0xe52d_0004 | (t << 12);
            tmp[n + 1] = 0xe59a_0000 | (t << 12) | (rm * 4);
            n += 2;
            (Some(t), t)
        }
    } else {
        (None, rm)
    };

    // 1. Save guest CPSR NZCV flags only if flags are live after this instruction.
    if preserve_flags {
        tmp[n] = 0xe10f_c000; // MRS r12, CPSR
        tmp[n + 1] = 0xe58a_c054; // STR r12, [r10, #84] (ctx.scratch)
        n += 2;
    }

    // 2. Load base register from CpuContext when rn is in r10..=r14 (sl/fp/ip/sp/lr).
    let mut ea_reg = if rn >= 10 {
        tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn * 4)]
        n += 1;
        12
    } else {
        rn
    };

    // 3. Compute 32-bit wrapping guest effective address (for P=1) and select final [r12, #-(size-1)] op.
    let (access_size, mem_inst): (u32, u32) = if op == 2 || op == 3 {
        let b = (word >> 22) & 1;
        let size = if b == 1 { 1 } else { 4 };
        let inst = if size == 1 {
            0x35cc_0000 | (l << 20) | (eff_rd << 12) // LDRBCC / STRBCC eff_rd, [r12, #0]
        } else {
            0x350c_0003 | (l << 20) | (eff_rd << 12) // LDRCC / STRCC eff_rd, [r12, #-3]
        };
        (size, inst)
    } else {
        let sub_op = (word >> 5) & 3;
        let size = if sub_op == 2 { 1 } else { 2 };
        let inst = if size == 1 {
            0x31dc_00d0 | (eff_rd << 12) // LDRSBCC eff_rd, [r12, #0]
        } else {
            0x314c_0091 | (l << 20) | (eff_rd << 12) | (sub_op << 5) // LDRHCC / STRHCC / LDRSHCC eff_rd, [r12, #-1]
        };
        (size, inst)
    };

    if p == 1 {
        if emit_offset_adjust(&mut tmp, &mut n, 12, ea_reg, u, op, word, eff_rm) {
            ea_reg = 12;
        }
        if w == 1 {
            if rn <= 9 {
                if ea_reg != rn {
                    tmp[n] = 0xe1a0_0000 | (rn << 12) | ea_reg; // MOV rn, r12
                    n += 1;
                }
            } else {
                tmp[n] = 0xe58a_c000 | (rn * 4); // STR r12, [r10, #(rn * 4)]
                n += 1;
            }
        }
    }

    // 4. Match the guest's ARMv5 alignment, not Cortex-A9 unaligned transfers.
    // Word loads retain the original EA in r12 and use their destination as the
    // aligned address temporary. This also handles Rd == Rn without borrowing a
    // live guest register or the host LR/SP. LINEAR_MEMORY_SIZE is word-aligned,
    // so aligned_EA < SIZE is an exact whole-word bounds check (no +3 overflow).
    if access_size == 4 && l == 1 {
        if ea_reg != 12 {
            tmp[n] = 0xe1a0_c000 | ea_reg; // MOV r12, ea_reg (before clobbering eff_rd)
            n += 1;
        }
        tmp[n] = 0xe3cc_0003 | (eff_rd << 12); // BIC eff_rd, r12, #3
        tmp[n + 1] = 0xe350_0506 | (eff_rd << 16); // CMP eff_rd, #0x01800000
        tmp[n + 2] = 0x23a0_0000 | (eff_rd << 12); // MOVCS eff_rd, #0 (OOB)
        tmp[n + 3] = 0x308b_0000 | (eff_rd << 12) | eff_rd; // ADDCC eff_rd, r11, eff_rd
        tmp[n + 4] = 0x3590_0000 | (eff_rd << 16) | (eff_rd << 12); // LDRCC eff_rd, [eff_rd]
        tmp[n + 5] = 0xe20c_c003; // AND r12, r12, #3
        tmp[n + 6] = 0xe1a0_c18c; // MOV r12, r12, LSL #3
        tmp[n + 7] = 0xe1a0_0c70 | (eff_rd << 12) | eff_rd; // MOV eff_rd, eff_rd, ROR r12 (no S)
        n += 8;
        // An OOB load rotates zero, so the original low bits cannot pollute it.
    } else if l == 0 {
        // Direct [r11, ea_reg] store + 32-byte-line SMC check:
        // LINEAR_MEMORY_SIZE (0x01800000) is a multiple of 4, so aligned_EA < 0x01800000
        // is an exact bounds check for byte/halfword/word stores with zero +size overflow.
        // Keeps ea_reg intact for the SMC probe and emits zero RAM writes on non-code lines.
        let line_reg = if p == 1 && w == 1 && rn <= 9 { rn } else { ea_reg };
        if access_size > 1 {
            tmp[n] = 0xe3c0_c000 | (ea_reg << 16) | (access_size - 1); // BIC r12, ea_reg, #(size-1)
            n += 1;
            ea_reg = 12;
        }
        let direct_store = match access_size {
            1 => 0xe7cb_0000 | (eff_rd << 12) | ea_reg, // STRB eff_rd, [r11, ea_reg]
            2 => 0xe18b_00b0 | (eff_rd << 12) | ea_reg, // STRH eff_rd, [r11, ea_reg]
            4 => 0xe78b_0000 | (eff_rd << 12) | ea_reg, // STR  eff_rd, [r11, ea_reg]
            _ => unreachable!(),
        };
        if line_reg <= 9 {
            tmp[n] = 0xe350_0506 | (ea_reg << 16); // CMP   ea_reg, #0x01800000
            tmp[n + 1] = 0x2a00_000e;              // BCS   +14 (OOB -> skip store + SMC check)
            tmp[n + 2] = direct_store;             // STR*  eff_rd, [r11, ea_reg]
            tmp[n + 3] = 0xe08b_c2a0 | ea_reg;     // ADD   r12, r11, ea_reg, LSR #5
            tmp[n + 4] = 0xe28c_c506;              // ADD   r12, r12, #0x01800000
            tmp[n + 5] = 0xe5dc_c000;              // LDRB  r12, [r12] (0 or non-zero code line flag)
            tmp[n + 6] = 0xe35c_0000;              // CMP   r12, #0
            tmp[n + 7] = 0x0a00_0008;              // BEQ   +8 (fast path: data line -> skip 9 cold insns)
            tmp[n + 8] = 0xe52d_0004;              // STR   r0, [sp, #-4]!
            tmp[n + 9] = 0xe1a0_c2a0 | line_reg;   // MOV   r12, line_reg, LSR #5 (unclobbered low reg!)
            tmp[n + 10] = 0xe28c_c001;             // ADD   r12, r12, #1          (line + 1: 1..=786432)
            tmp[n + 11] = 0xe59a_0050;             // LDR   r0, [r10, #80]        (prior ctx.svc_num)
            tmp[n + 12] = 0xe350_0000;             // CMP   r0, #0
            tmp[n + 13] = 0x1150_000c;             // CMPNE r0, r12               (same 32B line?)
            tmp[n + 14] = 0x13a0_c102;             // MOVNE r12, #0x80000000      (2+ distinct SMC lines -> full scan)
            tmp[n + 15] = 0xe58a_c050;             // STR   r12, [r10, #80]       (1..=786432 or 0x80000000)
            tmp[n + 16] = 0xe49d_0004;             // LDR   r0, [sp], #4
            n += 17;
        } else {
            // `ea_reg == 12`: probe `code_line_flags` via spilled `r0` so `r12` retains exact guest EA.
            tmp[n] = 0xe35c_0506;                  // CMP   r12, #0x01800000
            tmp[n + 1] = 0x2a00_000e;              // BCS   +14 (OOB -> skip store + SMC check)
            tmp[n + 2] = direct_store;             // STR*  eff_rd, [r11, r12]
            tmp[n + 3] = 0xe52d_0004;              // STR   r0, [sp, #-4]!
            tmp[n + 4] = 0xe08b_02ac;              // ADD   r0, r11, r12, LSR #5
            tmp[n + 5] = 0xe280_0506;              // ADD   r0, r0, #0x01800000
            tmp[n + 6] = 0xe5d0_0000;              // LDRB  r0, [r0]
            tmp[n + 7] = 0xe350_0000;              // CMP   r0, #0
            tmp[n + 8] = 0x0a00_0006;              // BEQ   +6 (fast path -> jump to `LDR r0, [sp], #4`)
            tmp[n + 9] = 0xe1a0_c2ac;              // MOV   r12, r12, LSR #5 (r12 still holds exact EA!)
            tmp[n + 10] = 0xe28c_c001;             // ADD   r12, r12, #1
            tmp[n + 11] = 0xe59a_0050;             // LDR   r0, [r10, #80]
            tmp[n + 12] = 0xe350_0000;             // CMP   r0, #0
            tmp[n + 13] = 0x1150_000c;             // CMPNE r0, r12
            tmp[n + 14] = 0x13a0_c102;             // MOVNE r12, #0x80000000
            tmp[n + 15] = 0xe58a_c050;             // STR   r12, [r10, #80]
            tmp[n + 16] = 0xe49d_0004;             // LDR   r0, [sp], #4
            n += 17;
        }
    } else {
        if access_size > 1 {
            tmp[n] = 0xe3c0_c000 | (ea_reg << 16) | (access_size - 1); // BIC r12, ea_reg, #(size-1)
            n += 1;
            ea_reg = 12;
        }
        if access_size == 1 {
            tmp[n] = 0xe350_0506 | (ea_reg << 16); // CMP ea_reg, #0x01800000
            n += 1;
        } else {
            tmp[n] = 0xe290_c000 | (ea_reg << 16) | (access_size - 1); // ADDS r12, aligned_EA, #(size-1)
            tmp[n + 1] = 0x335c_0506; // CMPCC r12, #0x01800000
            n += 2;
        }
        tmp[n] = 0x23a0_0000 | (eff_rd << 12); // MOVCS eff_rd, #0
        tmp[n + 1] = 0x308b_c000 | ea_reg; // ADDCC r12, r11, checked address
        tmp[n + 2] = mem_inst;
        n += 3;
    }

    // 4b. Post-indexed base register writeback (P=0, W=0): Rn = Rn +/- offset.
    if p == 0 {
        if rn <= 9 {
            emit_offset_adjust(&mut tmp, &mut n, rn, rn, u, op, word, eff_rm);
        } else {
            tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn * 4)]
            n += 1;
            if emit_offset_adjust(&mut tmp, &mut n, 12, 12, u, op, word, eff_rm) {
                tmp[n] = 0xe58a_c000 | (rn * 4); // STR r12, [r10, #(rn * 4)]
                n += 1;
            }
        }
    }

    // 5. Restore guest NZCV flags only if preserved.
    if preserve_flags {
        tmp[n] = 0xe59a_c054; // LDR r12, [r10, #84]
        tmp[n + 1] = 0xe128_f00c; // MSR CPSR_f, r12
        n += 2;
    }

    // 6. Write back high destination register and unspill temporaries in reverse order.
    if let Some(t_rd) = spill_rd {
        if l == 1 {
            tmp[n] = 0xe58a_0000 | (t_rd << 12) | (rd * 4); // STR t_rd, [r10, #(rd * 4)]
            n += 1;
        }
    }
    if let Some(t_rm) = spill_rm {
        tmp[n] = 0xe49d_0004 | (t_rm << 12); // LDR t_rm, [sp], #4
        n += 1;
    }
    if let Some(t_rd) = spill_rd {
        tmp[n] = 0xe49d_0004 | (t_rd << 12); // LDR t_rd, [sp], #4
        n += 1;
    }

    if cond != 0xe {
        // Branch over the body (tmp[1..n]) when !cond; ARM PC at tmp[0] is tmp[2], so offset = n - 2.
        let inv_cond = cond ^ 1;
        let off = (n as i32 - 2) as u32 & 0x00ff_ffff;
        tmp[0] = (inv_cond << 28) | 0x0a00_0000 | off;
    }

    if native_count + n > max_words {
        return None;
    }
    native_image[native_count..native_count + n].copy_from_slice(&tmp[..n]);
    Some(native_count + n)
}

fn block_transfer_min_words(word: u32) -> usize {
    let cond = word >> 28;
    let p = ((word >> 24) & 1) as usize;
    let u = ((word >> 23) & 1) as usize;
    let rn = (word >> 16) & 15;
    let l = (word >> 20) & 1;
    let w = (word >> 21) & 1;
    let reg_list = word & 0x5fff;
    let k_lo = (reg_list & 0x03ff).count_ones() as usize;
    let k_hi = (reg_list & 0x5c00).count_ones() as usize;
    let cond_overhead = usize::from(cond != 0xe);
    let hi_store = if k_hi > 0 { 2 + 2 * k_hi } else { 0 };
    let hi_load = if k_hi > 0 { 4 + 6 * k_hi } else { 0 };
    let k = k_lo + k_hi;
    let span = (k as u32).saturating_mul(4).saturating_sub(1);
    let store_smc = if k <= 1 {
        7
    } else {
        smc_check_span_words(span) + 2
    };
    if rn == 13 && u == 0 {
        // STMDB sp!, {regs}
        cond_overhead + 7 + k_lo + hi_store + store_smc
    } else if l == 0 {
        // STMIA (P=0) / STMIB (P=1) for rn <= 14
        let base_words = if rn <= 9 { 1 + p } else { 2 + p };
        let wb_words = if w == 1 { if rn <= 9 { 1 } else { 3 } } else { 0 };
        cond_overhead + base_words + 3 + k_lo + hi_store + store_smc + wb_words
    } else {
        // LDMIA (P=0) / LDMIB (P=1) for rn <= 14
        let rn_in_list = usize::from((reg_list & (1 << rn)) != 0);
        if rn <= 9 {
            cond_overhead + (1 + p + rn_in_list) + 3 + 3 * k_lo + hi_load + (3 + rn_in_list) + (w as usize)
        } else {
            let tail = if w == 1 { 6 } else { 4 };
            cond_overhead + (2 + p + rn_in_list) + 3 + 3 * k_lo + hi_load + tail
        }
    }
}

fn emit_safe_block_transfer(
    word: u32,
    preserve_flags: bool,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let cond = word >> 28;
    if cond == 15 {
        return None;
    }
    let rn = (word >> 16) & 15;
    let l = (word >> 20) & 1;
    let w = (word >> 21) & 1;
    let reg_list = word & 0x5fff;
    let mut lo_regs = [0u32; 10];
    let mut k_lo = 0usize;
    for r in 0..10u32 {
        if (reg_list & (1 << r)) != 0 {
            lo_regs[k_lo] = r;
            k_lo += 1;
        }
    }
    let mut hi_regs = [0u32; 4];
    let mut k_hi = 0usize;
    for r in [10u32, 11, 12, 14] {
        if (reg_list & (1 << r)) != 0 {
            hi_regs[k_hi] = r;
            k_hi += 1;
        }
    }
    let k = k_lo + k_hi;
    if k == 0 {
        return None;
    }
    let bytes = (k as u32) * 4;
    let span = bytes - 1;
    let flag_words = if preserve_flags { 4 } else { 0 };
    let needed = block_transfer_min_words(word) + flag_words;
    if native_count + needed > max_words || needed > MAX_NATIVE_WORDS {
        return None;
    }
    let mut tmp = [0u32; MAX_NATIVE_WORDS];
    let mut n = 0usize;
    if cond != 0xe {
        // Reserve tmp[0] for `b{cond^1}` jumping past this transfer when condition fails.
        n = 1;
    }

    if preserve_flags {
        tmp[n] = 0xe10f_c000; // MRS r12, CPSR
        tmp[n + 1] = 0xe58a_c054; // STR r12, [r10, #84]
        n += 2;
    }

    let emit_hi_stores = |tmp: &mut [u32; MAX_NATIVE_WORDS], n: &mut usize| {
        if k_hi > 0 {
            tmp[*n] = 0xe52d_0004; // STR r0, [sp, #-4]!
            *n += 1;
            for (idx, &r) in hi_regs[..k_hi].iter().enumerate() {
                let neg_off = span - ((k_lo + idx) as u32 * 4);
                tmp[*n] = 0xe59a_0000 | (r * 4); // LDR r0, [r10, #(r*4)]
                tmp[*n + 1] = 0x350c_0000 | neg_off; // STRCC r0, [r12, #-neg_off]
                *n += 2;
            }
            tmp[*n] = 0xe49d_0004; // LDR r0, [sp], #4
            *n += 1;
        }
    };
    let emit_hi_loads = |tmp: &mut [u32; MAX_NATIVE_WORDS], n: &mut usize| {
        if k_hi > 0 {
            tmp[*n] = 0xe52d_0004; // STR r0, [sp, #-4]!
            *n += 1;
            for (idx, &r) in hi_regs[..k_hi].iter().enumerate() {
                let neg_off = span - ((k_lo + idx) as u32 * 4);
                tmp[*n] = 0x351c_0000 | neg_off; // LDRCC r0, [r12, #-neg_off]
                tmp[*n + 1] = 0x23a0_0000; // MOVCS r0, #0
                tmp[*n + 2] = 0xe58a_0000 | (r * 4); // STR r0, [r10, #(r*4)]
                *n += 3;
            }
            tmp[*n] = 0xe49d_0004; // LDR r0, [sp], #4
            *n += 1;
        }
    };
    let emit_rotations = |tmp: &mut [u32; MAX_NATIVE_WORDS], n: &mut usize| {
        let skip_insns = 1 + k_lo + if k_hi > 0 { 2 + 3 * k_hi } else { 0 };
        tmp[*n] = 0x0a00_0000 | ((skip_insns - 1) as u32); // BEQ past rotation slow-path
        tmp[*n + 1] = 0xe1a0_c18c; // MOV r12, r12, LSL #3
        *n += 2;
        for &r in &lo_regs[..k_lo] {
            tmp[*n] = 0xe1a0_0c70 | (r << 12) | r; // MOV r, r, ROR r12
            *n += 1;
        }
        if k_hi > 0 {
            tmp[*n] = 0xe52d_0004; // STR r0, [sp, #-4]!
            *n += 1;
            for &r in &hi_regs[..k_hi] {
                tmp[*n] = 0xe59a_0000 | (r * 4); // LDR r0, [r10, #(r*4)]
                tmp[*n + 1] = 0xe1a0_0c70; // MOV r0, r0, ROR r12
                tmp[*n + 2] = 0xe58a_0000 | (r * 4); // STR r0, [r10, #(r*4)]
                *n += 3;
            }
            tmp[*n] = 0xe49d_0004; // LDR r0, [sp], #4
            *n += 1;
        }
    };

    let p = (word >> 24) & 1;
    let u = (word >> 23) & 1;
    if rn == 13 && u == 0 {
        // STMDB sp!, {regs}: align down to word boundary for ARMv5/AlignmentWrapper::w32 fidelity.
        tmp[n] = 0xe59a_c034; // LDR r12, [r10, #52]
        tmp[n + 1] = 0xe24c_c000 | bytes; // SUB r12, r12, #(4*k)
        tmp[n + 2] = 0xe58a_c034; // STR r12, [r10, #52]
        tmp[n + 3] = 0xe3cc_c003; // BIC r12, r12, #3
        tmp[n + 4] = 0xe29c_c000 | span; // ADDS r12, r12, #(4*k - 1)
        tmp[n + 5] = 0x335c_0506; // CMPCC r12, #0x01800000
        tmp[n + 6] = 0x308b_c00c; // ADDCC r12, r11, r12
        n += 7;
        for (j, &r) in lo_regs[..k_lo].iter().enumerate() {
            let neg_off = span - (j as u32 * 4);
            tmp[n] = 0x350c_0000 | (r << 12) | neg_off;
            n += 1;
        }
        emit_hi_stores(&mut tmp, &mut n);
        if k <= 1 {
            emit_smc_check_single(&mut tmp, &mut n);
        } else {
            tmp[n] = 0xe52d_0004; // STR r0, [sp, #-4]!
            n += 1;
            emit_smc_check_span_r0_free(&mut tmp, &mut n, span);
            tmp[n] = 0xe49d_0004; // LDR r0, [sp], #4
            n += 1;
        }
    } else if l == 0 {
        // STMIA (P=0) / STMIB (P=1) rn[!], {regs} for rn <= 14.
        if rn <= 9 {
            if p == 1 {
                tmp[n] = 0xe280_c004 | (rn << 16); // ADD r12, rn, #4
                tmp[n + 1] = 0xe3cc_c003; // BIC r12, r12, #3
                n += 2;
            } else {
                tmp[n] = 0xe3c0_c003 | (rn << 16); // BIC r12, rn, #3
                n += 1;
            }
        } else {
            tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn*4)]
            n += 1;
            if p == 1 {
                tmp[n] = 0xe28c_c004; // ADD r12, r12, #4
                n += 1;
            }
            tmp[n] = 0xe3cc_c003; // BIC r12, r12, #3
            n += 1;
        }
        tmp[n] = 0xe29c_c000 | span; // ADDS r12, r12, #(4*k - 1)
        tmp[n + 1] = 0x335c_0506; // CMPCC r12, #0x01800000
        tmp[n + 2] = 0x308b_c00c; // ADDCC r12, r11, r12
        n += 3;
        for (j, &r) in lo_regs[..k_lo].iter().enumerate() {
            let neg_off = span - (j as u32 * 4);
            tmp[n] = 0x350c_0000 | (r << 12) | neg_off;
            n += 1;
        }
        emit_hi_stores(&mut tmp, &mut n);
        if k <= 1 {
            emit_smc_check_single(&mut tmp, &mut n);
        } else {
            tmp[n] = 0xe52d_0004; // STR r0, [sp, #-4]!
            n += 1;
            emit_smc_check_span_r0_free(&mut tmp, &mut n, span);
            tmp[n] = 0xe49d_0004; // LDR r0, [sp], #4
            n += 1;
        }
        if w == 1 {
            if rn <= 9 {
                tmp[n] = 0xe280_0000 | (rn << 16) | (rn << 12) | bytes;
                n += 1;
            } else {
                tmp[n] = 0xe59a_c000 | (rn * 4);
                tmp[n + 1] = 0xe28c_c000 | bytes;
                tmp[n + 2] = 0xe58a_c000 | (rn * 4);
                n += 3;
            }
        }
    } else {
        // LDMIA (P=0) / LDMIB (P=1) rn[!], {regs} for rn <= 14.
        let rn_in_list = (reg_list & (1 << rn)) != 0;
        if rn <= 9 {
            if rn_in_list {
                tmp[n] = 0xe52d_0004 | (rn << 12); // STR rn, [sp, #-4]!
                n += 1;
            }
            if p == 1 {
                tmp[n] = 0xe280_c004 | (rn << 16); // ADD r12, rn, #4
                tmp[n + 1] = 0xe3cc_c003; // BIC r12, r12, #3
                n += 2;
            } else {
                tmp[n] = 0xe3c0_c003 | (rn << 16); // BIC r12, rn, #3
                n += 1;
            }
        } else {
            tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn*4)]
            n += 1;
            if rn_in_list {
                tmp[n] = 0xe52d_c004; // STR r12, [sp, #-4]!
                n += 1;
            }
            if p == 1 {
                tmp[n] = 0xe28c_c004; // ADD r12, r12, #4
                n += 1;
            }
            tmp[n] = 0xe3cc_c003; // BIC r12, r12, #3
            n += 1;
        }
        tmp[n] = 0xe29c_c000 | span; // ADDS r12, r12, #(4*k - 1)
        tmp[n + 1] = 0x335c_0506; // CMPCC r12, #0x01800000
        tmp[n + 2] = 0x308b_c00c; // ADDCC r12, r11, r12
        n += 3;
        for (j, &r) in lo_regs[..k_lo].iter().enumerate() {
            let neg_off = span - (j as u32 * 4);
            tmp[n] = 0x351c_0000 | (r << 12) | neg_off;
            tmp[n + 1] = 0x23a0_0000 | (r << 12);
            n += 2;
        }
        emit_hi_loads(&mut tmp, &mut n);
        if rn <= 9 {
            let residue_src = if rn_in_list {
                tmp[n] = 0xe49d_c004; // LDR r12, [sp], #4
                n += 1;
                12u32
            } else {
                rn
            };
            tmp[n] = 0xe210_c003 | (residue_src << 16); // ANDS r12, residue_src, #3
            n += 1;
            emit_rotations(&mut tmp, &mut n);
            if w == 1 {
                tmp[n] = 0xe280_0000 | (rn << 16) | (rn << 12) | bytes;
                n += 1;
            }
        } else if w == 1 {
            tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn*4)]
            tmp[n + 1] = 0xe28c_c000 | bytes; // ADD r12, r12, #(4*k)
            tmp[n + 2] = 0xe58a_c000 | (rn * 4); // STR r12, [r10, #(rn*4)]
            tmp[n + 3] = 0xe21c_c003; // ANDS r12, r12, #3
            n += 4;
            emit_rotations(&mut tmp, &mut n);
        } else {
            if rn_in_list {
                tmp[n] = 0xe49d_c004; // LDR r12, [sp], #4
            } else {
                tmp[n] = 0xe59a_c000 | (rn * 4); // LDR r12, [r10, #(rn*4)]
            }
            tmp[n + 1] = 0xe21c_c003; // ANDS r12, r12, #3
            n += 2;
            emit_rotations(&mut tmp, &mut n);
        }
    }

    if preserve_flags {
        tmp[n] = 0xe59a_c054; // LDR r12, [r10, #84]
        tmp[n + 1] = 0xe128_f00c; // MSR CPSR_f, r12
        n += 2;
    }

    if cond != 0xe {
        let inv_cond = cond ^ 1;
        let off = (n as i32 - 2) as u32 & 0x00ff_ffff;
        tmp[0] = (inv_cond << 28) | 0x0a00_0000 | off;
    }

    debug_assert_eq!(n, needed);
    native_image[native_count..native_count + n].copy_from_slice(&tmp[..n]);
    Some(native_count + n)
}

/// Emit Thumb `PUSH {rlist, lr}` (`0xb5xx`) with word-aligned address & exact bounds check.
fn emit_push_lr(
    rlist: u8,
    preserve_flags: bool,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    mut native_count: usize,
    max_words: usize,
) -> Option<usize> {
    let mut regs = [0u32; 8];
    let mut k_lo = 0usize;
    for r in 0..8u32 {
        if (rlist & (1 << r)) != 0 {
            regs[k_lo] = r;
            k_lo += 1;
        }
    }
    let total = k_lo + 1; // rlist + LR
    let bytes = (total as u32) * 4;
    let span = bytes - 1;
    let flag_words = if preserve_flags { 4 } else { 0 };
    let smc_words = smc_check_span_words(span);
    if native_count + 11 + k_lo + flag_words + smc_words > max_words {
        return None;
    }
    if preserve_flags {
        native_image[native_count] = 0xe10f_c000; // MRS r12, CPSR
        native_image[native_count + 1] = 0xe58a_c054; // STR r12, [r10, #84]
        native_count += 2;
    }
    native_image[native_count] = 0xe59a_c034; // LDR r12, [r10, #52] (guest SP)
    native_image[native_count + 1] = 0xe24c_c000 | bytes; // SUB r12, r12, #bytes
    native_image[native_count + 2] = 0xe58a_c034; // STR r12, [r10, #52]
    native_image[native_count + 3] = 0xe3cc_c003; // BIC r12, r12, #3 (ARMv5 word-align)
    native_image[native_count + 4] = 0xe29c_c000 | span; // ADDS r12, r12, #span
    native_image[native_count + 5] = 0x335c_0506; // CMPCC r12, #0x01800000
    native_image[native_count + 6] = 0x308b_c00c; // ADDCC r12, r11, r12
    native_count += 7;
    for (j, &r) in regs[..k_lo].iter().enumerate() {
        let neg_off = span - (j as u32 * 4);
        native_image[native_count] = 0x350c_0000 | (r << 12) | neg_off; // STRCC r, [r12, #-neg_off]
        native_count += 1;
    }
    // Store guest LR at highest word ([sp_new + 4*k_lo] == [r12, #-3]) via temp host stack spill of r0.
    native_image[native_count] = 0xe52d_0004; // STR r0, [sp, #-4]!
    native_image[native_count + 1] = 0xe59a_0038; // LDR r0, [r10, #56] (guest LR)
    native_image[native_count + 2] = 0x350c_0003; // STRCC r0, [r12, #-3]
    native_count += 3;
    if k_lo == 0 {
        emit_smc_check_single(native_image, &mut native_count);
    } else {
        emit_smc_check_span_r0_free(native_image, &mut native_count, span);
    }
    native_image[native_count] = 0xe49d_0004; // LDR r0, [sp], #4
    native_count += 1;
    if preserve_flags {
        native_image[native_count] = 0xe59a_c054;
        native_image[native_count + 1] = 0xe128_f00c;
        native_count += 2;
    }
    Some(native_count)
}

/// Emit the 17-word interworking return tail for Thumb `BX`/`BLX`/`POP {pc}`.
/// Expects raw target address in `r12` (bit 0 = target Thumb state) and saved guest APSR in `[r10, #84]`.
/// Returns with `r12 = even_next_pc` when staying in Thumb (keeps native burst alive), or clears
/// `CPSR.T` and returns `r12 = 1` (odd sentinel) to exit burst cleanly into ARM mode.
fn emit_interworking_return(
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
    arm_align_mask: u32,
) -> Option<usize> {
    if native_count + 17 > max_words {
        return None;
    }
    let idx = native_count;
    // idx + 0: tst r12, #1 (Z=1 => ARM, Z=0 => Thumb)
    native_image[idx] = 0xe31c_0001;
    // idx + 1: beq .Larm_switch (target = idx + 8; PC at idx + 3 => offset = 5)
    native_image[idx + 1] = 0x0a00_0005;
    // --- .Lthumb_stay (bit0 == 1) ---
    native_image[idx + 2] = 0xe3cc_c001; // bic r12, r12, #1
    native_image[idx + 3] = 0xe58a_c03c; // str r12, [r10, #60] (ctx.regs[15])
    native_image[idx + 4] = 0xe59a_c054; // ldr r12, [r10, #84] (guest APSR)
    native_image[idx + 5] = 0xe128_f00c; // msr CPSR_f, r12
    native_image[idx + 6] = 0xe59a_c03c; // ldr r12, [r10, #60] (even next_pc in r12!)
    native_image[idx + 7] = 0xe12f_ff1e; // bx lr
    // --- .Larm_switch (bit0 == 0, idx + 8) ---
    native_image[idx + 8] = 0xe3cc_c000 | arm_align_mask; // bic r12, r12, #(1 or 3)
    native_image[idx + 9] = 0xe58a_c03c; // str r12, [r10, #60]
    native_image[idx + 10] = 0xe59a_c040; // ldr r12, [r10, #64] (ctx.cpsr)
    native_image[idx + 11] = 0xe3cc_c020; // bic r12, r12, #0x20 (clear T bit)
    native_image[idx + 12] = 0xe58a_c040; // str r12, [r10, #64]
    native_image[idx + 13] = 0xe59a_c054; // ldr r12, [r10, #84] (guest APSR)
    native_image[idx + 14] = 0xe128_f00c; // msr CPSR_f, r12
    native_image[idx + 15] = 0xe3a0_c001; // mov r12, #1 (odd burst-exit sentinel)
    native_image[idx + 16] = 0xe12f_ff1e; // bx lr
    Some(idx + 17)
}

/// Emit the 17-word interworking return tail for ARM `BX`/`BLX`.
/// Expects raw target address in `r12` (bit 0 = target Thumb state) and saved guest APSR in `[r10, #84]`.
/// Returns with `r12 = even_next_pc` when staying in ARM (keeps native burst alive), or sets
/// `CPSR.T` and returns `r12 = 1` (odd sentinel) to exit burst cleanly into Thumb mode.
fn emit_arm_interworking_return(
    native_image: &mut [u32; MAX_NATIVE_WORDS],
    native_count: usize,
    max_words: usize,
    arm_align_mask: u32,
) -> Option<usize> {
    if native_count + 17 > max_words {
        return None;
    }
    let idx = native_count;
    // idx + 0: tst r12, #1 (Z=1 => ARM, Z=0 => Thumb)
    native_image[idx] = 0xe31c_0001;
    // idx + 1: bne .Lthumb_switch (target = idx + 8; PC at idx + 3 => offset = 5)
    native_image[idx + 1] = 0x1a00_0005;
    // --- .Larm_stay (bit0 == 0) ---
    native_image[idx + 2] = 0xe3cc_c000 | arm_align_mask; // bic r12, r12, #(1 or 3)
    native_image[idx + 3] = 0xe58a_c03c; // str r12, [r10, #60] (ctx.regs[15])
    native_image[idx + 4] = 0xe59a_c054; // ldr r12, [r10, #84] (guest APSR)
    native_image[idx + 5] = 0xe128_f00c; // msr CPSR_f, r12
    native_image[idx + 6] = 0xe59a_c03c; // ldr r12, [r10, #60] (even next_pc in r12!)
    native_image[idx + 7] = 0xe12f_ff1e; // bx lr
    // --- .Lthumb_switch (bit0 == 1, idx + 8) ---
    native_image[idx + 8] = 0xe3cc_c001; // bic r12, r12, #1
    native_image[idx + 9] = 0xe58a_c03c; // str r12, [r10, #60]
    native_image[idx + 10] = 0xe59a_c040; // ldr r12, [r10, #64] (ctx.cpsr)
    native_image[idx + 11] = 0xe38c_c020; // orr r12, r12, #0x20 (set T bit)
    native_image[idx + 12] = 0xe58a_c040; // str r12, [r10, #64]
    native_image[idx + 13] = 0xe59a_c054; // ldr r12, [r10, #84] (guest APSR)
    native_image[idx + 14] = 0xe128_f00c; // msr CPSR_f, r12
    native_image[idx + 15] = 0xe3a0_c001; // mov r12, #1 (odd burst-exit sentinel)
    native_image[idx + 16] = 0xe12f_ff1e; // bx lr
    Some(idx + 17)
}

/// Emit a complete decoded op sequence into `native_image` using exact backward flag-liveness
/// analysis for `ops`. Every emitted block self-accounts `ticks_remaining -= L`, stores
/// `ctx.regs[15] = next_pc`, and returns with `r12 = next_pc` (even = burst-chainable,
/// odd = mode-switch exit) so `skymrp_jit_execute_burst` can dispatch directly across blocks.
fn try_emit_ops(
    ops: &[DecodedOp],
    end_pc: u32,
    native_image: &mut [u32; MAX_NATIVE_WORDS],
) -> Option<(usize, bool, usize, u32, bool)> {
    if ops.is_empty() {
        return None;
    }
    let loop_target_idx = match ops[ops.len() - 1] {
        DecodedOp::BackwardLoop { target_idx, .. } => target_idx,
        _ => 0,
    };
    let mut flags_live_after = [true; 64];
    let flags_live_before_target =
        compute_flags_live(ops, loop_target_idx, &mut flags_live_after);
    let has_terminator = matches!(
        ops[ops.len() - 1],
        DecodedOp::BackwardLoop { .. }
            | DecodedOp::TermBranch { .. }
            | DecodedOp::TermBl { .. }
            | DecodedOp::TermBx { .. }
            | DecodedOp::TermArmBx { .. }
            | DecodedOp::TermArmMovPc { .. }
            | DecodedOp::TermArmLdrPc { .. }
            | DecodedOp::TermPopPc { .. }
            | DecodedOp::TermArmPopPc { .. }
    );
    // Straight-line blocks need 7 trailing words (ticks deduct + next_pc store + BX LR).
    let body_limit = if has_terminator { MAX_NATIVE_WORDS } else { MAX_NATIVE_WORDS - 7 };
    let mut native_count = 0usize;
    let mut loop_head_native_idx = 0usize;
    let mut is_loop = false;
    let mut out_loop_start_idx = 0usize;
    let mut out_loop_target_pc = 0u32;
    let mut writes_pc = false;
    let block_ticks = ops.len() as u32;

    for (i, &op) in ops.iter().enumerate() {
        if loop_target_idx > 0 && i == loop_target_idx {
            // Deduct one-time setup prologue ticks (`0..target_idx`) without touching CPSR.
            if native_count + 3 > body_limit {
                return None;
            }
            let pre_ticks = i as u32;
            native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
            native_image[native_count + 1] = 0xe24c_c000 | (pre_ticks & 0xff); // sub r12, r12, #pre_ticks
            native_image[native_count + 2] = 0xe58a_c044; // str r12, [r10, #68]
            native_count += 3;
            loop_head_native_idx = native_count;
        }
        let preserve_flags = flags_live_after[i];
        match op {
            DecodedOp::Alu(word) => {
                if native_count + 1 > body_limit {
                    return None;
                }
                native_image[native_count] = word;
                native_count += 1;
            }
            DecodedOp::HighRegAlu(word) => {
                native_count = emit_high_reg_alu(word, native_image, native_count, body_limit)?;
            }
            DecodedOp::HighRegMul(word) => {
                native_count = emit_high_reg_mul(word, native_image, native_count, body_limit)?;
            }
            DecodedOp::PcRelAlu { word, pc_val } => {
                native_count = emit_pc_rel_alu(word, pc_val, native_image, native_count, body_limit)?;
            }
            DecodedOp::LoadStore(word) => {
                native_count = emit_safe_load_store(
                    word,
                    preserve_flags,
                    native_image,
                    native_count,
                    body_limit,
                )?;
            }
            DecodedOp::PcRelLoad { cond, rd, target_addr, is_byte } => {
                let aligned_addr = if is_byte { target_addr } else { target_addr & !3 };
                let rotate = if is_byte { 0 } else { (target_addr & 3) * 8 };
                let short = aligned_addr < 4096 && !is_byte;
                let high_rd = rd >= 10;
                let dst = if high_rd { 12 } else { rd };
                let needed = (if short { 1 } else { 3 })
                    + usize::from(rotate != 0)
                    + usize::from(high_rd);
                if native_count + needed > body_limit {
                    return None;
                }
                if short {
                    native_image[native_count] = (cond << 28) | 0x059b_0000 | (dst << 12) | aligned_addr;
                    native_count += 1;
                } else {
                    native_image[native_count] = encode_movw(cond, 12, aligned_addr & 0xffff);
                    native_image[native_count + 1] = encode_movt(cond, 12, aligned_addr >> 16);
                    let op_bit = if is_byte { 0x07db_000c } else { 0x079b_000c };
                    native_image[native_count + 2] = (cond << 28) | op_bit | (dst << 12);
                    native_count += 3;
                }
                if rotate != 0 {
                    // ROR without S preserves NZCVQ; the original condition also
                    // guards this instruction so an untaken LDR leaves Rd intact.
                    native_image[native_count] = (cond << 28) | 0x01a0_0060 | (dst << 12) | (rotate << 7) | dst;
                    native_count += 1;
                }
                if high_rd {
                    native_image[native_count] = (cond << 28) | 0x058a_c000 | (rd * 4);
                    native_count += 1;
                }
            }
            DecodedOp::BlockTransfer(word) => {
                native_count = emit_safe_block_transfer(
                    word,
                    preserve_flags,
                    native_image,
                    native_count,
                    body_limit,
                )?;
            }
            DecodedOp::PushLr { rlist } => {
                native_count = emit_push_lr(
                    rlist,
                    preserve_flags,
                    native_image,
                    native_count,
                    body_limit,
                )?;
            }
            DecodedOp::AddSpToReg { rd, imm8 } => {
                let needed = if imm8 == 0 { 1 } else { 2 };
                if native_count + needed > body_limit {
                    return None;
                }
                native_image[native_count] = 0xe59a_0034 | (rd << 12); // LDR rd, [r10, #52]
                native_count += 1;
                if imm8 != 0 {
                    // rot=15 (ROR 30 == LSL 2) encodes imm8 * 4 exactly.
                    native_image[native_count] = 0xe280_0f00 | (rd << 16) | (rd << 12) | imm8;
                    native_count += 1;
                }
            }
            DecodedOp::LoadConst { cond, rd, val } => {
                let high_rd = rd >= 10;
                let dst = if high_rd { 12 } else { rd };
                let needed = (if val <= 0xffff { 1 } else { 2 }) + usize::from(high_rd);
                if native_count + needed > body_limit {
                    return None;
                }
                native_image[native_count] = encode_movw(cond, dst, val & 0xffff);
                native_count += 1;
                if val > 0xffff {
                    native_image[native_count] = encode_movt(cond, dst, val >> 16);
                    native_count += 1;
                }
                if high_rd {
                    native_image[native_count] = (cond << 28) | 0x058a_c000 | (rd * 4);
                    native_count += 1;
                }
            }
            DecodedOp::AddConstToReg { rd, val } => {
                let mov_words = if val <= 0xffff { 1 } else { 2 };
                if rd <= 9 {
                    if native_count + mov_words + 1 > body_limit {
                        return None;
                    }
                    native_image[native_count] = encode_movw(0xe, 12, val & 0xffff);
                    native_count += 1;
                    if val > 0xffff {
                        native_image[native_count] = encode_movt(0xe, 12, val >> 16);
                        native_count += 1;
                    }
                    native_image[native_count] = 0xe080_000c | (rd << 16) | (rd << 12); // ADD rd, rd, r12
                    native_count += 1;
                } else {
                    if native_count + mov_words + 5 > body_limit {
                        return None;
                    }
                    native_image[native_count] = 0xe52d_0004; // STR r0, [sp, #-4]!
                    native_image[native_count + 1] = 0xe59a_0000 | (rd * 4); // LDR r0, [r10, #(rd*4)]
                    native_count += 2;
                    native_image[native_count] = encode_movw(0xe, 12, val & 0xffff);
                    native_count += 1;
                    if val > 0xffff {
                        native_image[native_count] = encode_movt(0xe, 12, val >> 16);
                        native_count += 1;
                    }
                    native_image[native_count] = 0xe080_000c; // ADD r0, r0, r12
                    native_image[native_count + 1] = 0xe58a_0000 | (rd * 4); // STR r0, [r10, #(rd*4)]
                    native_image[native_count + 2] = 0xe49d_0004; // LDR r0, [sp], #4
                    native_count += 3;
                }
            }
            DecodedOp::AdjustSp { is_sub, imm7 } => {
                if imm7 == 0 {
                    if native_count + 1 > body_limit {
                        return None;
                    }
                    native_image[native_count] = 0xe1a0_0000; // NOP
                    native_count += 1;
                } else {
                    if native_count + 3 > body_limit {
                        return None;
                    }
                    native_image[native_count] = 0xe59a_c034; // LDR r12, [r10, #52]
                    let dp = if is_sub { 0xe24c_cf00 } else { 0xe28c_cf00 };
                    native_image[native_count + 1] = dp | imm7; // ADD/SUB r12, r12, #(imm7 * 4)
                    native_image[native_count + 2] = 0xe58a_c034; // STR r12, [r10, #52]
                    native_count += 3;
                }
            }
            DecodedOp::BackwardLoop { cond, target_idx, target_pc, fallthrough_pc } => {
                let l = (ops.len() - target_idx) as u32;
                let idx = native_count;
                let inv_cond = cond ^ 1;
                let loop_has_store = ops[..i].iter().any(|o| match *o {
                    DecodedOp::LoadStore(w) | DecodedOp::BlockTransfer(w) => ((w >> 20) & 1) == 0,
                    DecodedOp::PushLr { .. } => true,
                    _ => false,
                });
                let smc_extra = if loop_has_store { 3 } else { 0 };
                if flags_live_before_target {
                    if idx + 22 + smc_extra > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[idx] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[idx + 1] = 0xe24c_c000 | (l & 0xff); // sub r12, r12, #L
                    native_image[idx + 2] = 0xe58a_c044; // str r12, [r10, #68]
                    native_image[idx + 3] = (inv_cond << 28) | 0x0a00_0000 | (7 + smc_extra as u32); // b{c^1} .Lexit_fallthrough
                    native_image[idx + 4] = 0xe10f_c000; // mrs r12, CPSR
                    native_image[idx + 5] = 0xe58a_c054; // str r12, [r10, #84]
                    native_image[idx + 6] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[idx + 7] = 0xe35c_0000 | (l & 0xff); // cmp r12, #L
                    native_image[idx + 8] = 0x3a00_0000 | (6 + smc_extra as u32); // blo .Lexit_budget
                    let mut p = idx + 9;
                    if loop_has_store {
                        native_image[p] = 0xe59a_c050; // ldr r12, [r10, #80] (smc_dirty)
                        native_image[p + 1] = 0xe35c_0000; // cmp r12, #0
                        native_image[p + 2] = 0x1a00_0006; // bne .Lexit_budget
                        p += 3;
                    }
                    native_image[p] = 0xe59a_c054; // ldr r12, [r10, #84]
                    native_image[p + 1] = 0xe128_f00c; // msr CPSR_f, r12
                    let b_start_off =
                        (loop_head_native_idx as i32 - (p as i32 + 4)) as u32 & 0x00ff_ffff;
                    native_image[p + 2] = 0xea00_0000 | b_start_off; // b loop_head
                    // .Lexit_fallthrough (p + 3)
                    native_image[p + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[p + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[p + 5] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[p + 6] = 0xe12f_ff1e; // bx lr
                    // .Lexit_budget (p + 7)
                    native_image[p + 7] = 0xe59a_c054; // ldr r12, [r10, #84]
                    native_image[p + 8] = 0xe128_f00c; // msr CPSR_f, r12
                    native_image[p + 9] = encode_movw(0xe, 12, target_pc & 0xffff);
                    native_image[p + 10] = encode_movt(0xe, 12, target_pc >> 16);
                    native_image[p + 11] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[p + 12] = 0xe12f_ff1e; // bx lr
                    native_count = p + 13;
                } else {
                    if idx + 20 + smc_extra > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[idx] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[idx + 1] = 0xe24c_c000 | (l & 0xff); // sub r12, r12, #L
                    native_image[idx + 2] = 0xe58a_c044; // str r12, [r10, #68]
                    native_image[idx + 3] = (inv_cond << 28) | 0x0a00_0000 | (5 + smc_extra as u32); // b{c^1} .Lexit_fallthrough
                    native_image[idx + 4] = 0xe10f_c000; // mrs r12, CPSR
                    native_image[idx + 5] = 0xe58a_c054; // str r12, [r10, #84]
                    native_image[idx + 6] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[idx + 7] = 0xe35c_0000 | (l & 0xff); // cmp r12, #L
                    native_image[idx + 8] = 0x3a00_0000 | (4 + smc_extra as u32); // blo .Lexit_budget
                    let mut p = idx + 9;
                    if loop_has_store {
                        native_image[p] = 0xe59a_c050; // ldr r12, [r10, #80] (smc_dirty)
                        native_image[p + 1] = 0xe35c_0000; // cmp r12, #0
                        native_image[p + 2] = 0x1a00_0004; // bne .Lexit_budget
                        p += 3;
                    }
                    let b_start_off =
                        (loop_head_native_idx as i32 - (p as i32 + 2)) as u32 & 0x00ff_ffff;
                    native_image[p] = 0xea00_0000 | b_start_off; // b loop_head
                    // .Lexit_fallthrough (p + 1)
                    native_image[p + 1] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[p + 2] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[p + 3] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[p + 4] = 0xe12f_ff1e; // bx lr
                    // .Lexit_budget (p + 5)
                    native_image[p + 5] = 0xe59a_c054; // ldr r12, [r10, #84]
                    native_image[p + 6] = 0xe128_f00c; // msr CPSR_f, r12
                    native_image[p + 7] = encode_movw(0xe, 12, target_pc & 0xffff);
                    native_image[p + 8] = encode_movt(0xe, 12, target_pc >> 16);
                    native_image[p + 9] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[p + 10] = 0xe12f_ff1e; // bx lr
                    native_count = p + 11;
                }
                is_loop = true;
                out_loop_start_idx = target_idx;
                out_loop_target_pc = target_pc;
                writes_pc = true;
            }
            DecodedOp::TermBranch { cond, target_pc, fallthrough_pc } => {
                if cond == 0xe {
                    if native_count + 7 > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff); // sub r12, r12, #L
                    native_image[native_count + 2] = 0xe58a_c044; // str r12, [r10, #68]
                    native_image[native_count + 3] = encode_movw(0xe, 12, target_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, target_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[native_count + 6] = 0xe12f_ff1e; // bx lr
                    native_count += 7;
                } else {
                    if native_count + 9 > MAX_NATIVE_WORDS {
                        return None;
                    }
                    // Self-account ticks without touching CPSR, then branchless conditional next-PC select.
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 5] = encode_movw(cond, 12, target_pc & 0xffff);
                    native_image[native_count + 6] = encode_movt(cond, 12, target_pc >> 16);
                    native_image[native_count + 7] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[native_count + 8] = 0xe12f_ff1e; // bx lr
                    native_count += 9;
                }
                writes_pc = true;
            }
            DecodedOp::TermBl { cond, target_pc, return_lr, fallthrough_pc, switch_mode } => {
                if cond == 0xe {
                    let needed = if switch_mode != 0 { 14 } else { 10 };
                    if native_count + needed > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, return_lr & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, return_lr >> 16);
                    native_image[native_count + 5] = 0xe58a_c038; // str r12, [r10, #56] (ctx.regs[14] = LR)
                    native_image[native_count + 6] = encode_movw(0xe, 12, target_pc & 0xffff);
                    native_image[native_count + 7] = encode_movt(0xe, 12, target_pc >> 16);
                    native_image[native_count + 8] = 0xe58a_c03c; // str r12, [r10, #60] (ctx.regs[15] = target)
                    if switch_mode == 0 {
                        native_image[native_count + 9] = 0xe12f_ff1e; // bx lr (r12 = even target -> stay in burst!)
                        native_count += 10;
                    } else {
                        native_image[native_count + 9] = 0xe59a_c040; // ldr r12, [r10, #64] (ctx.cpsr)
                        native_image[native_count + 10] = if switch_mode < 0 {
                            0xe3cc_c020 // bic r12, r12, #0x20 (clear T -> ARM)
                        } else {
                            0xe38c_c020 // orr r12, r12, #0x20 (set T -> Thumb)
                        };
                        native_image[native_count + 11] = 0xe58a_c040; // str r12, [r10, #64]
                        native_image[native_count + 12] = 0xe3a0_c001; // mov r12, #1 (odd exit sentinel)
                        native_image[native_count + 13] = 0xe12f_ff1e; // bx lr
                        native_count += 14;
                    }
                } else {
                    // Conditional ARM BL{cond}: branchless LR/PC update preserving CPSR!
                    if switch_mode != 0 || native_count + 12 > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(cond, 12, return_lr & 0xffff);
                    native_image[native_count + 4] = encode_movt(cond, 12, return_lr >> 16);
                    native_image[native_count + 5] = (cond << 28) | 0x058a_c038; // str{cond} r12, [r10, #56]
                    native_image[native_count + 6] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 7] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 8] = encode_movw(cond, 12, target_pc & 0xffff);
                    native_image[native_count + 9] = encode_movt(cond, 12, target_pc >> 16);
                    native_image[native_count + 10] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[native_count + 11] = 0xe12f_ff1e; // bx lr
                    native_count += 12;
                }
                writes_pc = true;
            }
            DecodedOp::TermBx { rm, link_lr } => {
                if rm == 15 {
                    // Thumb `BX pc` (`0x4778`): switch unconditionally to ARM at `(pc + 4) & !3` without touching LR.
                    // `link_lr` carries the precomputed aligned ARM target address.
                    let target_pc = link_lr?;
                    if native_count + 11 > MAX_NATIVE_WORDS {
                        return None;
                    }
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, target_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, target_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c; // str r12, [r10, #60]
                    native_image[native_count + 6] = 0xe59a_c040; // ldr r12, [r10, #64]
                    native_image[native_count + 7] = 0xe3cc_c020; // bic r12, r12, #0x20 (clear T -> ARM)
                    native_image[native_count + 8] = 0xe58a_c040; // str r12, [r10, #64]
                    native_image[native_count + 9] = 0xe3a0_c001; // mov r12, #1 (odd exit sentinel)
                    native_image[native_count + 10] = 0xe12f_ff1e; // bx lr
                    native_count += 11;
                    writes_pc = true;
                    continue;
                }
                let prefix = match (rm, link_lr) {
                    (14, Some(_)) => 11, // 3 ticks + 2 cpsr + 6 (ldr old lr, push, movw/movt/str new lr, pop)
                    (_, Some(_)) => 9,   // 3 ticks + 2 cpsr + 4 (movw/movt/str lr, ldr/mov r12, rm)
                    (_, None) => 6,      // 3 ticks + 2 cpsr + 1 (ldr/mov r12)
                };
                if native_count + prefix + 17 > MAX_NATIVE_WORDS {
                    return None;
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_count += 5;
                match (rm, link_lr) {
                    (14, Some(ret_lr)) => {
                        native_image[native_count] = 0xe59a_c038; // ldr r12, [r10, #56] (old LR)
                        native_image[native_count + 1] = 0xe52d_c004; // str r12, [sp, #-4]!
                        native_image[native_count + 2] = encode_movw(0xe, 12, ret_lr & 0xffff);
                        native_image[native_count + 3] = encode_movt(0xe, 12, ret_lr >> 16);
                        native_image[native_count + 4] = 0xe58a_c038; // str r12, [r10, #56]
                        native_image[native_count + 5] = 0xe49d_c004; // ldr r12, [sp], #4
                        native_count += 6;
                    }
                    (_, Some(ret_lr)) => {
                        native_image[native_count] = encode_movw(0xe, 12, ret_lr & 0xffff);
                        native_image[native_count + 1] = encode_movt(0xe, 12, ret_lr >> 16);
                        native_image[native_count + 2] = 0xe58a_c038; // str r12, [r10, #56]
                        native_image[native_count + 3] = if rm >= 10 {
                            0xe59a_c000 | (rm * 4)
                        } else {
                            0xe1a0_c000 | rm
                        };
                        native_count += 4;
                    }
                    (_, None) => {
                        native_image[native_count] = if rm >= 10 {
                            0xe59a_c000 | (rm * 4)
                        } else {
                            0xe1a0_c000 | rm
                        };
                        native_count += 1;
                    }
                }
                native_count = emit_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                writes_pc = true;
            }
            DecodedOp::TermArmBx { cond, rm, link_lr, fallthrough_pc } => {
                let prefix = match (rm, link_lr) {
                    (14, Some(_)) => 11,
                    (_, Some(_)) => 9,
                    (_, None) => 6,
                };
                let cond_extra = if cond != 0xe { 1 + 7 } else { 0 };
                if native_count + cond_extra + prefix + 17 > MAX_NATIVE_WORDS {
                    return None;
                }
                let branch_idx = native_count;
                if cond != 0xe {
                    native_count += 1; // placeholder for b{cond^1} .Lnot_taken
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_count += 5;
                match (rm, link_lr) {
                    (14, Some(ret_lr)) => {
                        native_image[native_count] = 0xe59a_c038; // ldr r12, [r10, #56] (old LR)
                        native_image[native_count + 1] = 0xe52d_c004; // str r12, [sp, #-4]!
                        native_image[native_count + 2] = encode_movw(0xe, 12, ret_lr & 0xffff);
                        native_image[native_count + 3] = encode_movt(0xe, 12, ret_lr >> 16);
                        native_image[native_count + 4] = 0xe58a_c038; // str r12, [r10, #56]
                        native_image[native_count + 5] = 0xe49d_c004; // ldr r12, [sp], #4
                        native_count += 6;
                    }
                    (_, Some(ret_lr)) => {
                        native_image[native_count] = encode_movw(0xe, 12, ret_lr & 0xffff);
                        native_image[native_count + 1] = encode_movt(0xe, 12, ret_lr >> 16);
                        native_image[native_count + 2] = 0xe58a_c038; // str r12, [r10, #56]
                        native_image[native_count + 3] = if rm >= 10 {
                            0xe59a_c000 | (rm * 4) // ldr r12, [r10, #(rm * 4)]
                        } else {
                            0xe1a0_c000 | rm // mov r12, rm
                        };
                        native_count += 4;
                    }
                    (_, None) => {
                        native_image[native_count] = if rm >= 10 {
                            0xe59a_c000 | (rm * 4)
                        } else {
                            0xe1a0_c000 | rm
                        };
                        native_count += 1;
                    }
                }
                native_count = emit_arm_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                if cond != 0xe {
                    let off = (native_count as i32 - (branch_idx as i32 + 2)) as u32 & 0x00ff_ffff;
                    native_image[branch_idx] = ((cond ^ 1) << 28) | 0x0a00_0000 | off;
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c;
                    native_image[native_count + 6] = 0xe12f_ff1e;
                    native_count += 7;
                }
                writes_pc = true;
            }
            DecodedOp::TermArmMovPc { cond, rm, fallthrough_pc } => {
                // ARMv7 `MOV{cond} pc, Rm` (`S=0`) executes `ALUWritePC` -> `BXWritePC`:
                // bit0 == 1 switches cleanly to Thumb (`PC = Rm & !1`, `CPSR.T = 1`),
                // bit0 == 0 stays in ARM (`PC = Rm & !3`, `CPSR.T = 0`).
                let cond_extra = if cond != 0xe { 1 + 7 } else { 0 };
                if native_count + cond_extra + 6 + 17 > MAX_NATIVE_WORDS {
                    return None;
                }
                let branch_idx = native_count;
                if cond != 0xe {
                    native_count += 1; // placeholder for b{cond^1} .Lnot_taken
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_image[native_count + 5] = if rm >= 10 {
                    0xe59a_c000 | (rm * 4) // ldr r12, [r10, #(rm * 4)]
                } else {
                    0xe1a0_c000 | rm // mov r12, rm
                };
                native_count += 6;
                native_count = emit_arm_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                if cond != 0xe {
                    let off = (native_count as i32 - (branch_idx as i32 + 2)) as u32 & 0x00ff_ffff;
                    native_image[branch_idx] = ((cond ^ 1) << 28) | 0x0a00_0000 | off;
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c;
                    native_image[native_count + 6] = 0xe12f_ff1e;
                    native_count += 7;
                }
                writes_pc = true;
            }
            DecodedOp::TermArmLdrPc { word, pc_val, fallthrough_pc } => {
                let cond = word >> 28;
                let op = (word >> 25) & 7;
                let u = (word >> 23) & 1;
                let rn = (word >> 16) & 15;
                let rm = word & 15;
                if native_count + 47 > MAX_NATIVE_WORDS {
                    return None;
                }
                let branch_idx = native_count;
                if cond != 0xe {
                    native_count += 1; // placeholder for b{cond^1} .Lnot_taken
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_count += 5;

                if rn == 15 {
                    native_image[native_count] = encode_movw(0xe, 12, pc_val & 0xffff);
                    native_image[native_count + 1] = encode_movt(0xe, 12, pc_val >> 16);
                    native_count += 2;
                } else if rn >= 10 {
                    native_image[native_count] = 0xe59a_c000 | (rn * 4);
                    native_count += 1;
                } else {
                    native_image[native_count] = 0xe1a0_c000 | rn;
                    native_count += 1;
                }

                if op == 2 {
                    let mut adj = [0u32; 4];
                    let mut adj_n = 0usize;
                    emit_offset_adjust(&mut adj, &mut adj_n, 12, 12, u, 2, word, 0);
                    native_image[native_count..native_count + adj_n].copy_from_slice(&adj[..adj_n]);
                    native_count += adj_n;
                } else if rm >= 10 {
                    native_image[native_count] = 0xe52d_0004; // str r0, [sp, #-4]!
                    native_image[native_count + 1] = 0xe59a_0000 | (rm * 4);
                    native_count += 2;
                    let mut adj = [0u32; 2];
                    let mut adj_n = 0usize;
                    emit_offset_adjust(&mut adj, &mut adj_n, 12, 12, u, 3, word, 0);
                    native_image[native_count..native_count + adj_n].copy_from_slice(&adj[..adj_n]);
                    native_count += adj_n;
                    native_image[native_count] = 0xe49d_0004; // ldr r0, [sp], #4
                    native_count += 1;
                } else {
                    let mut adj = [0u32; 2];
                    let mut adj_n = 0usize;
                    emit_offset_adjust(&mut adj, &mut adj_n, 12, 12, u, 3, word, rm);
                    native_image[native_count..native_count + adj_n].copy_from_slice(&adj[..adj_n]);
                    native_count += adj_n;
                }

                // Bounds-checked ARMv5 word load (with unaligned ROR) from EA in r12 into r12.
                native_image[native_count] = 0xe52d_0004;      // str   r0, [sp, #-4]!
                native_image[native_count + 1] = 0xe3cc_0003;  // bic   r0, r12, #3
                native_image[native_count + 2] = 0xe350_0506;  // cmp   r0, #0x01800000
                native_image[native_count + 3] = 0x23a0_0000;  // movcs r0, #0
                native_image[native_count + 4] = 0x308b_0000;  // addcc r0, r11, r0
                native_image[native_count + 5] = 0x3590_0000;  // ldrcc r0, [r0]
                native_image[native_count + 6] = 0xe20c_c003;  // and   r12, r12, #3
                native_image[native_count + 7] = 0xe1a0_c18c;  // mov   r12, r12, lsl #3
                native_image[native_count + 8] = 0xe1a0_0c70;  // mov   r0, r0, ror r12
                native_image[native_count + 9] = 0xe1a0_c000;  // mov   r12, r0
                native_image[native_count + 10] = 0xe49d_0004; // ldr   r0, [sp], #4
                native_count += 11;

                native_count = emit_arm_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                if cond != 0xe {
                    let off = (native_count as i32 - (branch_idx as i32 + 2)) as u32 & 0x00ff_ffff;
                    native_image[branch_idx] = ((cond ^ 1) << 28) | 0x0a00_0000 | off;
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c;
                    native_image[native_count + 6] = 0xe12f_ff1e;
                    native_count += 7;
                }
                writes_pc = true;
            }
            DecodedOp::TermPopPc { rlist } => {
                let mut regs = [0u32; 8];
                let mut k_lo = 0usize;
                for r in 0..8u32 {
                    if (rlist & (1 << r)) != 0 {
                        regs[k_lo] = r;
                        k_lo += 1;
                    }
                }
                let total = k_lo + 1;
                let bytes = (total as u32) * 4;
                let span = bytes - 1;
                // 3 ticks + 2 cpsr + 5 sp/bounds + 2*k_lo loads + 2 pc load + 4 sp update
                // + 2 (ands/beq) + (6 + k_lo) unaligned rotation + 1 pop r12 + 17 interworking
                let needed = 3 + 2 + 5 + 2 * k_lo + 2 + 4 + 2 + (6 + k_lo) + 1 + 17;
                if native_count + needed > MAX_NATIVE_WORDS {
                    return None;
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_image[native_count + 5] = 0xe59a_c034; // ldr r12, [r10, #52] (SP)
                native_image[native_count + 6] = 0xe3cc_c003; // bic r12, r12, #3
                native_image[native_count + 7] = 0xe29c_c000 | span; // ADDS r12, r12, #span
                native_image[native_count + 8] = 0x335c_0506; // CMPCC r12, #0x01800000
                native_image[native_count + 9] = 0x308b_c00c; // ADDCC r12, r11, r12
                native_count += 10;
                for (j, &r) in regs[..k_lo].iter().enumerate() {
                    let neg_off = span - (j as u32 * 4);
                    native_image[native_count] = 0x351c_0000 | (r << 12) | neg_off; // LDRCC r, [r12, #-neg_off]
                    native_image[native_count + 1] = 0x23a0_0000 | (r << 12); // MOVCS r, #0
                    native_count += 2;
                }
                // Pop saved_pc from highest word ([r12, #-3]) into r12.
                native_image[native_count] = 0x351c_c003; // LDRCC r12, [r12, #-3]
                native_image[native_count + 1] = 0x23a0_c000; // MOVCS r12, #0
                // Spill saved_pc on host stack while updating guest SP.
                native_image[native_count + 2] = 0xe52d_c004; // STR r12, [sp, #-4]!
                native_image[native_count + 3] = 0xe59a_c034; // LDR r12, [r10, #52]
                native_image[native_count + 4] = 0xe28c_c000 | bytes; // ADD r12, r12, #bytes
                native_image[native_count + 5] = 0xe58a_c034; // STR r12, [r10, #52]
                // Rotate popped words when guest SP was unaligned (zero cost on aligned SP).
                native_image[native_count + 6] = 0xe21c_c003; // ANDS r12, r12, #3
                native_image[native_count + 7] = 0x0a00_0000 | ((5 + k_lo) as u32); // BEQ past 6+k_lo insns
                native_image[native_count + 8] = 0xe1a0_c18c; // MOV r12, r12, LSL #3
                native_count += 9;
                for &r in &regs[..k_lo] {
                    native_image[native_count] = 0xe1a0_0c70 | (r << 12) | r; // MOV r, r, ROR r12
                    native_count += 1;
                }
                native_image[native_count] = 0xe52d_0004; // STR r0, [sp, #-4]!
                native_image[native_count + 1] = 0xe59d_0004; // LDR r0, [sp, #4] (saved_pc)
                native_image[native_count + 2] = 0xe1a0_0c70; // MOV r0, r0, ROR r12
                native_image[native_count + 3] = 0xe58d_0004; // STR r0, [sp, #4]
                native_image[native_count + 4] = 0xe49d_0004; // LDR r0, [sp], #4
                native_image[native_count + 5] = 0xe49d_c004; // LDR r12, [sp], #4 (saved_pc)
                native_count += 6;
                native_count = emit_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                writes_pc = true;
            }
            DecodedOp::TermArmPopPc { cond, rlist, sp_inc, fallthrough_pc } => {
                let mut lo_regs = [0u32; 10];
                let mut k_lo = 0usize;
                for r in 0..10u32 {
                    if (rlist & (1 << r)) != 0 {
                        lo_regs[k_lo] = r;
                        k_lo += 1;
                    }
                }
                let mut hi_regs = [0u32; 4];
                let mut k_hi = 0usize;
                for r in [10u32, 11, 12, 14] {
                    if (rlist & (1 << r)) != 0 {
                        hi_regs[k_hi] = r;
                        k_hi += 1;
                    }
                }
                let total = k_lo + k_hi + 1; // lo + hi + pc
                let bytes = (total as u32) * 4;
                let span = bytes - 1;
                let hi_load = if k_hi > 0 { 2 + 3 * k_hi } else { 0 };
                let rot_insns = 6 + k_lo + 3 * k_hi;
                let cond_extra = if cond != 0xe { 1 + 7 } else { 0 };
                let needed = cond_extra + 3 + 2 + 5 + 2 * k_lo + hi_load + 2 + 4 + 2 + rot_insns + 1 + 17;
                if native_count + needed > MAX_NATIVE_WORDS {
                    return None;
                }
                let branch_idx = native_count;
                if cond != 0xe {
                    native_count += 1; // placeholder for b{cond^1} .Lnot_taken
                }
                native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
                native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                native_image[native_count + 2] = 0xe58a_c044;
                native_image[native_count + 3] = 0xe10f_c000; // mrs r12, CPSR
                native_image[native_count + 4] = 0xe58a_c054; // str r12, [r10, #84]
                native_image[native_count + 5] = 0xe59a_c034; // ldr r12, [r10, #52] (SP)
                native_image[native_count + 6] = 0xe3cc_c003; // bic r12, r12, #3
                native_image[native_count + 7] = 0xe29c_c000 | span; // ADDS r12, r12, #span
                native_image[native_count + 8] = 0x335c_0506; // CMPCC r12, #0x01800000
                native_image[native_count + 9] = 0x308b_c00c; // ADDCC r12, r11, r12
                native_count += 10;
                for (j, &r) in lo_regs[..k_lo].iter().enumerate() {
                    let neg_off = span - (j as u32 * 4);
                    native_image[native_count] = 0x351c_0000 | (r << 12) | neg_off;
                    native_image[native_count + 1] = 0x23a0_0000 | (r << 12);
                    native_count += 2;
                }
                if k_hi > 0 {
                    native_image[native_count] = 0xe52d_0004; // STR r0, [sp, #-4]!
                    native_count += 1;
                    for (idx, &r) in hi_regs[..k_hi].iter().enumerate() {
                        let neg_off = span - ((k_lo + idx) as u32 * 4);
                        native_image[native_count] = 0x351c_0000 | neg_off; // LDRCC r0, [r12, #-neg_off]
                        native_image[native_count + 1] = 0x23a0_0000; // MOVCS r0, #0
                        native_image[native_count + 2] = 0xe58a_0000 | (r * 4); // STR r0, [r10, #(r*4)]
                        native_count += 3;
                    }
                    native_image[native_count] = 0xe49d_0004; // LDR r0, [sp], #4
                    native_count += 1;
                }
                // Pop saved_pc from highest word ([r12, #-3]) into r12.
                native_image[native_count] = 0x351c_c003; // LDRCC r12, [r12, #-3]
                native_image[native_count + 1] = 0x23a0_c000; // MOVCS r12, #0
                native_image[native_count + 2] = 0xe52d_c004; // STR r12, [sp, #-4]!
                native_image[native_count + 3] = 0xe59a_c034; // LDR r12, [r10, #52]
                native_image[native_count + 4] = 0xe28c_cf00 | (sp_inc >> 2); // ADD r12, r12, #sp_inc (rot=15 -> <<2)
                native_image[native_count + 5] = 0xe58a_c034; // STR r12, [r10, #52]
                // Rotate popped words when guest SP was unaligned (zero cost on aligned SP).
                native_image[native_count + 6] = 0xe21c_c003; // ANDS r12, r12, #3
                native_image[native_count + 7] = 0x0a00_0000 | ((rot_insns - 1) as u32);
                native_image[native_count + 8] = 0xe1a0_c18c; // MOV r12, r12, LSL #3
                native_count += 9;
                for &r in &lo_regs[..k_lo] {
                    native_image[native_count] = 0xe1a0_0c70 | (r << 12) | r;
                    native_count += 1;
                }
                native_image[native_count] = 0xe52d_0004; // STR r0, [sp, #-4]!
                native_count += 1;
                for &r in &hi_regs[..k_hi] {
                    native_image[native_count] = 0xe59a_0000 | (r * 4);
                    native_image[native_count + 1] = 0xe1a0_0c70;
                    native_image[native_count + 2] = 0xe58a_0000 | (r * 4);
                    native_count += 3;
                }
                native_image[native_count] = 0xe59d_0004; // LDR r0, [sp, #4] (saved_pc)
                native_image[native_count + 1] = 0xe1a0_0c70; // MOV r0, r0, ROR r12
                native_image[native_count + 2] = 0xe58d_0004; // STR r0, [sp, #4]
                native_image[native_count + 3] = 0xe49d_0004; // LDR r0, [sp], #4
                native_image[native_count + 4] = 0xe49d_c004; // LDR r12, [sp], #4 (saved_pc)
                native_count += 5;
                native_count = emit_arm_interworking_return(native_image, native_count, MAX_NATIVE_WORDS, 3)?;
                if cond != 0xe {
                    let off = (native_count as i32 - (branch_idx as i32 + 2)) as u32 & 0x00ff_ffff;
                    native_image[branch_idx] = ((cond ^ 1) << 28) | 0x0a00_0000 | off;
                    native_image[native_count] = 0xe59a_c044;
                    native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff);
                    native_image[native_count + 2] = 0xe58a_c044;
                    native_image[native_count + 3] = encode_movw(0xe, 12, fallthrough_pc & 0xffff);
                    native_image[native_count + 4] = encode_movt(0xe, 12, fallthrough_pc >> 16);
                    native_image[native_count + 5] = 0xe58a_c03c;
                    native_image[native_count + 6] = 0xe12f_ff1e;
                    native_count += 7;
                }
                writes_pc = true;
            }
        }
    }

    if !has_terminator {
        // Self-accounting straight-line epilogue: deduct ticks, write end_pc, return with r12 = end_pc (even!).
        native_image[native_count] = 0xe59a_c044; // ldr r12, [r10, #68]
        native_image[native_count + 1] = 0xe24c_c000 | (block_ticks & 0xff); // sub r12, r12, #L
        native_image[native_count + 2] = 0xe58a_c044; // str r12, [r10, #68]
        native_image[native_count + 3] = encode_movw(0xe, 12, end_pc & 0xffff);
        native_image[native_count + 4] = encode_movt(0xe, 12, end_pc >> 16);
        native_image[native_count + 5] = 0xe58a_c03c; // str r12, [r10, #60]
        native_image[native_count + 6] = 0xe12f_ff1e; // bx lr
        native_count += 7;
        writes_pc = true;
    }

    Some((
        native_count,
        is_loop,
        out_loop_start_idx,
        out_loop_target_pc,
        writes_pc,
    ))
}

#[inline]
fn is_chainable_terminator(op: &DecodedOp) -> bool {
    matches!(
        op,
        DecodedOp::BackwardLoop { .. }
            | DecodedOp::TermBranch { .. }
            | DecodedOp::TermBl { .. }
            | DecodedOp::TermBx { .. }
            | DecodedOp::TermArmBx { .. }
            | DecodedOp::TermArmMovPc { .. }
            | DecodedOp::TermArmLdrPc { .. }
            | DecodedOp::TermPopPc { .. }
            | DecodedOp::TermArmPopPc { .. }
    )
}

pub struct JitCompiler;
impl JitCompiler {
    /// ARM-state only. Explicit alignment/budget/range gates, capped allocation.
    /// Unsupported instructions terminate the image BEFORE their execution.
    /// The private scheduler separately establishes mode, budget, code validity
    /// and exclusive VM ownership before the native backend uses an image.
    pub fn compile_block(mem: &Memory, start_pc: u32, max_instructions: usize) -> Option<JitBlock> {
        Self::compile_at_least(mem, start_pc, max_instructions, 1)
    }

    fn compile_at_least(mem: &Memory, start_pc: u32, max_instructions: usize, minimum: usize) -> Option<JitBlock> {
        Self::compile_at_least_bounded(mem, start_pc, max_instructions, minimum, LINEAR_MEMORY_SIZE)
    }

    pub(super) fn compile_at_least_bounded(
        mem: &Memory,
        start_pc: u32,
        max_instructions: usize,
        minimum: usize,
        pc_end_limit: u32,
    ) -> Option<JitBlock> {
        let pc_limit = pc_end_limit.min(LINEAR_MEMORY_SIZE);
        if max_instructions == 0 || start_pc & 3 != 0 || pc_limit < 4 || start_pc > pc_limit - 4 {
            return None;
        }
        let limit = max_instructions.min(64);
        let mut guest_image = [0u32; 64];
        let mut ops = [DecodedOp::Alu(0); 64];
        let mut guest_count = 0usize;
        let mut min_native_est = 0usize;
        let mut has_store = false;
        let mut pc = start_pc;

        while guest_count < limit && pc <= pc_limit - 4 {
            let word = mem.read(ConstPtr::from_bits(pc));
            let decoded = if (word & 0xfd70_f000) == 0xf550_f000 {
                // ARMv5TE PLD unconditional preload hint -> NOP
                min_native_est += 1;
                DecodedOp::Alu(0xe1a0_0000)
            } else if supported_alu(word) || supported_multiply(word) {
                min_native_est += 1;
                DecodedOp::Alu(word)
            } else if supported_high_reg_alu(word) {
                min_native_est += 2;
                DecodedOp::HighRegAlu(word)
            } else if supported_high_reg_mul(word) {
                min_native_est += 2;
                DecodedOp::HighRegMul(word)
            } else if let Some(pc_val) = decode_arm_pc_rel_alu(word, pc) {
                min_native_est += if pc_val <= 0xffff { 2 } else { 3 };
                DecodedOp::PcRelAlu { word, pc_val }
            } else if let Some((cond, rd, val)) =
                decode_arm_adr(word, pc).or_else(|| decode_arm_mov_rd_pc(word, pc))
            {
                min_native_est += (if val <= 0xffff { 1 } else { 2 }) + usize::from(rd >= 10);
                DecodedOp::LoadConst { cond, rd, val }
            } else if supported_load_store(word) {
                let cond = word >> 28;
                let rn = (word >> 16) & 15;
                let rd = (word >> 12) & 15;
                if rn <= 14 {
                    if ((word >> 20) & 1) == 0 {
                        has_store = true;
                    }
                    min_native_est += if cond != 0xe { 5 } else { 4 };
                    DecodedOp::LoadStore(word)
                } else if rn == 15 {
                    let u = (word >> 23) & 1;
                    let offset = word & 0xfff;
                    let target_addr = if u == 1 {
                        pc.wrapping_add(8).wrapping_add(offset)
                    } else {
                        pc.wrapping_add(8).wrapping_sub(offset)
                    };
                    if target_addr > LINEAR_MEMORY_SIZE - 4 {
                        break;
                    }
                    let is_byte = ((word >> 22) & 1) == 1;
                    min_native_est += (if target_addr < 4096 && !is_byte { 1 } else { 3 })
                        + usize::from(rd >= 10);
                    DecodedOp::PcRelLoad { cond, rd, target_addr, is_byte }
                } else {
                    break;
                }
            } else if supported_block_transfer(word) {
                if ((word >> 20) & 1) == 0 {
                    has_store = true;
                }
                min_native_est += block_transfer_min_words(word);
                DecodedOp::BlockTransfer(word)
            } else if let Some((cond, rlist, sp_inc)) = decode_arm_pop_pc(word) {
                guest_image[guest_count] = word;
                ops[guest_count] = DecodedOp::TermArmPopPc {
                    cond,
                    rlist,
                    sp_inc,
                    fallthrough_pc: pc.wrapping_add(4),
                };
                guest_count += 1;
                break;
            } else if let Some((cond, target)) = decode_arm_branch(word, pc) {
                if cond < 14
                    && target >= start_pc
                    && target < pc
                    && ((target - start_pc) & 3) == 0
                    && guest_count > 0
                {
                    let target_idx = ((target - start_pc) >> 2) as usize;
                    guest_image[guest_count] = word;
                    ops[guest_count] = DecodedOp::BackwardLoop {
                        cond,
                        target_idx,
                        target_pc: target,
                        fallthrough_pc: pc.wrapping_add(4),
                    };
                    guest_count += 1;
                } else {
                    guest_image[guest_count] = word;
                    ops[guest_count] = DecodedOp::TermBranch {
                        cond,
                        target_pc: target,
                        fallthrough_pc: pc.wrapping_add(4),
                    };
                    guest_count += 1;
                }
                break;
            } else if let Some((cond, target_pc, switch_to_thumb)) = decode_arm_bl(word, pc) {
                guest_image[guest_count] = word;
                ops[guest_count] = DecodedOp::TermBl {
                    cond,
                    target_pc,
                    return_lr: pc.wrapping_add(4),
                    fallthrough_pc: pc.wrapping_add(4),
                    switch_mode: if switch_to_thumb { 1 } else { 0 },
                };
                guest_count += 1;
                break;
            } else if let Some((cond, rm, link_lr)) = decode_arm_bx(word, pc).filter(|&(_, rm, _)| rm == 14 || !has_store) {
                guest_image[guest_count] = word;
                ops[guest_count] = DecodedOp::TermArmBx {
                    cond,
                    rm,
                    link_lr,
                    fallthrough_pc: pc.wrapping_add(4),
                };
                guest_count += 1;
                break;
            } else if let Some((cond, rm)) = decode_arm_mov_pc(word).filter(|&(_, rm)| rm == 14 || !has_store) {
                guest_image[guest_count] = word;
                ops[guest_count] = DecodedOp::TermArmMovPc {
                    cond,
                    rm,
                    fallthrough_pc: pc.wrapping_add(4),
                };
                guest_count += 1;
                break;
            } else if !has_store && decode_arm_ldr_pc(word) {
                guest_image[guest_count] = word;
                ops[guest_count] = DecodedOp::TermArmLdrPc {
                    word,
                    pc_val: pc.wrapping_add(8),
                    fallthrough_pc: pc.wrapping_add(4),
                };
                guest_count += 1;
                break;
            } else {
                break;
            };

            if min_native_est > MAX_NATIVE_WORDS {
                break;
            }
            guest_image[guest_count] = word;
            ops[guest_count] = decoded;
            guest_count += 1;
            pc += 4;
        }

        let mut native_image = [0u32; MAX_NATIVE_WORDS];
        let mut k = guest_count;
        while k > 0 {
            let eff_min = if k == 1 && is_chainable_terminator(&ops[0]) { 1 } else { minimum };
            if k < eff_min {
                break;
            }
            let end_pc = start_pc + (k as u32) * 4;
            if let Some((native_count, is_loop, loop_start_idx, loop_target_pc, writes_pc)) =
                try_emit_ops(&ops[..k], end_pc, &mut native_image)
            {
                let mut guest_bytes = Vec::with_capacity(k * 4);
                for w in &guest_image[..k] {
                    guest_bytes.extend_from_slice(&w.to_le_bytes());
                }
                return Some(JitBlock {
                    guest_start_pc: start_pc,
                    guest_end_pc: end_pc,
                    guest_bytes,
                    guest_words: guest_image[..k].to_vec(),
                    native_words: native_image[..native_count].to_vec(),
                    is_loop,
                    loop_start_idx,
                    loop_target_pc,
                    writes_pc,
                    is_thumb: false,
                    instruction_count: k,
                });
            }
            k -= 1;
        }
        None
    }

    pub fn compile_thumb_block(mem: &Memory, start_pc: u32, max_instructions: usize) -> Option<JitBlock> {
        Self::compile_thumb_at_least(mem, start_pc, max_instructions, 1)
    }

    pub fn compile_thumb_at_least(mem: &Memory, start_pc: u32, max_instructions: usize, minimum: usize) -> Option<JitBlock> {
        Self::compile_thumb_at_least_bounded(mem, start_pc, max_instructions, minimum, LINEAR_MEMORY_SIZE)
    }

    pub(super) fn compile_thumb_at_least_bounded(
        mem: &Memory,
        start_pc: u32,
        max_instructions: usize,
        minimum: usize,
        pc_end_limit: u32,
    ) -> Option<JitBlock> {
        let pc_limit = pc_end_limit.min(LINEAR_MEMORY_SIZE);
        if max_instructions == 0 || start_pc & 1 != 0 || pc_limit < 2 || start_pc > pc_limit - 2 {
            return None;
        }
        let limit = max_instructions.min(64);
        let mut halfwords = [0u16; 66];
        let mut hw_len = 0usize;
        let mut op_hw_end = [0usize; 64];
        let mut op_start_pc = [0u32; 64];
        let mut op_end_pc = [0u32; 64];
        let mut ops = [DecodedOp::Alu(0); 64];
        let mut guest_count = 0usize;
        let mut min_native_est = 0usize;
        let mut has_store = false;
        let mut pc = start_pc;

        while guest_count < limit && pc <= pc_limit - 2 {
            let halfword = mem.read::<u16, false>(ConstPtr::from_bits(pc));

            if let Some((cond, target)) = decode_thumb_branch(halfword, pc) {
                halfwords[hw_len] = halfword;
                hw_len += 1;
                op_hw_end[guest_count] = hw_len;
                op_start_pc[guest_count] = pc;
                op_end_pc[guest_count] = pc.wrapping_add(2);
                let intra_idx = if cond < 14 && target >= start_pc && target < pc && guest_count > 0
                {
                    op_start_pc[..guest_count]
                        .iter()
                        .position(|&p| p == target)
                } else {
                    None
                };
                if let Some(target_idx) = intra_idx {
                    ops[guest_count] = DecodedOp::BackwardLoop {
                        cond,
                        target_idx,
                        target_pc: target,
                        fallthrough_pc: pc.wrapping_add(2),
                    };
                } else {
                    ops[guest_count] = DecodedOp::TermBranch {
                        cond,
                        target_pc: target,
                        fallthrough_pc: pc.wrapping_add(2),
                    };
                }
                guest_count += 1;
                break;
            }

            // Format 19: 32-bit Thumb BL / BLX imm (11110_off_hi + 11111_off_lo / 11101_off_lo_0)
            if (halfword >> 11) == 0b11110 && pc_limit >= 4 && pc <= pc_limit - 4 {
                let h2 = mem.read::<u16, false>(ConstPtr::from_bits(pc + 2));
                let off_hi = ((halfword & 0x7ff) as u32) << 12;
                let signed_hi = if (halfword & 0x0400) != 0 { off_hi | 0xff80_0000 } else { off_hi };
                let off_lo = ((h2 & 0x7ff) as u32) << 1;
                let base = pc.wrapping_add(4).wrapping_add(signed_hi);
                let return_lr = pc.wrapping_add(4) | 1;
                let bl_target = if (h2 & 0xf800) == 0xf800 {
                    Some((base.wrapping_add(off_lo), false))
                } else if (h2 & 0xf801) == 0xe800 {
                    Some((base.wrapping_add(off_lo) & !3, true))
                } else {
                    None
                };
                if let Some((target_pc, switch_to_arm)) = bl_target {
                    halfwords[hw_len] = halfword;
                    halfwords[hw_len + 1] = h2;
                    hw_len += 2;
                    op_hw_end[guest_count] = hw_len;
                    op_end_pc[guest_count] = pc.wrapping_add(4);
                    ops[guest_count] = DecodedOp::TermBl {
                        cond: 0xe,
                        target_pc,
                        return_lr,
                        fallthrough_pc: pc.wrapping_add(4),
                        switch_mode: if switch_to_arm { -1 } else { 0 },
                    };
                    guest_count += 1;
                }
                break;
            }

            // Format 5: BX Rm / BLX Rm (010001_11_L_H2_Rm_000)
            // Supports Rm == 14 (LR), Rm == 15 (BX pc -> switch to ARM), and Rm <= 13 when !has_store.
            if (halfword & 0xff07) == 0x4700 {
                let rm = ((halfword >> 3) & 0xf) as u32;
                let is_blx = ((halfword >> 7) & 1) != 0;
                if rm == 15 && !is_blx {
                    halfwords[hw_len] = halfword;
                    hw_len += 1;
                    op_hw_end[guest_count] = hw_len;
                    op_end_pc[guest_count] = pc.wrapping_add(2);
                    ops[guest_count] = DecodedOp::TermBx {
                        rm: 15,
                        link_lr: Some(pc.wrapping_add(4) & !3),
                    };
                    guest_count += 1;
                } else if rm == 14 || (rm <= 13 && !has_store) {
                    halfwords[hw_len] = halfword;
                    hw_len += 1;
                    op_hw_end[guest_count] = hw_len;
                    op_end_pc[guest_count] = pc.wrapping_add(2);
                    ops[guest_count] = DecodedOp::TermBx {
                        rm,
                        link_lr: if is_blx { Some(pc.wrapping_add(2) | 1) } else { None },
                    };
                    guest_count += 1;
                }
                break;
            }

            // Format 14: POP {rlist, pc} (1011_1101_rlist) - terminating function return
            if (halfword >> 8) == 0b1011_1101 {
                halfwords[hw_len] = halfword;
                hw_len += 1;
                op_hw_end[guest_count] = hw_len;
                op_end_pc[guest_count] = pc.wrapping_add(2);
                ops[guest_count] = DecodedOp::TermPopPc { rlist: (halfword & 0xff) as u8 };
                guest_count += 1;
                break;
            }

            let decoded = if halfword == 0xbf00 {
                // Thumb NOP hint -> ARM NOP
                min_native_est += 1;
                DecodedOp::Alu(0xe1a0_0000)
            } else if (halfword >> 8) == 0b1011_0101 {
                // Format 14: PUSH {rlist, lr} (1011_0101_rlist) - non-terminating function prologue
                let rlist = (halfword & 0xff) as u8;
                has_store = true;
                min_native_est += 11 + rlist.count_ones() as usize + if rlist == 0 { 6 } else { 11 };
                DecodedOp::PushLr { rlist }
            } else if (halfword >> 10) == 0b010001 {
                // Format 5: High-register ADD (op=0), CMP (op=1), MOV (op=2) for r0..=r14,
                // plus ADD Rd, PC (op=0, rm=15) and MOV Rd, PC (op=2, rm=15).
                let op = (halfword >> 8) & 3;
                let h1 = (halfword >> 7) & 1;
                let h2 = (halfword >> 6) & 1;
                let rm = (((halfword >> 3) & 7) | (h2 << 3)) as u32;
                let rd = ((halfword & 7) | (h1 << 3)) as u32;
                if rd == 15 {
                    break;
                }
                if rm == 15 {
                    let pc_val = pc.wrapping_add(4);
                    match op {
                        0 => {
                            min_native_est += (if pc_val <= 0xffff { 1 } else { 2 })
                                + if rd <= 9 { 1 } else { 5 };
                            DecodedOp::AddConstToReg { rd, val: pc_val }
                        }
                        2 => {
                            min_native_est += (if pc_val <= 0xffff { 1 } else { 2 })
                                + usize::from(rd >= 10);
                            DecodedOp::LoadConst { cond: 0xe, rd, val: pc_val }
                        }
                        _ => break,
                    }
                } else {
                    let word = match op {
                        0 => 0xe080_0000 | (rd << 16) | (rd << 12) | rm, // ADD Rd, Rd, Rm (S=0)
                        1 => 0xe150_0000 | (rd << 16) | rm,               // CMP Rd, Rm     (S=1)
                        2 => 0xe1a0_0000 | (rd << 12) | rm,               // MOV Rd, Rm     (S=0)
                        _ => break,
                    };
                    if rm <= 9 && rd <= 9 {
                        min_native_est += 1;
                        DecodedOp::Alu(word)
                    } else {
                        debug_assert!(supported_high_reg_alu(word));
                        min_native_est += 2;
                        DecodedOp::HighRegAlu(word)
                    }
                }
            } else if (halfword >> 12) == 0b1100 {
                // Format 15: Multiple load/store (1100_L_Rb_rlist) -> LDMIA/STMIA Rb!, {rlist}
                let l = ((halfword >> 11) & 1) as u32;
                let rb = ((halfword >> 8) & 7) as u32;
                let rlist = (halfword & 0xff) as u32;
                if rlist == 0 {
                    break;
                }
                let rb_in_list = (rlist & (1 << rb)) != 0;
                if l == 0 && rb_in_list {
                    // UNPREDICTABLE in ARMv5 when Rb is not lowest; leave to interpreter.
                    break;
                }
                // For LDMIA with Rb in rlist, loaded value wins (no writeback: W=0).
                let w = if l == 1 && rb_in_list { 0u32 } else { 1u32 };
                let word = 0xe880_0000 | (w << 21) | (l << 20) | (rb << 16) | rlist;
                debug_assert!(supported_block_transfer(word));
                if l == 0 {
                    has_store = true;
                }
                min_native_est += block_transfer_min_words(word);
                DecodedOp::BlockTransfer(word)
            } else if (halfword >> 11) == 0b01001 {
                // Format 6: PC-relative load (01001_Rd_imm8)
                let rd = ((halfword >> 8) & 7) as u32;
                let imm8 = (halfword & 0xff) as u32;
                let target_addr = ((pc + 4) & !3) + imm8 * 4;
                if target_addr > LINEAR_MEMORY_SIZE - 4 {
                    break;
                }
                min_native_est += if target_addr < 4096 { 1 } else { 3 };
                DecodedOp::PcRelLoad { cond: 0xe, rd, target_addr, is_byte: false }
            } else if (halfword >> 12) == 0b1010 {
                // Format 12: Load address ADD Rd, PC/SP, #(imm8*4)
                let is_sp = ((halfword >> 11) & 1) != 0;
                let rd = ((halfword >> 8) & 7) as u32;
                let imm8 = (halfword & 0xff) as u32;
                if is_sp {
                    min_native_est += if imm8 == 0 { 1 } else { 2 };
                    DecodedOp::AddSpToReg { rd, imm8 }
                } else {
                    let val = ((pc.wrapping_add(4)) & !3).wrapping_add(imm8 * 4);
                    min_native_est += if val <= 0xffff { 1 } else { 2 };
                    DecodedOp::LoadConst { cond: 0xe, rd, val }
                }
            } else if (halfword >> 8) == 0b1011_0000 {
                // Format 13: ADD/SUB SP, #(imm7*4)
                let is_sub = ((halfword >> 7) & 1) != 0;
                let imm7 = (halfword & 0x7f) as u32;
                min_native_est += if imm7 == 0 { 1 } else { 3 };
                DecodedOp::AdjustSp { is_sub, imm7 }
            } else {
                let Some(word) = translate_thumb_instruction(halfword) else {
                    break;
                };
                if supported_alu(word) || supported_multiply(word) {
                    min_native_est += 1;
                    DecodedOp::Alu(word)
                } else if supported_load_store(word) && (word >> 28) == 0xe {
                    let rn = (word >> 16) & 15;
                    if rn > 9 && rn != 13 {
                        break;
                    }
                    if ((word >> 20) & 1) == 0 {
                        has_store = true;
                    }
                    min_native_est += 4;
                    DecodedOp::LoadStore(word)
                } else if supported_block_transfer(word) && (word >> 28) == 0xe {
                    if ((word >> 20) & 1) == 0 {
                        has_store = true;
                    }
                    min_native_est += block_transfer_min_words(word);
                    DecodedOp::BlockTransfer(word)
                } else {
                    break;
                }
            };

            if min_native_est > MAX_NATIVE_WORDS {
                break;
            }
            halfwords[hw_len] = halfword;
            hw_len += 1;
            op_hw_end[guest_count] = hw_len;
            op_start_pc[guest_count] = pc;
            op_end_pc[guest_count] = pc.wrapping_add(2);
            ops[guest_count] = decoded;
            guest_count += 1;
            pc += 2;
        }

        let mut native_image = [0u32; MAX_NATIVE_WORDS];
        let mut k = guest_count;
        while k > 0 {
            let eff_min = if k == 1 && is_chainable_terminator(&ops[0]) { 1 } else { minimum };
            if k < eff_min {
                break;
            }
            let end_pc = op_end_pc[k - 1];
            if let Some((native_count, is_loop, loop_start_idx, loop_target_pc, writes_pc)) =
                try_emit_ops(&ops[..k], end_pc, &mut native_image)
            {
                let hw_count = op_hw_end[k - 1];
                let mut guest_bytes = Vec::with_capacity(hw_count * 2);
                for &h in &halfwords[..hw_count] {
                    guest_bytes.extend_from_slice(&h.to_le_bytes());
                }
                return Some(JitBlock {
                    guest_start_pc: start_pc,
                    guest_end_pc: end_pc,
                    guest_bytes,
                    guest_words: Vec::new(),
                    native_words: native_image[..native_count].to_vec(),
                    is_loop,
                    loop_start_idx,
                    loop_target_pc,
                    writes_pc,
                    is_thumb: true,
                    instruction_count: k,
                });
            }
            k -= 1;
        }
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "jit_a9_test.rs"]
mod a9_test;

#[cfg(test)]
#[path = "jit_armv7_test.rs"]
mod armv7_test;

#[cfg(test)]
#[path = "jit_tests.rs"]
mod scheduling_tests;

#[cfg(test)]
mod tests {
    include!("jit_alignment_tests.rs");
    /// TEST ONLY: interpreter execution of the cached snapshot, not native ARM.
    pub(super) fn oracle_execute(ctx: &mut super::CpuContext, block: &super::JitBlock) -> Result<(), String> {
        use arm32_cpu::{Cpu, Memory as ArmMemory, Mode, reg};
        struct OracleMem<'a> {
            pc: u32,
            code_bytes: &'a [u8],
            mem_base: *mut u8,
        }
        impl ArmMemory for OracleMem<'_> {
            fn r8(&mut self, addr: u32) -> u8 {
                if addr >= self.pc && (addr as usize - self.pc as usize) < self.code_bytes.len() {
                    self.code_bytes[(addr - self.pc) as usize]
                } else if addr < LINEAR_MEMORY_SIZE && !self.mem_base.is_null() {
                    unsafe { *self.mem_base.add(addr as usize) }
                } else { 0 }
            }
            fn r16(&mut self, addr: u32) -> u16 {
                if addr >= self.pc && (addr as usize - self.pc as usize) + 2 <= self.code_bytes.len() {
                    let offset = (addr - self.pc) as usize;
                    u16::from_le_bytes([self.code_bytes[offset], self.code_bytes[offset + 1]])
                } else if addr <= LINEAR_MEMORY_SIZE - 2 && !self.mem_base.is_null() {
                    unsafe { (self.mem_base.add(addr as usize) as *const u16).read_unaligned() }
                } else { 0 }
            }
            fn r32(&mut self, addr: u32) -> u32 {
                if addr >= self.pc && (addr as usize - self.pc as usize) + 4 <= self.code_bytes.len() {
                    let offset = (addr - self.pc) as usize;
                    u32::from_le_bytes([
                        self.code_bytes[offset],
                        self.code_bytes[offset + 1],
                        self.code_bytes[offset + 2],
                        self.code_bytes[offset + 3],
                    ])
                } else if addr <= LINEAR_MEMORY_SIZE - 4 && !self.mem_base.is_null() {
                    unsafe { (self.mem_base.add(addr as usize) as *const u32).read_unaligned() }
                } else { 0 }
            }
            fn w8(&mut self, addr: u32, val: u8) {
                if addr < LINEAR_MEMORY_SIZE && !self.mem_base.is_null() {
                    unsafe { *self.mem_base.add(addr as usize) = val; }
                }
            }
            fn w16(&mut self, addr: u32, val: u16) {
                if addr <= LINEAR_MEMORY_SIZE - 2 && !self.mem_base.is_null() {
                    unsafe { (self.mem_base.add(addr as usize) as *mut u16).write_unaligned(val); }
                }
            }
            fn w32(&mut self, addr: u32, val: u32) {
                if addr <= LINEAR_MEMORY_SIZE - 4 && !self.mem_base.is_null() {
                    unsafe { (self.mem_base.add(addr as usize) as *mut u32).write_unaligned(val); }
                }
            }
        }
        let mut cpu = Cpu::new();
        for i in 0..16 { cpu.reg_set(Mode::User, i as u8, ctx.regs[i]); }
        if block.is_thumb() {
            cpu.reg_set(Mode::User, reg::CPSR, ctx.cpsr | 0x20);
        } else {
            cpu.reg_set(Mode::User, reg::CPSR, ctx.cpsr & !0x20);
        }
        let mem_base = super::TEST_MEM_BASE.with(|c| c.get());
        let mut image = OracleMem {
            pc: block.guest_start_pc(),
            code_bytes: block.guest_bytes(),
            mem_base,
        };
        if block.is_loop() {
            let mut steps = 0u32;
            let budget = ctx.ticks_remaining;
            let pre_ticks = block.loop_start_idx() as u32;
            let loop_ticks = (block.instruction_count() - block.loop_start_idx()) as u32;
            if budget >= pre_ticks + loop_ticks {
                for _ in 0..pre_ticks {
                    assert!(cpu.step(&mut image));
                    assert!(!cpu.pending_svc());
                }
                steps += pre_ticks;
                while steps + loop_ticks <= budget {
                    let current_pc = cpu.reg_get(Mode::User, reg::PC);
                    if current_pc < block.guest_start_pc() || current_pc >= block.guest_end_pc() {
                        break;
                    }
                    for _ in 0..loop_ticks {
                        assert!(cpu.step(&mut image));
                        assert!(!cpu.pending_svc());
                    }
                    steps += loop_ticks;
                    if cpu.reg_get(Mode::User, reg::PC) != block.loop_target_pc() {
                        break;
                    }
                }
            }
            ctx.ticks_remaining = ctx.ticks_remaining.saturating_sub(steps);
        } else {
            for _ in 0..block.instruction_count() {
                assert!(cpu.step(&mut image));
                assert!(!cpu.pending_svc());
            }
        }
        for i in 0..16 { ctx.regs[i] = cpu.reg_get(Mode::User, i as u8); }
        ctx.cpsr = cpu.reg_get(Mode::User, reg::CPSR);
        Ok(())
    }

    fn arm_cond_ok(cond: u32, cpsr: u32) -> bool {
        let n = (cpsr >> 31) & 1 != 0;
        let z = (cpsr >> 30) & 1 != 0;
        let c = (cpsr >> 29) & 1 != 0;
        let v = (cpsr >> 28) & 1 != 0;
        match cond {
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

    /// TEST ONLY: execute the actual emitted ARMv7 `block.native_words()` using `arm32_cpu`
    /// plus exact ARMv7 `MOVW`/`MOVT` handling, matching `skymrp_jit_execute_burst` ABI.
    /// Guest RAM writes are captured in `writes` (overlay over `mem_base`) without mutating `mem_base`.
    pub(super) fn native_words_execute(
        ctx: &mut super::CpuContext,
        block: &super::JitBlock,
        mem_base: *mut u8,
        writes: &mut std::collections::BTreeMap<u32, u8>,
    ) -> Result<u32, String> {
        #[cfg(target_os = "linux")]
        if super::a9_test::selected(ctx.regs[15]) { return super::a9_test::execute(ctx, block, mem_base, writes); }
        use arm32_cpu::{Cpu, Memory as ArmMemory, Mode, reg};
        const MEM_SIM: u32 = 0x1000_0000;
        const CTX_SIM: u32 = 0x2000_0000;
        const CODE_SIM: u32 = 0x3000_0000;
        const STACK_SIM: u32 = 0x4000_0000;
        const STACK_INIT: u32 = 0x4000_0100;
        const RET_SIM: u32 = 0x5000_0000;

        struct NativeMem<'a> {
            words: &'a [u32],
            mem_base: *mut u8,
            writes: &'a mut std::collections::BTreeMap<u32, u8>,
            ctx_buf: [u8; 88],
            stack: [u8; 512],
        }
        impl NativeMem<'_> {
            fn read_byte(&self, addr: u32) -> u8 {
                if addr >= MEM_SIM && addr < MEM_SIM + LINEAR_MEMORY_SIZE {
                    let ga = addr - MEM_SIM;
                    if let Some(&b) = self.writes.get(&ga) {
                        b
                    } else if !self.mem_base.is_null() {
                        unsafe { *self.mem_base.add(ga as usize) }
                    } else { 0 }
                } else if addr >= MEM_SIM + LINEAR_MEMORY_SIZE
                    && addr < MEM_SIM + LINEAR_MEMORY_SIZE + crate::mem::CODE_LINE_FLAGS_BYTES as u32
                {
                    if !self.mem_base.is_null() {
                        unsafe { *self.mem_base.add((addr - MEM_SIM) as usize) }
                    } else { 0 }
                } else if addr >= CTX_SIM && addr < CTX_SIM + 88 {
                    self.ctx_buf[(addr - CTX_SIM) as usize]
                } else if addr >= CODE_SIM && ((addr - CODE_SIM) as usize) < self.words.len() * 4 {
                    let off = (addr - CODE_SIM) as usize;
                    self.words[off / 4].to_le_bytes()[off % 4]
                } else if addr >= STACK_SIM && addr < STACK_SIM + 512 {
                    self.stack[(addr - STACK_SIM) as usize]
                } else {
                    panic!("native_words_execute OOB read at {addr:#x}");
                }
            }
            fn write_byte(&mut self, addr: u32, val: u8) {
                if addr >= MEM_SIM && addr < MEM_SIM + LINEAR_MEMORY_SIZE {
                    self.writes.insert(addr - MEM_SIM, val);
                } else if addr >= CTX_SIM && addr < CTX_SIM + 88 {
                    self.ctx_buf[(addr - CTX_SIM) as usize] = val;
                } else if addr >= STACK_SIM && addr < STACK_SIM + 512 {
                    self.stack[(addr - STACK_SIM) as usize] = val;
                } else {
                    panic!("native_words_execute OOB write at {addr:#x} val={val:#x}");
                }
            }
        }
        impl ArmMemory for NativeMem<'_> {
            fn r8(&mut self, addr: u32) -> u8 { self.read_byte(addr) }
            fn r16(&mut self, addr: u32) -> u16 {
                u16::from_le_bytes([self.read_byte(addr), self.read_byte(addr.wrapping_add(1))])
            }
            fn r32(&mut self, addr: u32) -> u32 {
                u32::from_le_bytes([
                    self.read_byte(addr),
                    self.read_byte(addr.wrapping_add(1)),
                    self.read_byte(addr.wrapping_add(2)),
                    self.read_byte(addr.wrapping_add(3)),
                ])
            }
            fn w8(&mut self, addr: u32, val: u8) { self.write_byte(addr, val); }
            fn w16(&mut self, addr: u32, val: u16) {
                for (i, b) in val.to_le_bytes().into_iter().enumerate() {
                    self.write_byte(addr.wrapping_add(i as u32), b);
                }
            }
            fn w32(&mut self, addr: u32, val: u32) {
                for (i, b) in val.to_le_bytes().into_iter().enumerate() {
                    self.write_byte(addr.wrapping_add(i as u32), b);
                }
            }
        }

        let mut ctx_buf = [0u8; 88];
        unsafe {
            std::ptr::copy_nonoverlapping(ctx as *const super::CpuContext as *const u8, ctx_buf.as_mut_ptr(), 88);
        }
        let mut nmem = NativeMem {
            words: block.native_words(),
            mem_base,
            writes,
            ctx_buf,
            stack: [0u8; 512],
        };
        let mut cpu = Cpu::new();
        for i in 0..10 { cpu.reg_set(Mode::User, i as u8, ctx.regs[i]); }
        cpu.reg_set(Mode::User, 10, CTX_SIM);
        cpu.reg_set(Mode::User, 11, MEM_SIM);
        cpu.reg_set(Mode::User, 12, CODE_SIM);
        cpu.reg_set(Mode::User, 13, STACK_INIT);
        cpu.reg_set(Mode::User, 14, RET_SIM);
        cpu.reg_set(Mode::User, 15, CODE_SIM);
        cpu.reg_set(Mode::User, reg::CPSR, 0x10 | (ctx.cpsr & 0xf800_0000));

        let mut steps = 0usize;
        while cpu.reg_get(Mode::User, reg::PC) != RET_SIM {
            let pc = cpu.reg_get(Mode::User, reg::PC);
            if pc < CODE_SIM || ((pc - CODE_SIM) as usize) >= nmem.words.len() * 4 || (pc & 3) != 0 {
                return Err(format!("native pc escaped to {pc:#x} (guest_pc={:#x})", block.guest_start_pc()));
            }
            let word = nmem.words[((pc - CODE_SIM) / 4) as usize];
            if (word & 0x0fb0_0000) == 0x0300_0000 {
                // ARMv7 MOVW / MOVT
                let cond = word >> 28;
                let cpsr = cpu.reg_get(Mode::User, reg::CPSR);
                if arm_cond_ok(cond, cpsr) {
                    let rd = ((word >> 12) & 15) as u8;
                    let imm16 = ((word >> 4) & 0xf000) | (word & 0x0fff);
                    let val = if (word & (1 << 22)) == 0 {
                        imm16
                    } else {
                        (cpu.reg_get(Mode::User, rd) & 0x0000_ffff) | (imm16 << 16)
                    };
                    cpu.reg_set(Mode::User, rd, val);
                }
                cpu.reg_set(Mode::User, reg::PC, pc.wrapping_add(4));
            } else if !super::armv7_test::transfer(&mut cpu, &mut nmem, word, pc) {
                if !cpu.step(&mut nmem) {
                    return Err(format!("native undefined word {word:#010x} at +{:#x} (guest_pc={:#x})", pc - CODE_SIM, block.guest_start_pc()));
                }
            }
            steps += 1;
            if steps > 1_000_000 {
                return Err(format!("native_words_execute runaway at guest_pc={:#x}", block.guest_start_pc()));
            }
        }
        if cpu.reg_get(Mode::User, 13) != STACK_INIT {
            return Err(format!("native sp unbalanced: {:#x}", cpu.reg_get(Mode::User, 13)));
        }
        if cpu.reg_get(Mode::User, 10) != CTX_SIM || cpu.reg_get(Mode::User, 11) != MEM_SIM {
            return Err("native clobbered r10 or r11".into());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(nmem.ctx_buf.as_ptr(), ctx as *mut super::CpuContext as *mut u8, 88);
        }
        ctx.exit_reason = 0; // clear benign SMC data-page sink matching skymrp_jit_execute_burst
        for i in 0..10 { ctx.regs[i] = cpu.reg_get(Mode::User, i as u8); }
        let host_cpsr = cpu.reg_get(Mode::User, reg::CPSR);
        ctx.cpsr = (ctx.cpsr & !0xf800_0000) | (host_cpsr & 0xf800_0000);
        Ok(cpu.reg_get(Mode::User, 12))
    }

    /// TEST ONLY: execute emitted ARMv7 `native_words`, always checking stale-cache coherence,
    /// and running full `arm32_cpu` lockstep comparison on the first 4 visits to each PC.
    pub(super) fn lockstep_execute(ctx: &mut super::CpuContext, block: &super::JitBlock) -> Result<u32, String> {
        std::thread_local! {
            static PC_VERIFIED: std::cell::RefCell<std::collections::HashMap<u32, u32>> =
                std::cell::RefCell::new(std::collections::HashMap::new());
            static VERIFY_EVERY_VISIT: bool = std::env::var_os("LOCKSTEP_ALL").is_some();
        }
        let mem_base = super::TEST_MEM_BASE.with(|c| c.get());
        if !mem_base.is_null() {
            let start = block.guest_start_pc() as usize;
            let gb = block.guest_bytes();
            if start + gb.len() <= LINEAR_MEMORY_SIZE as usize {
                let live = unsafe { std::slice::from_raw_parts(mem_base.add(start), gb.len()) };
                if live != gb {
                    return Err(format!(
                        "STALE JIT CACHE HIT at guest_pc={:#x}..{:#x} thumb={}: cached={:02x?} live={:02x?}",
                        block.guest_start_pc(), block.guest_end_pc(), block.is_thumb(),
                        &gb[..gb.len().min(16)], &live[..live.len().min(16)]
                    ));
                }
            }
        }
        let visits = PC_VERIFIED.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(block.guest_start_pc()).or_insert(0);
            *e += 1;
            *e
        });
        let initial = *ctx;
        let mut native_ctx = initial;
        let mut native_writes = std::collections::BTreeMap::new();
        let r12_ret = native_words_execute(&mut native_ctx, block, mem_base, &mut native_writes)?;
        if visits > 4 && !VERIFY_EVERY_VISIT.with(|all| *all) {
            if !mem_base.is_null() {
                for (addr, val) in native_writes {
                    unsafe { *mem_base.add(addr as usize) = val; }
                }
            }
            *ctx = native_ctx;
            return Ok(r12_ret);
        }

        // Snapshot pre-oracle bytes at all addresses written by native, run oracle on live mem_base,
        // and verify oracle writes & final state match native 100%!
        let mut oracle_ctx = initial;
        let mut oracle_writes = std::collections::BTreeMap::new();
        // Run oracle with its own CoW overlay too so we catch oracle-only writes as well!
        {
            use arm32_cpu::{Cpu, Memory as ArmMemory, Mode, reg};
            struct CowOracleMem<'a> {
                pc: u32,
                code_bytes: &'a [u8],
                mem_base: *mut u8,
                writes: &'a mut std::collections::BTreeMap<u32, u8>,
            }
            impl CowOracleMem<'_> {
                fn rb(&self, addr: u32) -> u8 {
                    if let Some(&b) = self.writes.get(&addr) {
                        b
                    } else if addr >= self.pc && (addr as usize - self.pc as usize) < self.code_bytes.len() {
                        self.code_bytes[(addr - self.pc) as usize]
                    } else if addr < LINEAR_MEMORY_SIZE && !self.mem_base.is_null() {
                        unsafe { *self.mem_base.add(addr as usize) }
                    } else { 0 }
                }
            }
            impl ArmMemory for CowOracleMem<'_> {
                fn r8(&mut self, addr: u32) -> u8 { self.rb(addr) }
                fn r16(&mut self, addr: u32) -> u16 { u16::from_le_bytes([self.rb(addr), self.rb(addr.wrapping_add(1))]) }
                fn r32(&mut self, addr: u32) -> u32 {
                    u32::from_le_bytes([self.rb(addr), self.rb(addr.wrapping_add(1)), self.rb(addr.wrapping_add(2)), self.rb(addr.wrapping_add(3))])
                }
                fn w8(&mut self, addr: u32, val: u8) { if addr < LINEAR_MEMORY_SIZE { self.writes.insert(addr, val); } }
                fn w16(&mut self, addr: u32, val: u16) {
                    if addr <= LINEAR_MEMORY_SIZE - 2 {
                        for (i, b) in val.to_le_bytes().into_iter().enumerate() { self.writes.insert(addr + i as u32, b); }
                    }
                }
                fn w32(&mut self, addr: u32, val: u32) {
                    if addr <= LINEAR_MEMORY_SIZE - 4 {
                        for (i, b) in val.to_le_bytes().into_iter().enumerate() { self.writes.insert(addr + i as u32, b); }
                    }
                }
            }
            let mut cpu = Cpu::new();
            for i in 0..16 { cpu.reg_set(Mode::User, i as u8, oracle_ctx.regs[i]); }
            cpu.reg_set(Mode::User, reg::CPSR, if block.is_thumb() { oracle_ctx.cpsr | 0x20 } else { oracle_ctx.cpsr & !0x20 });
            let mut image = CowOracleMem { pc: block.guest_start_pc(), code_bytes: block.guest_bytes(), mem_base, writes: &mut oracle_writes };
            if block.is_loop() {
                let mut steps = 0u32;
                let budget = if native_ctx.svc_num != 0 {
                    // Self-modifying loop intentionally exited early on SMC detection.
                    initial.ticks_remaining.saturating_sub(native_ctx.ticks_remaining)
                } else {
                    oracle_ctx.ticks_remaining
                };
                let pre_ticks = block.loop_start_idx() as u32;
                let l = (block.instruction_count() - block.loop_start_idx()) as u32;
                if budget >= pre_ticks + l {
                    for _ in 0..pre_ticks {
                        assert!(cpu.step(&mut image));
                    }
                    steps += pre_ticks;
                    while steps + l <= budget {
                        let cur_pc = cpu.reg_get(Mode::User, reg::PC);
                        if cur_pc < block.guest_start_pc() || cur_pc >= block.guest_end_pc() { break; }
                        for _ in 0..l {
                            assert!(cpu.step(&mut image));
                        }
                        steps += l;
                        let next_pc = cpu.reg_get(Mode::User, reg::PC);
                        if next_pc != block.loop_target_pc() { break; }
                    }
                }
                oracle_ctx.ticks_remaining = oracle_ctx.ticks_remaining.saturating_sub(steps);
            } else {
                for _ in 0..block.instruction_count() {
                    assert!(cpu.step(&mut image));
                }
                oracle_ctx.ticks_remaining = oracle_ctx.ticks_remaining.saturating_sub(block.instruction_count() as u32);
            }
            for i in 0..16 { oracle_ctx.regs[i] = cpu.reg_get(Mode::User, i as u8); }
            oracle_ctx.cpsr = cpu.reg_get(Mode::User, reg::CPSR);
        }

        let reg_diff = (0..16).any(|i| native_ctx.regs[i] != oracle_ctx.regs[i]);
        let cpsr_diff = (native_ctx.cpsr & 0xf800_0020) != (oracle_ctx.cpsr & 0xf800_0020);
        let tick_diff = native_ctx.ticks_remaining != oracle_ctx.ticks_remaining;
        let write_diff = native_writes != oracle_writes;
        if reg_diff || cpsr_diff || tick_diff || write_diff {
            return Err(format!(
                "JIT CODEGEN MISMATCH at guest_pc={:#x}..{:#x} thumb={} loop={} count={}\n  guest_bytes={:02x?}\n  native_words={:08x?}\n  init_regs={:08x?} init_cpsr={:#010x} init_ticks={}\n  oracle_regs={:08x?} oracle_cpsr={:#010x} oracle_ticks={}\n  native_regs={:08x?} native_cpsr={:#010x} native_ticks={} r12_ret={:#x}\n  oracle_writes={:?}\n  native_writes={:?}",
                block.guest_start_pc(), block.guest_end_pc(), block.is_thumb(), block.is_loop(), block.instruction_count(),
                block.guest_bytes(), block.native_words(),
                initial.regs, initial.cpsr, initial.ticks_remaining,
                oracle_ctx.regs, oracle_ctx.cpsr, oracle_ctx.ticks_remaining,
                native_ctx.regs, native_ctx.cpsr, native_ctx.ticks_remaining, r12_ret,
                oracle_writes, native_writes,
            ));
        }
        // Commit verified writes to guest RAM!
        if !mem_base.is_null() {
            for (addr, val) in oracle_writes {
                unsafe { *mem_base.add(addr as usize) = val; }
            }
        }
        *ctx = native_ctx;
        Ok(r12_ret)
    }

    use super::*;
    use crate::mem::MutPtr;

    #[test]
    fn context_has_fixed_arm32_layout_on_all_hosts() {
        use std::mem::{align_of, offset_of, size_of};
        assert_eq!(size_of::<CpuContext>(), 88);
        assert_eq!(align_of::<CpuContext>(), 8);
        assert_eq!(offset_of!(CpuContext, regs), 0);
        assert_eq!(offset_of!(CpuContext, cpsr), 64);
        assert_eq!(offset_of!(CpuContext, ticks_remaining), 68);
        assert_eq!(offset_of!(CpuContext, mem_base), 72);
        assert_eq!(offset_of!(CpuContext, exit_reason), 76);
        assert_eq!(offset_of!(CpuContext, svc_num), 80);
    }

    #[test]
    fn rejects_non_alu_encodings_and_special_registers() {
        for word in [
            0xe000_0291, // MUL
            0xe100_1092, // SWP
            0xe1d0_10b0, // LDRH (formerly admitted as data processing)
            0xe1c0_10b0, // STRH
            0xe120_0070, // BKPT
            0xe1a1_0002, // noncanonical MOV Rn
            0xe151_1002, // noncanonical CMP Rd
            0xe10f_0000, // MRS
            0xe129_f000, // MSR
            0xe328_f001, // immediate MSR
            0xe12f_ff10, 0xe12f_ff30, // BX/BLX
            0xe16f_0f11, // CLZ
            0xe100_0050, // QADD
            0xe160_0182, // SMULBB
            0xe590_1000, 0xe580_1000, // LDR/STR
            0xe890_0003, 0xe880_0003, // LDM/STM
            0xea00_0000, 0xef00_0001, // B/SVC
            0xe1a0_a000, 0xe1a0_b000, 0xe1a0_c000, // reserved destinations
            0xe1a0_d000, 0xe1a0_e000, 0xe1a0_f000, // SP/LR/PC writes
            0xe1a0_000f, 0xe28f_0004, // PC reads
            0xe1a0_0f11, // shift count in PC
            0xf280_0001, // NV/unconditional extension
        ] { assert!(!supported_alu(word), "incorrect admission: {word:08x}"); }
    }

    #[test]
    fn admits_only_canonical_alu_forms_across_conditions() {
        for cond in 0..15 {
            for op in 0..16 {
                let test = (8..=11).contains(&op);
                let mov = op == 13 || op == 15;
                let fields = (cond << 28) | (op << 21) | (u32::from(test) << 20)
                    | (if mov {0} else {1 << 16}) | (if test {0} else {2 << 12});
                for s in [0, 1 << 20] {
                    for shift in 0..4 {
                        for amount in 0..32 {
                            let operand = 3 | (shift << 5) | (amount << 7);
                            assert!(supported_alu(fields | s | operand));
                        }
                        assert!(supported_alu(fields | s | 0x413 | (shift << 5)));
                    }
                    for rotate in 0..16 {
                        assert!(supported_alu(fields | s | (1 << 25) | (rotate << 8) | 255));
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_every_special_register_operand() {
        for reg in 10..16 {
            for word in [0xe080_0001 | reg << 12, 0xe080_0001 | reg << 16,
                0xe1a0_0000 | reg, 0xe1a0_0011 | reg << 8] {
                assert!(!supported_alu(word), "{word:08x}");
            }
        }
    }

    #[test]
    fn block_stops_before_unsupported_and_execution_fails_closed() {
        let mut mem = Memory::new();
        mem.write(MutPtr::from_bits(0x1000), 0xe281_1001u32);
        mem.write(MutPtr::from_bits(0x1004), 0xe7f0_00f0u32); // UDF #0 (unsupported)
        let block = JitCompiler::compile_block(&mem, 0x1000, usize::MAX).unwrap();
        assert_eq!(block.words()[0], 0xe281_1001);
        assert_eq!(*block.words().last().unwrap(), 0xe12f_ff1e);
        assert_eq!(block.instruction_count(), 1);
        assert_eq!(block.guest_end_pc, 0x1004);
        let mut ctx = CpuContext::default();
        let before = ctx;
        assert_eq!(jit_execute_block(&mut ctx, &block), Err(ExecutionError::BackendUnavailable));
        assert_eq!(ctx, before);
        assert!(JitCompiler::compile_block(&mem, 0x1004, 10).is_none());
    }

    #[test]
    fn compilation_obeys_budget_alignment_and_memory_edges() {
        let mut mem = Memory::new();
        let last = LINEAR_MEMORY_SIZE - 4;
        mem.write(MutPtr::from_bits(last), 0xe1a0_0000u32);
        assert!(JitCompiler::compile_block(&mem, last, 0).is_none());
        for pc in [last + 1, LINEAR_MEMORY_SIZE, u32::MAX, 0x1001, 0x1002] {
            assert!(JitCompiler::compile_block(&mem, pc, 10).is_none());
        }
        let block = JitCompiler::compile_block(&mem, last, usize::MAX).unwrap();
        assert_eq!(block.guest_end_pc, LINEAR_MEMORY_SIZE);
        assert_eq!(block.instruction_count(), 1);
        for i in 0..65 { mem.write(MutPtr::from_bits(0x1000 + i * 4), 0xe1a0_0000u32); }
        assert_eq!(JitCompiler::compile_block(&mem, 0x1000, 2).unwrap().instruction_count(), 2);
        assert_eq!(JitCompiler::compile_block(&mem, 0x1000, usize::MAX).unwrap().instruction_count(), 64);
    }

    #[test]
    fn images_own_their_bytes_and_recompilation_observes_writes() {
        let mut mem = Memory::new();
        mem.write(MutPtr::from_bits(0x1000), 0xe280_0001u32);
        let old = JitCompiler::compile_block(&mem, 0x1000, 1).unwrap();
        mem.write(MutPtr::from_bits(0x1000), 0xe240_0001u32);
        let new = JitCompiler::compile_block(&mem, 0x1000, 1).unwrap();
        assert_eq!(old.words()[0], 0xe280_0001);
        assert_eq!(new.words()[0], 0xe240_0001);
        // This checks ownership/re-read only, NOT executable cache invalidation.
    }

    /// Execute the actual emitted ARM32 `block.words()` inside `arm32_cpu` with strict
    /// host memory sanitization: any access outside `[MEM_BASE, MEM_BASE + LINEAR_MEMORY_SIZE)`
    /// panics immediately. Mirrors `skymrp_jit_execute`'s register & CPSR trampoline contract.
    fn execute_emitted_native_words(mem: &mut Memory, ctx: &mut CpuContext, block: &JitBlock) -> u32 {
        use arm32_cpu::{Cpu, Memory as ArmMemory, Mode, reg};

        const CODE_BASE: u32 = 0x1000_0000;
        const CTX_BASE: u32 = 0x2000_0000;
        const MEM_BASE: u32 = 0x4000_0000;
        const STACK_BASE: u32 = 0x6000_0000;
        const RETURN_LR: u32 = 0x7000_0000;

        struct StrictNativeMem<'a> {
            code: &'a [u32],
            ctx_bytes: [u8; 88],
            host_stack: [u8; 64],
            guest_mem: &'a mut Memory,
        }

        impl StrictNativeMem<'_> {
            fn check_range(&self, addr: u32, size: u32) -> (u8, usize) {
                let end = addr.checked_add(size).expect("address overflow");
                let code_len = (self.code.len() * 4) as u32;
                if addr >= CODE_BASE && end <= CODE_BASE + code_len {
                    return (0, (addr - CODE_BASE) as usize);
                }
                if addr >= CTX_BASE && end <= CTX_BASE + 88 {
                    return (1, (addr - CTX_BASE) as usize);
                }
                if addr >= MEM_BASE && end <= MEM_BASE + LINEAR_MEMORY_SIZE {
                    return (2, (addr - MEM_BASE) as usize);
                }
                if addr >= MEM_BASE + LINEAR_MEMORY_SIZE
                    && end <= MEM_BASE + LINEAR_MEMORY_SIZE + crate::mem::CODE_LINE_FLAGS_BYTES as u32
                {
                    return (4, (addr - MEM_BASE) as usize);
                }
                if addr >= STACK_BASE && end <= STACK_BASE + 64 {
                    return (3, (addr - STACK_BASE) as usize);
                }
                panic!(
                    "OOB native memory access: addr={addr:#010x} size={size} (guest offset={:#x})",
                    addr.wrapping_sub(MEM_BASE)
                );
            }
        }

        impl ArmMemory for StrictNativeMem<'_> {
            fn r8(&mut self, addr: u32) -> u8 {
                match self.check_range(addr, 1) {
                    (0, off) => self.code[off / 4].to_le_bytes()[off % 4],
                    (1, off) => self.ctx_bytes[off],
                    (2, off) | (4, off) => unsafe { *self.guest_mem.as_ptr().add(off) },
                    (3, off) => self.host_stack[off],
                    _ => unreachable!(),
                }
            }
            fn r16(&mut self, addr: u32) -> u16 {
                let b0 = self.r8(addr);
                let b1 = self.r8(addr + 1);
                u16::from_le_bytes([b0, b1])
            }
            fn r32(&mut self, addr: u32) -> u32 {
                let b = [self.r8(addr), self.r8(addr + 1), self.r8(addr + 2), self.r8(addr + 3)];
                u32::from_le_bytes(b)
            }
            fn w8(&mut self, addr: u32, val: u8) {
                match self.check_range(addr, 1) {
                    (1, off) => self.ctx_bytes[off] = val,
                    (2, off) => unsafe { *self.guest_mem.raw_data_ptr_mut().add(off) = val },
                    (3, off) => self.host_stack[off] = val,
                    _ => panic!("write to read-only code at {addr:#010x}"),
                }
            }
            fn w16(&mut self, addr: u32, val: u16) {
                let b = val.to_le_bytes();
                self.w8(addr, b[0]);
                self.w8(addr + 1, b[1]);
            }
            fn w32(&mut self, addr: u32, val: u32) {
                let b = val.to_le_bytes();
                for i in 0..4 {
                    self.w8(addr + i as u32, b[i]);
                }
            }
        }

        fn cond_ok(cond: u32, cpsr: u32) -> bool {
            let n = (cpsr >> 31) & 1 != 0;
            let z = (cpsr >> 30) & 1 != 0;
            let c = (cpsr >> 29) & 1 != 0;
            let v = (cpsr >> 28) & 1 != 0;
            match cond {
                0x0 => z,
                0x1 => !z,
                0x2 => c,
                0x3 => !c,
                0x4 => n,
                0x5 => !n,
                0x6 => v,
                0x7 => !v,
                0x8 => c && !z,
                0x9 => !c || z,
                0xa => n == v,
                0xb => n != v,
                0xc => !z && (n == v),
                0xd => z || (n != v),
                0xe => true,
                _ => false,
            }
        }

        let mut ctx_bytes = [0u8; 88];
        unsafe {
            std::ptr::copy_nonoverlapping(ctx as *const CpuContext as *const u8, ctx_bytes.as_mut_ptr(), 88);
        }
        // Patch ctx.mem_base to MEM_BASE inside host view.
        ctx_bytes[72..76].copy_from_slice(&MEM_BASE.to_le_bytes());

        let mut host_mem = StrictNativeMem {
            code: block.words(),
            ctx_bytes,
            host_stack: [0u8; 64],
            guest_mem: mem,
        };

        let mut host = Cpu::new();
        for i in 0..10 {
            host.reg_set(Mode::User, i as u8, ctx.regs[i]);
        }
        host.reg_set(Mode::User, 10, CTX_BASE);
        host.reg_set(Mode::User, 11, MEM_BASE);
        host.reg_set(Mode::User, 12, 0);
        host.reg_set(Mode::User, reg::SP, STACK_BASE + 64);
        host.reg_set(Mode::User, reg::LR, RETURN_LR);
        host.reg_set(Mode::User, reg::PC, CODE_BASE);
        // Load guest NZCVQ flags into host CPSR (ARM User mode 0x10).
        host.reg_set(Mode::User, reg::CPSR, (ctx.cpsr & 0xf800_0000) | 0x10);

        let mut steps = 0usize;
        while host.reg_get(Mode::User, reg::PC) != RETURN_LR {
            steps += 1;
            assert!(steps < 50_000, "native JIT block infinite loop");
            let pc = host.reg_get(Mode::User, reg::PC);
            let word = host_mem.r32(pc);
            let op_hi = word & 0x0ff0_0000;
            if op_hi == 0x0300_0000 || op_hi == 0x0340_0000 {
                // ARMv6T2 MOVW / MOVT (not implemented in ARMv5 arm32_cpu)
                let cond = word >> 28;
                let cpsr = host.reg_get(Mode::User, reg::CPSR);
                if cond_ok(cond, cpsr) {
                    let rd = ((word >> 12) & 0xf) as u8;
                    let imm16 = (((word >> 16) & 0xf) << 12) | (word & 0xfff);
                    if op_hi == 0x0300_0000 {
                        host.reg_set(Mode::User, rd, imm16);
                    } else {
                        let cur = host.reg_get(Mode::User, rd);
                        host.reg_set(Mode::User, rd, (cur & 0xffff) | (imm16 << 16));
                    }
                }
                host.reg_set(Mode::User, reg::PC, pc + 4);
            } else if !super::armv7_test::transfer(&mut host, &mut host_mem, word, pc) {
                assert!(host.step(&mut host_mem), "arm32_cpu failed on native word {word:#010x} at {pc:#010x}");
            }
        }
        assert_eq!(host.reg_get(Mode::User, reg::SP), STACK_BASE + 64, "native JIT block unbalanced host SP");

        // Write ctx back as `skymrp_jit_execute_burst` does.
        let saved_mem_base = ctx.mem_base;
        unsafe {
            std::ptr::copy_nonoverlapping(host_mem.ctx_bytes.as_ptr(), ctx as *mut CpuContext as *mut u8, 88);
        }
        ctx.mem_base = saved_mem_base;
        for i in 0..10 {
            ctx.regs[i] = host.reg_get(Mode::User, i as u8);
        }
        let host_cpsr = host.reg_get(Mode::User, reg::CPSR);
        ctx.cpsr = (ctx.cpsr & 0x07ff_ffff) | (host_cpsr & 0xf800_0000);
        host.reg_get(Mode::User, 12)
    }

    #[test]
    fn native_backward_loop_preserves_guest_cpsr_flags_across_iterations() {
        // ARM backward loop: relies on Carry flag (C=1 from SUBS r3,r3,#1) surviving into ADC r0,r0,#0
        // on the NEXT iteration! The old 0xe58a_c054 STR bug cleared NZCV on every loop back.
        let mut mem = Memory::new();
        let start = 0x1000u32;
        let words = [
            0xe2a0_0000u32, // ADC r0, r0, #0 (adds C flag from previous iteration!)
            0xe253_3001u32, // SUBS r3, r3, #1 (sets C=1 whenever r3 >= 1, Z=1 when r3 reaches 0)
            0x1aff_fffcu32, // BNE start
        ];
        for (i, w) in words.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(start + i as u32 * 4), w);
        }
        let block = JitCompiler::compile_block(&mem, start, 64).unwrap();
        assert!(block.is_loop());
        // Verify emitted reload is LDR (0xe59a_c054), not STR (0xe58a_c054).
        let loop_reload_count = block.words().iter().filter(|&&w| w == 0xe59a_c054).count();
        assert!(loop_reload_count >= 2, "expected LDR ctx.scratch on both loop-back and budget-exit");

        let mut ctx = CpuContext::default();
        ctx.regs[0] = 0;
        ctx.regs[3] = 5;
        ctx.regs[15] = start;
        ctx.cpsr = 0x10; // C=0 initially
        ctx.ticks_remaining = 100;

        execute_emitted_native_words(&mut mem, &mut ctx, &block);
        // Iteration 1: C=0 -> r0=0, r3=4 (C=1)
        // Iterations 2..5: C=1 each time -> r0 increments 4 times -> r0=4, r3=0 (C=1, Z=1)
        assert_eq!(ctx.regs[0], 4, "carry flag was lost across ARM backward loop!");
        assert_eq!(ctx.regs[3], 0);
        assert_eq!(ctx.regs[15], start + 12);
        assert_eq!(ctx.ticks_remaining, 100 - 15);
        assert_ne!(ctx.cpsr & 0x4000_0000, 0, "Z flag should be set after loop exits");

        // Thumb backward loop: verify C flag persists across iterations via ADCS r0, r1 (r1=0).
        let t_start = 0x2000u32;
        let hwords = [
            0x4148u16, // ADCS r0, r1 (adds r1 + C)
            0x3b01u16, // SUBS r3, #1 (sets C=1 whenever r3 >= 1)
            0xd1fcu16, // BNE t_start (pc+4 - 8 = t_start)
        ];
        for (i, hw) in hwords.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(t_start + i as u32 * 2), hw);
        }
        let t_block = JitCompiler::compile_thumb_block(&mem, t_start, 64).unwrap();
        assert!(t_block.is_loop());
        let mut t_ctx = CpuContext::default();
        t_ctx.regs[0] = 0;
        t_ctx.regs[1] = 0;
        t_ctx.regs[3] = 5;
        t_ctx.regs[15] = t_start;
        t_ctx.cpsr = 0x30; // Thumb User, C=0
        t_ctx.ticks_remaining = 100;

        execute_emitted_native_words(&mut mem, &mut t_ctx, &t_block);
        assert_eq!(t_ctx.regs[0], 4, "carry flag was lost across Thumb backward loop!");
        assert_eq!(t_ctx.regs[3], 0);
        assert_eq!(t_ctx.regs[15], t_start + 6);
        assert_eq!(t_ctx.ticks_remaining, 100 - 15);
    }

    #[test]
    fn native_load_store_and_block_transfer_enforce_exact_effective_address_bounds() {
        let mut mem = Memory::new();
        // Put known markers at boundaries of 24 MiB guest RAM.
        mem.write(MutPtr::from_bits(0x0000_0000), 0x1122_3344u32);
        mem.write(MutPtr::from_bits(LINEAR_MEMORY_SIZE - 4), 0xaabb_ccdd_u32);
        mem.write(MutPtr::from_bits(0x0002_0000), 0x5566_7788u32);

        // 1. Negative immediate offset underflow: LDR r0, [r1, #-4] with r1 = 0 -> EA = 0xffff_fffc (OOB!)
        //    AND valid near-end read: LDR r2, [r3, #4] with r3 = LINEAR_MEMORY_SIZE - 8 -> EA = -4 (VALID!)
        //    AND unaligned near-end read: guest aligns EA=-3 down to the last word, then ROR8.
        let pc = 0x1000u32;
        let words = [
            0xe511_0004u32, // LDR r0, [r1, #-4] (U=0)
            0xe593_2004u32, // LDR r2, [r3, #4]
            0xe595_4001u32, // LDR r4, [r5, #1] (last aligned word, rotated right 8)
            0xe796_7008u32, // LDR r7, [r6, r8] (Form 2 register offset OOB: r6=0x100, r8=0x1000_0000)
        ];
        for (i, w) in words.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
        }
        let block = JitCompiler::compile_block(&mem, pc, 4).unwrap();
        assert_eq!(block.instruction_count(), 4);

        let mut ctx = CpuContext::default();
        ctx.regs[0] = 0xdead_beef;
        ctx.regs[1] = 0;
        ctx.regs[2] = 0xdead_beef;
        ctx.regs[3] = LINEAR_MEMORY_SIZE - 8;
        ctx.regs[4] = 0xdead_beef;
        ctx.regs[5] = LINEAR_MEMORY_SIZE - 4;
        ctx.regs[6] = 0x100;
        ctx.regs[7] = 0xdead_beef;
        ctx.regs[8] = 0x1000_0000;
        ctx.cpsr = 0xf000_0010; // NZCV all set -> must survive untouched!

        execute_emitted_native_words(&mut mem, &mut ctx, &block);
        assert_eq!(ctx.regs[0], 0, "negative offset OOB load must return 0");
        assert_eq!(ctx.regs[2], 0xaabb_ccdd, "last valid word load must succeed");
        assert_eq!(ctx.regs[4], 0xaabb_ccddu32.rotate_right(8), "near-end unaligned guest load must align then rotate");
        assert_eq!(ctx.regs[7], 0, "large register-offset OOB load must return 0");
        assert_eq!(ctx.cpsr, 0xf000_0010, "NZCV flags must be preserved across bounds checks");

        // 2. Halfword / signed-byte / SP-relative / STMDB & LDMIA OOB safety
        let pc2 = 0x1200u32;
        let words2 = [
            0xe151_00b4u32, // LDRH r0, [r1, #-4] (OOB when r1=0)
            0xe58d_2004u32, // STR r2, [sp, #4] (OOB when sp=LINEAR_MEMORY_SIZE-4 -> EA=LINEAR_MEMORY_SIZE)
            0xe59d_3004u32, // LDR r3, [sp, #4] (OOB -> must return 0)
            0xe92d_0030u32, // STMDB sp!, {r4, r5} (when sp=4 -> sp_new = 0xffff_fffc -> OOB, no host write!)
        ];
        for (i, w) in words2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc2 + i as u32 * 4), w);
        }
        let block2 = JitCompiler::compile_block(&mem, pc2, 4).unwrap();
        assert_eq!(block2.instruction_count(), 4);

        let mut ctx2 = CpuContext::default();
        ctx2.regs[0] = 0xbeef;
        ctx2.regs[1] = 0;
        ctx2.regs[2] = 0x1234_5678;
        ctx2.regs[3] = 0xbeef;
        ctx2.regs[4] = 0xaaaa;
        ctx2.regs[5] = 0xbbbb;
        ctx2.regs[13] = LINEAR_MEMORY_SIZE - 4;
        ctx2.cpsr = 0x6000_0010;
        execute_emitted_native_words(&mut mem, &mut ctx2, &block2);
        assert_eq!(ctx2.regs[0], 0);
        assert_eq!(ctx2.regs[3], 0);
        assert_eq!(ctx2.cpsr, 0x6000_0010);

        // Also test STMDB underflow (sp = 4, pushing 8 bytes -> sp_new = 0xffff_fffc -> must not fault)
        let pc3 = 0x1300u32;
        mem.write(MutPtr::from_bits(pc3), 0xe92d_0030u32); // STMDB sp!, {r4, r5}
        mem.write(MutPtr::from_bits(pc3 + 4), 0xe8bd_0030u32); // LDMIA sp!, {r4, r5}
        let block3 = JitCompiler::compile_block(&mem, pc3, 2).unwrap();
        let mut ctx3 = CpuContext::default();
        ctx3.regs[4] = 0x1111;
        ctx3.regs[5] = 0x2222;
        ctx3.regs[13] = 4; // sp_new = 0xffff_fffc (OOB!), then pop restores sp=4 and returns 0
        ctx3.cpsr = 0x8000_0010;
        execute_emitted_native_words(&mut mem, &mut ctx3, &block3);
        assert_eq!(ctx3.regs[13], 4);
        assert_eq!(ctx3.regs[4], 0);
        assert_eq!(ctx3.regs[5], 0);
        assert_eq!(ctx3.cpsr, 0x8000_0010);

        // 3. Valid STMDB / LDMIA + SP-relative + Form 1/2/3 loads & stores
        let pc4 = 0x1400u32;
        let words4 = [
            0xe92d_0030u32, // STMDB sp!, {r4, r5}
            0xe59d_0000u32, // LDR r0, [sp, #0] (reads r4)
            0xe59d_1004u32, // LDR r1, [sp, #4] (reads r5)
            0xe8bd_0030u32, // LDMIA sp!, {r4, r5}
        ];
        for (i, w) in words4.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc4 + i as u32 * 4), w);
        }
        let block4 = JitCompiler::compile_block(&mem, pc4, 4).unwrap();
        let mut ctx4 = CpuContext::default();
        ctx4.regs[4] = 0x1234_5678;
        ctx4.regs[5] = 0x9abc_def0;
        ctx4.regs[13] = 0x30000;
        ctx4.cpsr = 0x10;
        execute_emitted_native_words(&mut mem, &mut ctx4, &block4);
        assert_eq!(ctx4.regs[0], 0x1234_5678);
        assert_eq!(ctx4.regs[1], 0x9abc_def0);
        assert_eq!(ctx4.regs[4], 0x1234_5678);
        assert_eq!(ctx4.regs[5], 0x9abc_def0);
        assert_eq!(ctx4.regs[13], 0x30000);
    }

    #[test]
    fn native_thumb_sp_push_pop_ldmia_and_terminating_branches_match_oracle() {
        let mut mem = Memory::new();
        let pc = 0x2000u32;
        // Thumb sequence exercising:
        // - Format 13: SUB SP, #16        (0xb084)
        // - Format 11: STR r0, [SP, #4]   (0x9001)
        // - Format 11: LDR r1, [SP, #4]   (0x9901)
        // - Format 12: ADD r2, SP, #4     (0xaau16 -> 1010_1_010_00000001 = 0xaa01)
        // - Format 12: ADD r3, PC, #8     (1010_0_011_00000010 = 0xa302)
        // - Format 14: PUSH {r0, r1}      (0xb403)
        // - Format 14: POP {r4, r5}       (0xbc30)
        // - Format 15: STMIA r6!, {r0,r1} (0xc603)
        // - Format 13: ADD SP, #16        (0xb004)
        // - Format 3:  CMP r1, #0         (0x2900)
        // - Format 16: BNE +6 -> pc+20+4+12 = pc+36 (0xd106)
        let thumb_code: [u16; 11] = [
            0xb084, // SUB SP, #16
            0x9001, // STR r0, [SP, #4]
            0x9901, // LDR r1, [SP, #4]
            0xaa01, // ADD r2, SP, #4
            0xa302, // ADD r3, PC, #8
            0xb403, // PUSH {r0, r1}
            0xbc30, // POP {r4, r5}
            0xc603, // STMIA r6!, {r0, r1}
            0xb004, // ADD SP, #16
            0x2900, // CMP r1, #0
            0xd106, // BNE target (+6*2 = +12 from PC+4)
        ];
        for (i, h) in thumb_code.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc + i as u32 * 2), h);
        }

        let block = JitCompiler::compile_thumb_block(&mem, pc, 32).unwrap();
        assert_eq!(block.instruction_count(), thumb_code.len());
        assert!(block.writes_pc());
        assert!(!block.is_loop());

        // Verify dead-flag MRS/MSR elimination happened for every load/store before `CMP r1, #0`!
        let mrs_count = block.words().iter().filter(|&&w| w == 0xe10f_c000).count();
        let msr_count = block.words().iter().filter(|&&w| w == 0xe128_f00c).count();
        assert_eq!(mrs_count, 0, "all loads/stores before CMP r1,#0 have dead flags and must omit MRS");
        assert_eq!(msr_count, 0, "all loads/stores before CMP r1,#0 have dead flags and must omit MSR");

        // Case A: taken branch (r0 = 0x1234_5678 != 0)
        let mut native_ctx = CpuContext::default();
        native_ctx.regs[0] = 0x1234_5678;
        native_ctx.regs[6] = 0x40000;
        native_ctx.regs[13] = 0x38000;
        native_ctx.regs[15] = pc;
        native_ctx.cpsr = 0x30;
        let mut oracle_ctx = native_ctx;

        let mut oracle_mem = Memory::new();
        for (i, h) in thumb_code.into_iter().enumerate() {
            oracle_mem.write(MutPtr::from_bits(pc + i as u32 * 2), h);
        }
        TEST_MEM_BASE.with(|c| c.set(oracle_mem.as_mut_ptr()));
        oracle_execute(&mut oracle_ctx, &block).unwrap();
        execute_emitted_native_words(&mut mem, &mut native_ctx, &block);

        assert_eq!(native_ctx.regs[..10], oracle_ctx.regs[..10]);
        assert_eq!(native_ctx.regs[13], oracle_ctx.regs[13]);
        assert_eq!(native_ctx.regs[15], oracle_ctx.regs[15]);
        assert_eq!(native_ctx.cpsr & 0xf000_0000, oracle_ctx.cpsr & 0xf000_0000);
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(0x40000)), 0x1234_5678);
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(0x40004)), 0x1234_5678);

        // Case B: fallthrough branch (r0 = 0 -> Z=1 -> BNE not taken)
        let mut native_ctx2 = CpuContext::default();
        native_ctx2.regs[0] = 0;
        native_ctx2.regs[6] = 0x40100;
        native_ctx2.regs[13] = 0x38000;
        native_ctx2.regs[15] = pc;
        native_ctx2.cpsr = 0x30;
        let mut oracle_ctx2 = native_ctx2;
        TEST_MEM_BASE.with(|c| c.set(oracle_mem.as_mut_ptr()));
        oracle_execute(&mut oracle_ctx2, &block).unwrap();
        execute_emitted_native_words(&mut mem, &mut native_ctx2, &block);

        assert_eq!(native_ctx2.regs[15], pc + thumb_code.len() as u32 * 2);
        assert_eq!(native_ctx2.regs[15], oracle_ctx2.regs[15]);
        assert_eq!(native_ctx2.cpsr & 0xf000_0000, oracle_ctx2.cpsr & 0xf000_0000);

        // Case C: Unconditional Thumb Format 18 branch (11100_imm11)
        let pc_b = 0x2200u32;
        mem.write(MutPtr::from_bits(pc_b), 0x2005u16); // MOVS r0, #5
        mem.write(MutPtr::from_bits(pc_b + 2), 0xe7f8u16); // B -8*2 = -16 from PC+4 -> 0x21f6
        let block_b = JitCompiler::compile_thumb_block(&mem, pc_b, 8).unwrap();
        assert_eq!(block_b.instruction_count(), 2);
        assert!(block_b.writes_pc());
        let mut ctx_b = CpuContext::default();
        ctx_b.regs[15] = pc_b;
        ctx_b.cpsr = 0x30;
        execute_emitted_native_words(&mut mem, &mut ctx_b, &block_b);
        assert_eq!(ctx_b.regs[0], 5);
        assert_eq!(ctx_b.regs[15], 0x21f6);
    }

    #[test]
    fn dead_flag_elision_preserves_flags_when_block_exits_or_uses_adc() {
        let mut mem = Memory::new();
        let pc = 0x2400u32;
        // Block ending in LDR without a subsequent NZCV-killing instruction: MUST preserve flags!
        mem.write(MutPtr::from_bits(pc), 0xe591_0000u32); // LDR r0, [r1]
        mem.write(MutPtr::from_bits(pc + 4), 0xe0a0_0002u32); // ADC r0, r0, r2 (reads C!)
        let block = JitCompiler::compile_block(&mem, pc, 4).unwrap();
        assert!(block.words().contains(&0xe10f_c000), "LDR before ADC must preserve CPSR");
        let mut ctx = CpuContext::default();
        mem.write(MutPtr::from_bits(0x30000), 10u32);
        ctx.regs[1] = 0x30000;
        ctx.regs[2] = 5;
        ctx.cpsr = 0x2000_0010; // C=1
        execute_emitted_native_words(&mut mem, &mut ctx, &block);
        assert_eq!(ctx.regs[0], 16, "ADC must observe original C=1 across LDR bounds check");
        assert_eq!(ctx.cpsr, 0x2000_0010);
    }

    #[test]
    fn native_thumb_push_lr_pop_pc_bl_and_bx_match_oracle() {
        let mut mem = Memory::new();
        // 1) PUSH {r0, r1, lr} + ADDS r0, #7 + POP {r4, r5, pc}
        let pc1 = 0x3000u32;
        let prog1: [u16; 3] = [
            0xb503, // PUSH {r0, r1, lr}
            0x3007, // ADDS r0, #7
            0xbd30, // POP {r4, r5, pc}
        ];
        for (i, h) in prog1.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc1 + i as u32 * 2), h);
        }
        let block1 = JitCompiler::compile_thumb_block(&mem, pc1, 16).unwrap();
        assert_eq!(block1.instruction_count(), 3);
        assert!(block1.writes_pc());

        // Case 1A: Thumb return (LR = 0x4121 -> PC = 0x4120, T=1, r12 = 0x4120 even!)
        for (lr, expect_t, expect_pc, expect_r12_odd) in [
            (0x4121u32, true, 0x4120u32, false),
            (0x4120u32, false, 0x4120u32, true),
        ] {
            let mut nctx = CpuContext::default();
            nctx.regs[0] = 100;
            nctx.regs[1] = 200;
            nctx.regs[13] = 0x38000;
            nctx.regs[14] = lr;
            nctx.regs[15] = pc1;
            nctx.cpsr = 0x30;
            nctx.ticks_remaining = 50;
            let mut octx = nctx;
            let mut omem = Memory::new();
            for (i, h) in prog1.into_iter().enumerate() {
                omem.write(MutPtr::from_bits(pc1 + i as u32 * 2), h);
            }
            TEST_MEM_BASE.with(|c| c.set(omem.raw_data_ptr_mut()));
            oracle_execute(&mut octx, &block1).unwrap();
            let ret_r12 = execute_emitted_native_words(&mut mem, &mut nctx, &block1);
            assert_eq!(nctx.regs[..10], octx.regs[..10]);
            assert_eq!(nctx.regs[13], octx.regs[13]);
            assert_eq!(nctx.regs[15], expect_pc);
            assert_eq!(nctx.regs[15], octx.regs[15]);
            assert_eq!((nctx.cpsr & 0x20) != 0, expect_t);
            assert_eq!(nctx.cpsr & 0xf000_0020, octx.cpsr & 0xf000_0020);
            assert_eq!(nctx.ticks_remaining, 47);
            assert_eq!((ret_r12 & 1) != 0, expect_r12_odd);
            if !expect_r12_odd {
                assert_eq!(ret_r12, expect_pc);
            }
        }

        // 2) 4-byte Thumb BL (Thumb->Thumb) and BLX imm (Thumb->ARM)
        // 0x3100: ADDS r0, #1 (0x3001); BL 0x3124 (pc=0x3102, pc+4=0x3106, diff=+0x1e -> 0xf000 0xf80f)
        let pc2 = 0x3100u32;
        let prog2: [u16; 3] = [0x3001, 0xf000, 0xf80f];
        for (i, h) in prog2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc2 + i as u32 * 2), h);
        }
        let block2 = JitCompiler::compile_thumb_block(&mem, pc2, 16).unwrap();
        assert_eq!(block2.instruction_count(), 2);
        assert_eq!(block2.guest_bytes().len(), 6);
        let mut nctx2 = CpuContext { cpsr: 0x30, ticks_remaining: 100, ..Default::default() };
        nctx2.regs[15] = pc2;
        let mut octx2 = nctx2;
        let mut omem2 = Memory::new();
        for (i, h) in prog2.into_iter().enumerate() {
            omem2.write(MutPtr::from_bits(pc2 + i as u32 * 2), h);
        }
        TEST_MEM_BASE.with(|c| c.set(omem2.raw_data_ptr_mut()));
        oracle_execute(&mut octx2, &block2).unwrap();
        let ret2 = execute_emitted_native_words(&mut mem, &mut nctx2, &block2);
        assert_eq!(nctx2.regs[0], 1);
        assert_eq!(nctx2.regs[14], 0x3107);
        assert_eq!(nctx2.regs[15], 0x3124);
        assert_eq!(nctx2.regs[14], octx2.regs[14]);
        assert_eq!(nctx2.regs[15], octx2.regs[15]);
        assert_eq!(ret2, 0x3124);
        assert_eq!(nctx2.ticks_remaining, 98);

        // BLX imm (0x3140: ADDS r0,#2; BLX 0x3160 -> pc=0x3142, pc+4=0x3146, diff=+0x1a -> off_lo=0x0d, mask=0xe800 -> 0xe80c aligned!)
        let pc2b = 0x3140u32;
        let prog2b: [u16; 3] = [0x3002, 0xf000, 0xe80c];
        for (i, h) in prog2b.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc2b + i as u32 * 2), h);
        }
        let block2b = JitCompiler::compile_thumb_block(&mem, pc2b, 16).unwrap();
        let mut nctx2b = CpuContext { cpsr: 0x30, ticks_remaining: 100, ..Default::default() };
        nctx2b.regs[15] = pc2b;
        let mut octx2b = nctx2b;
        let mut omem2b = Memory::new();
        for (i, h) in prog2b.into_iter().enumerate() {
            omem2b.write(MutPtr::from_bits(pc2b + i as u32 * 2), h);
        }
        TEST_MEM_BASE.with(|c| c.set(omem2b.raw_data_ptr_mut()));
        oracle_execute(&mut octx2b, &block2b).unwrap();
        let ret2b = execute_emitted_native_words(&mut mem, &mut nctx2b, &block2b);
        assert_eq!(nctx2b.regs[14], octx2b.regs[14]);
        assert_eq!(nctx2b.regs[15], octx2b.regs[15]);
        assert_eq!(nctx2b.cpsr & 0x20, 0, "BLX imm must clear T bit");
        assert_eq!(ret2b & 1, 1, "BLX imm must return odd sentinel to exit Thumb burst");

        // 3) BX lr (0x4770) & BLX lr (0x47f0, reads old LR before writing new LR!)
        let pc3 = 0x3200u32;
        let prog3: [u16; 2] = [0x3005, 0x47f0]; // ADDS r0, #5; BLX lr
        for (i, h) in prog3.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc3 + i as u32 * 2), h);
        }
        let block3 = JitCompiler::compile_thumb_block(&mem, pc3, 16).unwrap();
        let mut nctx3 = CpuContext { cpsr: 0x30, ticks_remaining: 40, ..Default::default() };
        nctx3.regs[14] = 0x5501; // Thumb target
        nctx3.regs[15] = pc3;
        let mut octx3 = nctx3;
        let mut omem3 = Memory::new();
        for (i, h) in prog3.into_iter().enumerate() {
            omem3.write(MutPtr::from_bits(pc3 + i as u32 * 2), h);
        }
        TEST_MEM_BASE.with(|c| c.set(omem3.raw_data_ptr_mut()));
        oracle_execute(&mut octx3, &block3).unwrap();
        let ret3 = execute_emitted_native_words(&mut mem, &mut nctx3, &block3);
        assert_eq!(nctx3.regs[0], 5);
        assert_eq!(nctx3.regs[14], 0x3205, "BLX lr must write new return address to LR");
        assert_eq!(nctx3.regs[15], 0x5500, "BLX lr must jump to OLD LR target");
        assert_eq!(nctx3.regs[14], octx3.regs[14]);
        assert_eq!(nctx3.regs[15], octx3.regs[15]);
        assert_eq!(ret3, 0x5500);
        assert_eq!(nctx3.ticks_remaining, 38);
    }

    #[test]
    fn native_arm_r10_shifted_reg_and_conditional_loads_match_oracle() {
        use alignment_regressions::execute_arm_sequence;

        let mut mem = Memory::new();
        // Model the exact ARM32 hot inner diff loop pattern from dsm_gm.mrp (0x5460..0x5498):
        // Block 1: ldr r0, [sl, r5, lsl #2]; cmp r0, #0; ldrne r1, [r6, r4, lsl #2]; cmpne r1, #0; beq +9
        let pc1 = 0x4000u32;
        let prog1: [u32; 5] = [
            0xe79a_0105, // ldr   r0, [r10, r5, lsl #2]
            0xe350_0000, // cmp   r0, #0
            0x1796_1104, // ldrne r1, [r6, r4, lsl #2]
            0x1351_0000, // cmpne r1, #0
            0x0a00_0009, // beq   pc1 + 60
        ];
        for (i, w) in prog1.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc1 + i as u32 * 4), w);
        }
        // Block 2: ldr r2, [r0, #136]; ldr r3, [r1, #136]; cmp r2, r3;
        //          ldreq r2, [r0, #140]; ldreq r3, [r1, #140]; cmpeq r2, r3;
        //          ldreq r2, [r0, #144]; ldreq r3, [r1, #144]; cmpeq r2, r3; bne +4
        let pc2 = 0x4100u32;
        let prog2: [u32; 10] = [
            0xe590_2088, // ldr   r2, [r0, #136]
            0xe591_3088, // ldr   r3, [r1, #136]
            0xe152_0003, // cmp   r2, r3
            0x0590_208c, // ldreq r2, [r0, #140]
            0x0591_308c, // ldreq r3, [r1, #140]
            0x0152_0003, // cmpeq r2, r3
            0x0590_2090, // ldreq r2, [r0, #144]
            0x0591_3090, // ldreq r3, [r1, #144]
            0x0152_0003, // cmpeq r2, r3
            0x1a00_0004, // bne   pc2 + 60
        ];
        for (i, w) in prog2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc2 + i as u32 * 4), w);
        }

        let b1 = JitCompiler::compile_block(&mem, pc1, 32).unwrap();
        assert_eq!(b1.instruction_count(), prog1.len());
        assert!(b1.writes_pc());
        // The larger alignment-safe loads may split prog2 across native images.
        // execute_arm_sequence below checks every image through its final BNE.

        // Set up pointer tables at sl=0x20000 and r6=0x21000, and item structs at 0x30000 / 0x31000.
        let sl = 0x20000u32;
        let r6 = 0x21000u32;
        let item_a = 0x30000u32;
        let item_b = 0x31000u32;
        let setup_data = |m: &mut Memory| {
            m.write(MutPtr::from_bits(sl + 0 * 4), 0u32);
            m.write(MutPtr::from_bits(sl + 3 * 4), item_a);
            m.write(MutPtr::from_bits(r6 + 2 * 4), item_b);
            m.write(MutPtr::from_bits(item_a + 136), 0x1111_2222u32);
            m.write(MutPtr::from_bits(item_a + 140), 0x3333_4444u32);
            m.write(MutPtr::from_bits(item_a + 144), 0x5555_6666u32);
            m.write(MutPtr::from_bits(item_b + 136), 0x1111_2222u32);
            m.write(MutPtr::from_bits(item_b + 140), 0x3333_4444u32);
            m.write(MutPtr::from_bits(item_b + 144), 0x5555_6666u32);
        };
        setup_data(&mut mem);
        let mut omem = Memory::new();
        for (i, w) in prog1.into_iter().enumerate() {
            omem.write(MutPtr::from_bits(pc1 + i as u32 * 4), w);
        }
        for (i, w) in prog2.into_iter().enumerate() {
            omem.write(MutPtr::from_bits(pc2 + i as u32 * 4), w);
        }
        setup_data(&mut omem);

        // Case 1a: r5 = 0 -> sl[0] == 0 -> ldrne skipped, beq taken!
        let mut n1 = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n1.regs[1] = 0xdead_beef;
        n1.regs[4] = 2;
        n1.regs[5] = 0;
        n1.regs[6] = r6;
        n1.regs[10] = sl;
        n1.regs[15] = pc1;
        let mut o1 = n1;
        execute_arm_sequence(&mut mem, &mut omem, &mut n1, &mut o1, pc1, prog1.len());
        assert_eq!(n1.regs[0], 0);
        assert_eq!(n1.regs[1], 0xdead_beef, "untaken ldrne must not modify r1");
        assert_eq!(n1.regs[15], o1.regs[15]);
        assert_eq!(n1.cpsr & 0xf000_0000, o1.cpsr & 0xf000_0000);

        // Case 1b: r5 = 3, r4 = 2 -> loads both item_a and item_b via shifted reg offset, beq not taken!
        let mut n2 = n1;
        n2.regs[5] = 3;
        n2.regs[15] = pc1;
        n2.ticks_remaining = 50;
        let mut o2 = n2;
        execute_arm_sequence(&mut mem, &mut omem, &mut n2, &mut o2, pc1, prog1.len());
        assert_eq!(n2.regs[0], item_a);
        assert_eq!(n2.regs[1], item_b);
        assert_eq!(n2.regs[15], pc1 + 20);
        assert_eq!(n2.regs[15], o2.regs[15]);

        // Case 2a: All three fields match -> all 4 ldreq execute, bne not taken!
        let mut n3 = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n3.regs[0] = item_a;
        n3.regs[1] = item_b;
        n3.regs[15] = pc2;
        let mut o3 = n3;
        execute_arm_sequence(&mut mem, &mut omem, &mut n3, &mut o3, pc2, prog2.len());
        assert_eq!(n3.regs[2], 0x5555_6666);
        assert_eq!(n3.regs[3], 0x5555_6666);
        assert_eq!(n3.regs[15], pc2 + 40);
        assert_eq!(n3.regs[15], o3.regs[15]);

        // Case 2b: Field #136 differs -> all 4 ldreq skipped via BNE, bne taken!
        mem.write(MutPtr::from_bits(item_b + 136), 0x9999_8888u32);
        omem.write(MutPtr::from_bits(item_b + 136), 0x9999_8888u32);
        let mut n4 = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n4.regs[0] = item_a;
        n4.regs[1] = item_b;
        n4.regs[15] = pc2;
        let mut o4 = n4;
        execute_arm_sequence(&mut mem, &mut omem, &mut n4, &mut o4, pc2, prog2.len());
        assert_eq!(n4.regs[2], 0x1111_2222, "untaken ldreq must keep field #136 in r2");
        assert_eq!(n4.regs[3], 0x9999_8888, "untaken ldreq must keep field #136 in r3");
        assert_eq!(n4.regs[15], o4.regs[15]);
        assert_eq!(n4.cpsr & 0xf000_0000, o4.cpsr & 0xf000_0000);
    }

    #[test]
    fn native_arm_r11_r12_halfword_signed_and_all_shift_types_match_oracle() {
        use alignment_regressions::execute_arm_sequence;

        let mut mem = Memory::new();
        let mut omem = Memory::new();
        let pc = 0x3000u32;
        let r11_base = 0x4100u32;
        let r12_base = 0x4200u32;
        let arr_base = 0x4300u32;

        for m in [&mut mem, &mut omem] {
            m.write(MutPtr::from_bits(r11_base), 0xff80u16); // -128 signed halfword
            m.write(MutPtr::from_bits(r11_base + 2), 0x00feu16); // -2 signed byte at +2
            m.write(MutPtr::from_bits(r12_base - 0x48), 0xaaaa_bbbbu32);
            m.write(MutPtr::from_bits(arr_base + 16), 0x1357_9bdfu32);
        }

        let words: [u32; 8] = [
            0xe1db_20f0, // LDRSH r2, [r11, #0]
            0xe1db_30d2, // LDRSB r3, [r11, #2]
            0xe51c_4048, // LDR   r4, [r12, #-0x48]
            0xe796_5101, // LDR   r5, [r6, r1, lsl #2] (r1=4 -> +16)
            0xe796_70a8, // LDR   r7, [r6, r8, lsr #1] (r8=32 -> +16)
            0xe352_0000, // CMP   r2, #0 (negative -> N=1, LE true, GT false)
            0xd50c_5048, // STRLE r5, [r12, #-0x48] (taken!)
            0xc50c_4048, // STRGT r4, [r12, #-0x48] (not taken!)
        ];
        for (i, w) in words.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
            omem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
        }

        let mut n = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n.regs[1] = 4;
        n.regs[6] = arr_base;
        n.regs[8] = 32;
        n.regs[11] = r11_base;
        n.regs[12] = r12_base;
        n.regs[15] = pc;
        let mut o = n;

        execute_arm_sequence(&mut mem, &mut omem, &mut n, &mut o, pc, words.len());

        assert_eq!(n.regs[..10], o.regs[..10]);
        assert_eq!(n.regs[15], o.regs[15]);
        assert_eq!(n.cpsr & 0xf000_0000, o.cpsr & 0xf000_0000);
        assert_eq!(n.regs[2], (-128i32) as u32);
        assert_eq!(n.regs[3], (-2i32) as u32);
        assert_eq!(n.regs[4], 0xaaaa_bbbb);
        assert_eq!(n.regs[5], 0x1357_9bdf);
        assert_eq!(n.regs[7], 0x1357_9bdf);
        assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(r12_base - 0x48)), 0x1357_9bdf);
    }

    #[test]
    fn native_arm_high_reg_alu_and_conditional_spills_match_oracle() {
        use alignment_regressions::execute_arm_sequence;

        let mut mem = Memory::new();
        let mut omem = Memory::new();
        let pc = 0x3100u32;

        // Exercises exact `simlink3d.ext` / `mpc/game.ext` patterns:
        // single high reg, multi high reg (2 & 3 high regs), register-shifted high reg,
        // flag-setting CMP on high regs, and taken/untaken conditional high-reg ALU.
        let words: [u32; 12] = [
            0xe08c_c004, // ADD   ip, ip, r4
            0xe08b_b00a, // ADD   fp, fp, sl
            0xe08e_e000, // ADD   lr, lr, r0
            0xe08a_4000, // ADD   r4, sl, r0
            0xe04e_c00a, // SUB   ip, lr, sl
            0xe08c_c11a, // ADD   ip, ip, sl, LSL r1
            0xe15c_000b, // CMP   ip, fp (sets flags for conditionals below)
            0x008b_b00c, // ADDEQ fp, fp, ip (untaken when ip != fp)
            0x109e_e00a, // ADDNES lr, lr, sl (taken, updates NZCV!)
            0x028d_d010, // ADDEQ sp, sp, #16 (untaken if lr != 0)
            0xe1a0_a00d, // MOV   sl, sp
            0xe351_000c, // CMP   r1, #12
        ];
        for (i, w) in words.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
            omem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
        }

        let mut n = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n.regs[0] = 7;
        n.regs[1] = 2;
        n.regs[4] = 100;
        n.regs[10] = 13; // sl
        n.regs[11] = 50; // fp
        n.regs[12] = 20; // ip
        n.regs[13] = 0x10000; // sp
        n.regs[14] = 300; // lr
        n.regs[15] = pc;
        let mut o = n;

        execute_arm_sequence(&mut mem, &mut omem, &mut n, &mut o, pc, words.len());

        assert_eq!(n.regs, o.regs);
        assert_eq!(n.cpsr & 0xf000_0000, o.cpsr & 0xf000_0000);
    }

    #[test]
    fn native_arm_high_reg_and_writeback_load_store_match_oracle() {
        use alignment_regressions::execute_arm_sequence;

        let mut mem = Memory::new();
        let mut omem = Memory::new();
        let pc = 0x3200u32;
        let buf = 0x4400u32;
        let sp_init = 0x5000u32;

        for m in [&mut mem, &mut omem] {
            m.write(MutPtr::from_bits(pc + 40), 0x0000_4400u32); // literal pool for LDR sl, [pc, #32]
            m.write(MutPtr::from_bits(buf), 0xff88u16); // -120 signed halfword
            m.write(MutPtr::from_bits(buf + 2), 0x1234u16);
            m.write(MutPtr::from_bits(buf + 4), 0xdead_beefu32);
        }

        let words: [u32; 8] = [
            0xe59f_a020, // LDR   sl, [pc, #32] -> loads 0x4400 into r10(sl)
            0xe1da_50f0, // LDRSH r5, [sl]      -> -120 (exact opysfx instruction!)
            0xe0c1_00b2, // STRH  r0, [r1], #2  -> post-index halfword store (P=0, W=0)
            0xe52d_e004, // STR   lr, [sp, #-4]! -> pre-index push high reg (P=1, W=1)
            0xe52d_b004, // STR   fp, [sp, #-4]!
            0xe49d_c004, // LDR   ip, [sp], #4  -> post-index pop into high reg (P=0, W=0)
            0xe49d_b004, // LDR   fp, [sp], #4
            0xe59a_e004, // LDR   lr, [sl, #4]  -> load into high reg lr
        ];
        for (i, w) in words.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
            omem.write(MutPtr::from_bits(pc + i as u32 * 4), w);
        }

        let mut n = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        n.regs[0] = 0xabcd;
        n.regs[1] = buf + 16;
        n.regs[11] = 0x1122_3344;
        n.regs[13] = sp_init;
        n.regs[14] = 0x5566_7788;
        n.regs[15] = pc;
        let mut o = n;

        execute_arm_sequence(&mut mem, &mut omem, &mut n, &mut o, pc, words.len());

        assert_eq!(n.regs, o.regs);
        assert_eq!(n.cpsr & 0xf000_0000, o.cpsr & 0xf000_0000);
        assert_eq!(n.regs[1], buf + 18);
        assert_eq!(n.regs[5], (-120i32) as u32);
        assert_eq!(n.regs[10], buf);
        assert_eq!(n.regs[12], 0x1122_3344);
        assert_eq!(n.regs[11], 0x5566_7788);
        assert_eq!(n.regs[13], sp_init);
        assert_eq!(n.regs[14], 0xdead_beef);
        assert_eq!(mem.read::<u16, false>(ConstPtr::from_bits(buf + 16)), 0xabcd);
    }

    #[test]
    fn native_arm_bl_bx_and_interworking_match_oracle() {
        let mut mem = Memory::new();
        let pc = 0x3300u32;
        let callee = 0x3340u32;
        let thumb_target = 0x3380u32;

        // Caller at 0x3300: ADD r0, r0, #1; BL 0x3340
        mem.write(MutPtr::from_bits(pc), 0xe280_0001u32);
        let bl_off = (((callee as i32) - ((pc + 4 + 8) as i32)) >> 2) as u32 & 0x00ff_ffff;
        mem.write(MutPtr::from_bits(pc + 4), 0xeb00_0000 | bl_off);

        // Callee at 0x3340: ADD r0, r0, #10; BX lr
        mem.write(MutPtr::from_bits(callee), 0xe280_000au32);
        mem.write(MutPtr::from_bits(callee + 4), 0xe12f_ff1eu32);

        // Interworking stub at 0x3360: MOV r1, #5; BX r2 (where r2 has Thumb bit 0 = 1)
        mem.write(MutPtr::from_bits(0x3360), 0xe3a0_1005u32);
        mem.write(MutPtr::from_bits(0x3364), 0xe12f_ff12u32);

        let block_bl = JitCompiler::compile_at_least(&mem, pc, 16, 2).expect("ARM BL block");
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));
        let mut ctx = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
        ctx.regs[15] = pc;
        let r12 = lockstep_execute(&mut ctx, &block_bl).expect("BL lockstep");
        assert_eq!(r12, callee);
        assert_eq!(ctx.regs[15], callee);
        assert_eq!(ctx.regs[14], pc + 8);
        assert_eq!(ctx.regs[0], 1);

        let block_bx_lr = JitCompiler::compile_at_least(&mem, callee, 16, 2).expect("ARM BX lr block");
        let r12 = lockstep_execute(&mut ctx, &block_bx_lr).expect("BX lr lockstep");
        assert_eq!(r12, pc + 8);
        assert_eq!(ctx.regs[15], pc + 8);
        assert_eq!(ctx.regs[0], 11);
        assert_eq!(ctx.cpsr & 0x20, 0);

        // Interworking ARM -> Thumb via BX r2 (r2 = thumb_target | 1):
        let block_bx_thumb = JitCompiler::compile_at_least(&mem, 0x3360, 16, 2).expect("ARM BX thumb block");
        ctx.regs[2] = thumb_target | 1;
        ctx.regs[15] = 0x3360;
        let r12 = lockstep_execute(&mut ctx, &block_bx_thumb).expect("BX thumb lockstep");
        TEST_MEM_BASE.with(|c| c.set(prev_base));
        assert_eq!(r12, 1, "ARM->Thumb switch must return odd sentinel 1 in r12");
        assert_eq!(ctx.regs[15], thumb_target);
        assert_eq!(ctx.cpsr & 0x20, 0x20, "ARM->Thumb switch must set CPSR.T");
    }

    #[test]
    fn native_thumb_format5_high_regs_match_oracle() {
        let fmt5 = |op: u16, rd: u16, rm: u16| -> u16 {
            0x4400u16
                | ((op & 3) << 8)
                | (((rd >> 3) & 1) << 7)
                | (((rm >> 3) & 1) << 6)
                | ((rm & 7) << 3)
                | (rd & 7)
        };

        // Backward compatibility: translate_thumb_instruction keeps rejecting rm > 9 || rd > 9.
        assert_eq!(translate_thumb_instruction(fmt5(0, 10, 0)), None);
        assert_eq!(translate_thumb_instruction(fmt5(1, 0, 13)), None);
        assert_eq!(translate_thumb_instruction(fmt5(2, 14, 11)), None);
        assert!(translate_thumb_instruction(fmt5(0, 8, 9)).is_some());

        let mut mem = Memory::new();
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));

        // Part A: ADD & MOV across r0..r7 and r10, r11, r12, r13(SP), r14(LR)
        // (rd high / rm low, rd low / rm high, both high distinct & equal),
        // verifying exact values AND strict NZCV flag preservation.
        let pc_a = 0x3400u32;
        let prog_a: [u16; 13] = [
            fmt5(0, 10, 1),  // ADD r10, r1   (hi += lo)
            fmt5(0, 13, 2),  // ADD sp, r2    (SP += lo)
            fmt5(2, 11, 3),  // MOV r11, r3   (hi = lo)
            fmt5(2, 14, 4),  // MOV lr, r4    (LR = lo)
            fmt5(0, 0, 10),  // ADD r0, r10   (lo += hi)
            fmt5(0, 5, 13),  // ADD r5, sp    (lo += SP)
            fmt5(2, 6, 12),  // MOV r6, r12   (lo = hi)
            fmt5(2, 7, 14),  // MOV r7, lr    (lo = LR)
            fmt5(0, 12, 11), // ADD r12, r11  (hi += hi distinct)
            fmt5(0, 13, 14), // ADD sp, lr    (SP += LR distinct)
            fmt5(0, 10, 10), // ADD r10, r10  (hi += hi same)
            fmt5(2, 11, 13), // MOV r11, sp   (hi = SP distinct)
            fmt5(2, 14, 12), // MOV lr, r12   (LR = hi distinct)
        ];
        for (i, h) in prog_a.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_a + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_a + prog_a.len() as u32 * 2), 0xdf00u16); // SWI #0 sentinel
        let block_a = JitCompiler::compile_thumb_at_least(&mem, pc_a, 32, 1).expect("Format 5 ADD/MOV block");
        assert_eq!(block_a.instruction_count(), prog_a.len());

        let mut ctx_a = CpuContext { cpsr: 0xa000_0030, ticks_remaining: 100, ..Default::default() };
        ctx_a.regs[0] = 0x10;
        ctx_a.regs[1] = 0x20;
        ctx_a.regs[2] = 0x30;
        ctx_a.regs[3] = 0x1234_5678;
        ctx_a.regs[4] = 0x0000_0040;
        ctx_a.regs[5] = 0x5;
        ctx_a.regs[10] = 0x100;
        ctx_a.regs[11] = 0x200;
        ctx_a.regs[12] = 0x300;
        ctx_a.regs[13] = 0x2_0000;
        ctx_a.regs[14] = 0x400;
        ctx_a.regs[15] = pc_a;
        lockstep_execute(&mut ctx_a, &block_a).expect("Format 5 ADD/MOV lockstep");
        assert_eq!(ctx_a.cpsr & 0xf000_0000, 0xa000_0000, "ADD/MOV Format 5 must not clobber NZCV");
        assert_eq!(ctx_a.regs[13], 0x2_0070);
        assert_eq!(ctx_a.regs[11], 0x2_0070);
        assert_eq!(ctx_a.regs[10], 0x240);

        // Part B: CMP across high/low/both-high registers, flag updates, and flag preservation
        // across subsequent Format 5 ADD/MOV before a conditional branch.
        let pc_b = 0x3500u32;
        let prog_b: [u16; 7] = [
            fmt5(1, 13, 11), // CMP sp, r11   (sets NZCV)
            fmt5(0, 10, 12), // ADD r10, r12  (must preserve NZCV from CMP!)
            fmt5(2, 14, 13), // MOV lr, sp    (must preserve NZCV from CMP!)
            0xdc02u16,       // BGT +4 -> pc_b + 6 + 4 + 4 = pc_b + 14
            0x2000u16,       // padding
            0x2000u16,
            0x2000u16,
        ];
        for (i, h) in prog_b.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_b + i as u32 * 2), h);
        }
        let block_b = JitCompiler::compile_thumb_at_least(&mem, pc_b, 16, 1).expect("Format 5 CMP+BGT block");
        assert_eq!(block_b.instruction_count(), 4);

        for (sp_val, r11_val, expect_taken) in [
            (0x0001_0000u32, 0x0000_8000u32, true),  // positive > positive
            (0x0000_8000u32, 0x0000_8000u32, false), // equal -> Z=1 -> BGT not taken
            (0x8000_0000u32, 0x0000_0001u32, false), // signed negative < positive (V=1, N=0 -> N!=V)
            (0x7fff_ffffu32, 0xffff_ffffu32, true),  // signed +max > -1 (V=1, N=1 -> N==V, Z=0)
        ] {
            let mut ctx_b = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
            ctx_b.regs[10] = 7;
            ctx_b.regs[11] = r11_val;
            ctx_b.regs[12] = 9;
            ctx_b.regs[13] = sp_val;
            ctx_b.regs[15] = pc_b;
            lockstep_execute(&mut ctx_b, &block_b).expect("Format 5 CMP+BGT lockstep");
            assert_eq!(ctx_b.regs[10], 16);
            assert_eq!(ctx_b.regs[14], sp_val);
            let expect_pc = if expect_taken { pc_b + 14 } else { pc_b + 8 };
            assert_eq!(ctx_b.regs[15], expect_pc);
        }

        // Also exercise low-vs-high and high-vs-low CMP directly.
        let pc_b2 = 0x3540u32;
        let prog_b2: [u16; 3] = [
            fmt5(1, 2, 14),  // CMP r2, lr
            fmt5(1, 12, 12), // CMP r12, r12 (equal -> Z=1, C=1)
            fmt5(1, 10, 3),  // CMP r10, r3
        ];
        for (i, h) in prog_b2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_b2 + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_b2 + prog_b2.len() as u32 * 2), 0xdf00u16); // SWI #0 sentinel
        let block_b2 = JitCompiler::compile_thumb_at_least(&mem, pc_b2, 16, 1).expect("Format 5 CMP mix");
        assert_eq!(block_b2.instruction_count(), 3);
        let mut ctx_b2 = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
        ctx_b2.regs[2] = 5;
        ctx_b2.regs[3] = 100;
        ctx_b2.regs[10] = 50;
        ctx_b2.regs[12] = 0xdead_beef;
        ctx_b2.regs[14] = 9;
        ctx_b2.regs[15] = pc_b2;
        lockstep_execute(&mut ctx_b2, &block_b2).expect("Format 5 CMP mix lockstep");

        // Part C: r15 (PC) as rd or in CMP MUST NOT be compiled; ADD/MOV Rd, PC (rd != 15) IS compiled.
        let pc_c = 0x3580u32;
        for bad in [
            fmt5(0, 15, 0),
            fmt5(0, 15, 14),
            fmt5(1, 15, 1),
            fmt5(1, 1, 15),
            fmt5(2, 15, 2),
            fmt5(2, 15, 15),
        ] {
            mem.write(MutPtr::from_bits(pc_c), bad);
            assert!(
                JitCompiler::compile_thumb_at_least(&mem, pc_c, 16, 1).is_none(),
                "Format 5 writing PC or CMP with PC ({bad:#06x}) must NOT be compiled"
            );
        }
        let prog_pc_read: [u16; 3] = [
            fmt5(0, 0, 15),  // ADD r0, pc (r0 += pc + 4)
            fmt5(2, 2, 15),  // MOV r2, pc (r2 = pc + 4)
            fmt5(0, 12, 15), // ADD r12, pc (high reg!)
        ];
        for (i, h) in prog_pc_read.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_c + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_c + prog_pc_read.len() as u32 * 2), 0xdf00u16);
        let block_pc = JitCompiler::compile_thumb_at_least(&mem, pc_c, 16, 1).expect("Format 5 PC read");
        assert_eq!(block_pc.instruction_count(), 3);
        let mut ctx_pc = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
        ctx_pc.regs[0] = 0x100;
        ctx_pc.regs[12] = 0x200;
        ctx_pc.regs[15] = pc_c;
        lockstep_execute(&mut ctx_pc, &block_pc).expect("Format 5 PC read lockstep");
        assert_eq!(ctx_pc.regs[0], 0x100 + (pc_c + 4));
        assert_eq!(ctx_pc.regs[2], pc_c + 2 + 4);
        assert_eq!(ctx_pc.regs[12], 0x200 + (pc_c + 4 + 4));

        TEST_MEM_BASE.with(|c| c.set(prev_base));
    }

    #[test]
    fn native_thumb_format15_ldmia_stmia_match_oracle() {
        let fmt15 = |is_load: bool, rb: u16, rlist: u8| -> u16 {
            0xc000u16 | (u16::from(is_load) << 11) | ((rb & 7) << 8) | u16::from(rlist)
        };

        let mut mem = Memory::new();
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));

        // Part A: Reject empty rlist and STMIA with Rb in rlist.
        let pc_rej = 0x3600u32;
        for bad in [
            fmt15(false, 0, 0x00),       // STMIA r0!, {}
            fmt15(true, 3, 0x00),        // LDMIA r3!, {}
            fmt15(false, 2, 0b0000_1101), // STMIA r2!, {r0, r2, r3}
            fmt15(false, 0, 0b0000_0001), // STMIA r0!, {r0}
        ] {
            mem.write(MutPtr::from_bits(pc_rej), bad);
            assert!(
                JitCompiler::compile_thumb_at_least(&mem, pc_rej, 16, 1).is_none(),
                "Format 15 {bad:#06x} must be rejected"
            );
        }

        // Part B: STMIA + LDMIA (Rb not in rlist) with writeback AND live flag preservation.
        let pc_b = 0x3620u32;
        let buf = 0x4_2000u32;
        let prog_b: [u16; 3] = [
            fmt15(false, 6, 0b0000_0111), // STMIA r6!, {r0, r1, r2} -> r6 += 12
            fmt15(true, 7, 0b0011_1000),  // LDMIA r7!, {r3, r4, r5} -> r7 += 12
            0x4148u16,                    // ADCS r0, r1 (reads C flag -> keeps flags live across both!)
        ];
        for (i, h) in prog_b.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_b + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_b + prog_b.len() as u32 * 2), 0xdf00u16);
        let block_b = JitCompiler::compile_thumb_at_least(&mem, pc_b, 16, 1).expect("STMIA+LDMIA block");
        assert_eq!(block_b.instruction_count(), 3);
        let mut ctx_b = CpuContext { cpsr: 0xf000_0030, ticks_remaining: 50, ..Default::default() };
        ctx_b.regs[0] = 0x1122_3344;
        ctx_b.regs[1] = 0x5566_7788;
        ctx_b.regs[2] = 0x99aa_bbcc;
        ctx_b.regs[6] = buf;
        ctx_b.regs[7] = buf;
        ctx_b.regs[15] = pc_b;
        lockstep_execute(&mut ctx_b, &block_b).expect("STMIA+LDMIA live-flags lockstep");
        assert_eq!(ctx_b.regs[3], 0x1122_3344);
        assert_eq!(ctx_b.regs[4], 0x5566_7788);
        assert_eq!(ctx_b.regs[5], 0x99aa_bbcc);
        assert_eq!(ctx_b.regs[6], buf + 12);
        assert_eq!(ctx_b.regs[7], buf + 12);
        // ADCS with incoming C=1 from CPSR 0xf000_0030:
        assert_eq!(ctx_b.regs[0], 0x1122_3344u32.wrapping_add(0x5566_7788).wrapping_add(1));

        // Part C: LDMIA with Rb IN rlist -> loaded value wins (NO writeback!), live flags preserved.
        let pc_c = 0x3660u32;
        let buf_c = 0x4_2100u32;
        mem.write(MutPtr::from_bits(buf_c), 0xaaaa_1111u32);
        mem.write(MutPtr::from_bits(buf_c + 4), 0xbbbb_2222u32);
        mem.write(MutPtr::from_bits(buf_c + 8), 0xcccc_3333u32);
        let prog_c: [u16; 2] = [
            fmt15(true, 1, 0b0000_0111), // LDMIA r1!, {r0, r1, r2} -> r1 becomes 0xbbbb_2222 (no +12!)
            0x4140u16,                   // ADCS r0, r0 (keeps incoming flags live)
        ];
        for (i, h) in prog_c.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_c + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_c + prog_c.len() as u32 * 2), 0xdf00u16);
        let block_c = JitCompiler::compile_thumb_at_least(&mem, pc_c, 16, 1).expect("LDMIA rb-in-rlist");
        assert_eq!(block_c.instruction_count(), 2);
        let mut ctx_c = CpuContext { cpsr: 0xd000_0030, ticks_remaining: 50, ..Default::default() };
        ctx_c.regs[1] = buf_c;
        ctx_c.regs[15] = pc_c;
        lockstep_execute(&mut ctx_c, &block_c).expect("LDMIA rb-in-rlist lockstep");
        assert_eq!(ctx_c.regs[1], 0xbbbb_2222, "loaded Rb must override writeback");
        assert_eq!(ctx_c.regs[2], 0xcccc_3333);

        // Part D: Unaligned bases (residue 1, 2, 3) for STMIA, LDMIA (rb not in rlist),
        // AND LDMIA (rb in rlist) — must match arm32_cpu AlignmentWrapper bit-for-bit!
        let pc_d = 0x3680u32;
        let prog_d: [u16; 3] = [
            fmt15(false, 6, 0b0000_0011), // STMIA r6!, {r0, r1}
            fmt15(true, 5, 0b0000_1100),  // LDMIA r5!, {r2, r3} (rb not in rlist)
            fmt15(true, 4, 0b0011_0000),  // LDMIA r4!, {r4, r5} (rb IN rlist!)
        ];
        for (i, h) in prog_d.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_d + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_d + prog_d.len() as u32 * 2), 0xdf00u16);
        let block_d = JitCompiler::compile_thumb_at_least(&mem, pc_d, 16, 1).expect("unaligned Format 15");
        assert_eq!(block_d.instruction_count(), 3);
        let base_d = 0x4_2200u32;
        for residue in 0..4u32 {
            mem.write(MutPtr::from_bits(base_d), 0x0102_0304u32);
            mem.write(MutPtr::from_bits(base_d + 4), 0x0506_0708u32);
            let mut ctx_d = CpuContext { cpsr: 0xa000_0030, ticks_remaining: 50, ..Default::default() };
            ctx_d.regs[0] = 0x1122_3344 ^ residue;
            ctx_d.regs[1] = 0x5566_7788 ^ (residue << 16);
            ctx_d.regs[4] = base_d + residue;
            ctx_d.regs[5] = base_d + residue;
            ctx_d.regs[6] = base_d + residue;
            ctx_d.regs[15] = pc_d;
            lockstep_execute(&mut ctx_d, &block_d)
                .unwrap_or_else(|e| panic!("unaligned Format 15 residue={residue}: {e}"));
            assert_eq!(ctx_d.cpsr & 0xf000_0000, 0xa000_0000);
            assert_eq!(ctx_d.regs[6], base_d + residue + 8);
            assert_eq!(ctx_d.regs[2], ctx_d.regs[0].rotate_right(residue * 8));
            assert_eq!(ctx_d.regs[3], ctx_d.regs[1].rotate_right(residue * 8));
            assert_eq!(ctx_d.regs[4], ctx_d.regs[0].rotate_right(residue * 8));
            assert_eq!(ctx_d.regs[5], ctx_d.regs[1].rotate_right(residue * 8));
        }

        // Part E: Out-of-bounds (aligned, unaligned, wrap-around) must not fault and must match oracle.
        let pc_e = 0x36c0u32;
        let prog_e: [u16; 3] = [
            fmt15(false, 6, 0b0000_0011), // STMIA r6!, {r0, r1} (OOB store ignored, r6 += 8)
            fmt15(true, 5, 0b0000_1100),  // LDMIA r5!, {r2, r3} (OOB loads 0, r5 += 8)
            fmt15(true, 4, 0b0001_0000),  // LDMIA r4!, {r4}     (OOB loads 0 into r4, no writeback)
        ];
        for (i, h) in prog_e.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_e + i as u32 * 2), h);
        }
        mem.write(MutPtr::from_bits(pc_e + prog_e.len() as u32 * 2), 0xdf00u16);
        let block_e = JitCompiler::compile_thumb_at_least(&mem, pc_e, 16, 1).expect("OOB Format 15");
        assert_eq!(block_e.instruction_count(), 3);
        for (addr6, addr5, addr4) in [
            (LINEAR_MEMORY_SIZE, LINEAR_MEMORY_SIZE, LINEAR_MEMORY_SIZE),
            (LINEAR_MEMORY_SIZE + 1, LINEAR_MEMORY_SIZE + 2, LINEAR_MEMORY_SIZE + 3),
            (0xffff_ff00, 0xffff_ff03, 0xffff_fffe),
        ] {
            let mut ctx_e = CpuContext { cpsr: 0x9000_0030, ticks_remaining: 50, ..Default::default() };
            ctx_e.regs[0] = 0xdead_beef;
            ctx_e.regs[1] = 0xcafe_babe;
            ctx_e.regs[2] = 0x1111_1111;
            ctx_e.regs[3] = 0x2222_2222;
            ctx_e.regs[4] = addr4;
            ctx_e.regs[5] = addr5;
            ctx_e.regs[6] = addr6;
            ctx_e.regs[15] = pc_e;
            lockstep_execute(&mut ctx_e, &block_e).expect("OOB Format 15 lockstep");
            assert_eq!(ctx_e.regs[2], 0);
            assert_eq!(ctx_e.regs[3], 0);
            assert_eq!(ctx_e.regs[4], 0);
            assert_eq!(ctx_e.regs[5], addr5.wrapping_add(8));
            assert_eq!(ctx_e.regs[6], addr6.wrapping_add(8));
            assert_eq!(ctx_e.cpsr & 0xf000_0000, 0x9000_0000);
        }

        // Part F: has_store guard blocks non-LR BX after STMIA, allows BX lr, and allows memcpy BackwardLoop.
        let pc_f = 0x3700u32;
        mem.write(MutPtr::from_bits(pc_f), fmt15(false, 6, 0b0000_0011)); // STMIA r6!, {r0, r1}
        mem.write(MutPtr::from_bits(pc_f + 2), 0x4700u16); // BX r0
        let block_f1 = JitCompiler::compile_thumb_at_least(&mem, pc_f, 16, 1).expect("STMIA stops before BX r0");
        assert_eq!(block_f1.instruction_count(), 1, "has_store must stop before non-LR BX r0");

        let pc_f2 = 0x3710u32;
        mem.write(MutPtr::from_bits(pc_f2), fmt15(false, 6, 0b0000_0011)); // STMIA r6!, {r0, r1}
        mem.write(MutPtr::from_bits(pc_f2 + 2), 0x4770u16); // BX lr
        let block_f2 = JitCompiler::compile_thumb_at_least(&mem, pc_f2, 16, 1).expect("STMIA + BX lr");
        assert_eq!(block_f2.instruction_count(), 2, "BX lr remains allowed after STMIA");

        // Tight Thumb memcpy loop: LDMIA r0!, {r2, r3}; STMIA r1!, {r2, r3}; SUBS r4, #1; BNE loop
        let pc_loop = 0x3720u32;
        let src_buf = 0x4_3000u32;
        let dst_buf = 0x4_3100u32;
        for i in 0..6u32 {
            mem.write(MutPtr::from_bits(src_buf + i * 4), 0x1000_0000 + i);
        }
        let loop_code: [u16; 4] = [
            fmt15(true, 0, 0b0000_1100),  // LDMIA r0!, {r2, r3}
            fmt15(false, 1, 0b0000_1100), // STMIA r1!, {r2, r3}
            0x3c01u16,                    // SUBS r4, #1
            0xd1fbu16,                    // BNE pc_loop (pc=pc_loop+6, pc+4=pc_loop+10, -10 => imm8 = -5 = 0xfb)
        ];
        for (i, h) in loop_code.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_loop + i as u32 * 2), h);
        }
        let block_loop = JitCompiler::compile_thumb_at_least(&mem, pc_loop, 16, 1).expect("Thumb LDMIA/STMIA loop");
        assert!(block_loop.is_loop());
        assert_eq!(block_loop.instruction_count(), 4);
        let mut ctx_loop = CpuContext { cpsr: 0x30, ticks_remaining: 100, ..Default::default() };
        ctx_loop.regs[0] = src_buf;
        ctx_loop.regs[1] = dst_buf;
        ctx_loop.regs[4] = 3;
        ctx_loop.regs[15] = pc_loop;
        lockstep_execute(&mut ctx_loop, &block_loop).expect("Thumb LDMIA/STMIA loop lockstep");
        assert_eq!(ctx_loop.regs[0], src_buf + 24);
        assert_eq!(ctx_loop.regs[1], dst_buf + 24);
        assert_eq!(ctx_loop.regs[4], 0);
        for i in 0..6u32 {
            assert_eq!(mem.read::<u32, false>(ConstPtr::from_bits(dst_buf + i * 4)), 0x1000_0000 + i);
        }

        // Part G: MAX_NATIVE_WORDS (128) budget stress test with full 8-reg LDMIA (rb in rlist).
        let pc_g = 0x3760u32;
        let buf_g = 0x4_3200u32;
        for i in 0..8u32 {
            mem.write(MutPtr::from_bits(buf_g + i * 4), 0xabc0_0000 + i);
        }
        let prog_g: [u16; 5] = [
            fmt15(true, 0, 0xff),  // 37 words
            fmt15(true, 0, 0xff),  // 74 words
            fmt15(true, 0, 0xff),  // 111 words
            fmt15(true, 0, 0xff),  // 148 words -> overflows 128-word budget -> trims!
            fmt15(false, 7, 0x7f),
        ];
        for (i, h) in prog_g.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_g + i as u32 * 2), h);
        }
        let block_g = JitCompiler::compile_thumb_at_least(&mem, pc_g, 16, 1).expect("8-reg LDMIA budget test");
        assert!(block_g.instruction_count() < prog_g.len());
        assert!(block_g.words().len() <= MAX_NATIVE_WORDS);
        let mut ctx_g = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
        ctx_g.regs[0] = buf_g;
        ctx_g.regs[15] = pc_g;
        lockstep_execute(&mut ctx_g, &block_g).expect("8-reg LDMIA lockstep");
        if block_g.instruction_count() == 1 {
            for i in 0..8u32 {
                assert_eq!(ctx_g.regs[i as usize], 0xabc0_0000 + i);
            }
        }

        TEST_MEM_BASE.with(|c| c.set(prev_base));
    }

    #[test]
    fn native_phase3_arm_prologues_mul_adr_and_thumb_pc_match_oracle() {
        let mut mem = Memory::new();
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));

        // Part A: ARM long multiply (UMULL/UMLAL/SMULL/SMLAL), DSP SMULBB/SMLABB (Q flag), CLZ, PLD, ADR.
        let pc_a = 0x3800u32;
        let prog_a: [u32; 11] = [
            0xe093_2190, // UMULLS r2, r3, r0, r1 (rd_lo=2, rd_hi=3, rs=1, rm=0, S=1)
            0xe0a5_4190, // UMLAL  r4, r5, r0, r1
            0xe0d7_6190, // SMULLS r6, r7, r0, r1
            0xe0e9_8190, // SMLAL  r8, r9, r0, r1
            0xe162_0180, // SMULBB r2, r0, r1
            0xe103_4180, // SMLABB r3, r0, r1, r4 (sets sticky Q on overflow)
            0xe16f_4f15, // CLZ    r4, r5
            0xf5d0_f000, // PLD    [r0] -> NOP
            0xe28f_5020, // ADR    r5, pc + 0x20 (ADD r5, pc, #0x20)
            0x024f_c010, // SUBEQ  r12, pc, #0x10 (conditional high-reg ADR)
            0x128f_e008, // ADDNE  lr, pc, #8
        ];
        for (i, w) in prog_a.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_a + i as u32 * 4), w);
        }
        mem.write(MutPtr::from_bits(pc_a + prog_a.len() as u32 * 4), 0xef00_0000u32);
        let block_a = JitCompiler::compile_at_least(&mem, pc_a, 32, 1).expect("Phase 3A mul/clz/pld/adr");
        assert_eq!(block_a.instruction_count(), prog_a.len());
        for cpsr in [0x0000_0010u32, 0x4000_0010u32, 0x6000_0010u32] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 100, ..Default::default() };
            ctx.regs[0] = 0x8000_8000;
            ctx.regs[1] = 0xffff_8000;
            ctx.regs[4] = 0x7fff_0000; // triggers Q saturation in SMLABB!
            ctx.regs[5] = 0x0003_4000;
            ctx.regs[8] = 0x1234_5678;
            ctx.regs[9] = 0xffff_fffe;
            ctx.regs[12] = 0xdead_0000;
            ctx.regs[14] = 0xbeef_0000;
            ctx.regs[15] = pc_a;
            lockstep_execute(&mut ctx, &block_a).expect("Phase 3A mul/clz/pld/adr lockstep");
        }

        // Part B1: ARM STMFD sp!, {r4-r12, lr} + conditional LDMNEFD sp!, {r4-r12, lr}
        // tested on BOTH aligned and unaligned SP with live flags.
        let pc_b1 = 0x3900u32;
        let prog_b1: [u32; 2] = [
            0xe92d_5ff0, // STMFD sp!, {r4-r12, lr}
            0x18bd_5ff0, // LDMNEFD sp!, {r4-r12, lr} (conditional block transfer)
        ];
        for (i, w) in prog_b1.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_b1 + i as u32 * 4), w);
        }
        mem.write(MutPtr::from_bits(pc_b1 + 8), 0xef00_0000u32);
        let block_b1 = JitCompiler::compile_at_least(&mem, pc_b1, 32, 1).expect("ARM STMFD/cond LDMFD high-reg");
        assert_eq!(block_b1.instruction_count(), 2);
        for sp_off in [0u32, 1, 2, 3] {
            for cpsr in [0x4000_0010u32, 0x0000_0010u32] {
                let mut ctx = CpuContext { cpsr, ticks_remaining: 100, ..Default::default() };
                for r in 0..13usize {
                    ctx.regs[r] = 0x1100_0000 + (r as u32) * 0x0101_0101;
                }
                ctx.regs[13] = 0x5_0000 + sp_off;
                ctx.regs[14] = 0x2000;
                ctx.regs[15] = pc_b1;
                lockstep_execute(&mut ctx, &block_b1).expect("ARM STMFD/cond LDMFD lockstep");
            }
        }

        // Part B2: ARM prologue STMFD sp!, {r4, r5, r10, r11, lr} + epilogue LDMFD sp!, {r4, r5, r10, r11, pc}
        // on aligned & unaligned SP, returning to ARM (bit0=0), Thumb (bit0=1), and halfword-aligned (bit1=1).
        let pc_b2 = 0x3920u32;
        let prog_b2: [u32; 2] = [
            0xe92d_4c30, // STMFD sp!, {r4, r5, r10, r11, lr}
            0xe8bd_8c30, // LDMFD sp!, {r4, r5, r10, r11, pc} (TermArmPopPc!)
        ];
        for (i, w) in prog_b2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_b2 + i as u32 * 4), w);
        }
        let block_b2 = JitCompiler::compile_at_least(&mem, pc_b2, 32, 1).expect("ARM STMFD + pop pc");
        assert_eq!(block_b2.instruction_count(), 2);
        for sp_off in [0u32, 1, 2, 3] {
            for (cpsr, ret_lr) in [(0x4000_0010u32, 0x2000u32), (0x0000_0010u32, 0x2001u32), (0x0000_0010u32, 0x2002u32)] {
                let mut ctx = CpuContext { cpsr, ticks_remaining: 100, ..Default::default() };
                for r in 0..13usize {
                    ctx.regs[r] = 0x2200_0000 + (r as u32) * 0x0101_0101;
                }
                ctx.regs[13] = 0x5_0400 + sp_off;
                ctx.regs[14] = ret_lr;
                ctx.regs[15] = pc_b2;
                lockstep_execute(&mut ctx, &block_b2).expect("ARM prologue/epilogue lockstep");
                let eff_lr = ret_lr.rotate_right(sp_off * 8);
                if (eff_lr & 1) == 0 {
                    assert_eq!(ctx.cpsr & 0x20, 0, "LDMFD even target must stay in ARM");
                    assert_eq!(ctx.regs[15] & 3, 0, "LDMFD ARM target must be 4-byte aligned");
                } else {
                    assert_ne!(ctx.cpsr & 0x20, 0, "LDMFD odd target must switch to Thumb");
                    assert_eq!(ctx.regs[15] & 1, 0, "LDMFD Thumb target must be 2-byte aligned");
                }
            }
        }

        // Part C: Conditional ARM LDM{cond}FD sp!, {..., pc}, MOV{cond} pc, lr, BL{cond}, BLX imm, BX{cond} Rm.
        let pc_c1 = 0x3980u32;
        mem.write(MutPtr::from_bits(pc_c1), 0x08bd_8810u32); // LDMEQFD sp!, {r4, r11, pc}
        let block_c1 = JitCompiler::compile_at_least(&mem, pc_c1, 8, 1).expect("cond TermArmPopPc");
        for (cpsr, sp) in [(0x4000_0010u32, 0x5_1000u32), (0x0000_0010u32, 0x5_1000u32), (0x4000_0010u32, 0x5_1002u32)] {
            mem.write(MutPtr::from_bits(0x5_1000u32), 0xaaaa_1111u32);
            mem.write(MutPtr::from_bits(0x5_1004u32), 0xbbbb_2222u32);
            mem.write(MutPtr::from_bits(0x5_1008u32), 0x0000_2401u32); // Thumb return!
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[13] = sp;
            ctx.regs[15] = pc_c1;
            lockstep_execute(&mut ctx, &block_c1).expect("cond TermArmPopPc lockstep");
        }

        let pc_c2 = 0x39a0u32;
        mem.write(MutPtr::from_bits(pc_c2), 0x11a0_f00eu32); // MOVNE pc, lr
        let block_c2 = JitCompiler::compile_at_least(&mem, pc_c2, 8, 1).expect("cond MOV pc, lr");
        for (cpsr, lr, taken, exp_pc, exp_thumb) in [
            (0x0000_0010u32, 0x2200u32, true, 0x2200u32, false),
            (0x4000_0010u32, 0x2200u32, false, pc_c2 + 4, false),
            (0x0000_0010u32, 0x2201u32, true, 0x2200u32, true),
            (0x0000_0010u32, 0x2202u32, true, 0x2200u32, false),
            (0x0000_0010u32, 0x2203u32, true, 0x2202u32, true),
        ] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[14] = lr;
            ctx.regs[15] = pc_c2;
            lockstep_execute(&mut ctx, &block_c2).expect("cond MOV pc, lr lockstep");
            assert_eq!(ctx.regs[15], exp_pc, "MOVNE pc, lr taken={taken} lr={lr:#x}");
            assert_eq!((ctx.cpsr & 0x20) != 0, exp_thumb, "MOVNE pc, lr Thumb bit lr={lr:#x}");
        }

        let pc_c3 = 0x39c0u32;
        mem.write(MutPtr::from_bits(pc_c3), 0x0b00_0010u32); // BLEQ +0x48
        let block_c3 = JitCompiler::compile_at_least(&mem, pc_c3, 8, 1).expect("cond ARM BL");
        for cpsr in [0x4000_0010u32, 0x0000_0010u32] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[14] = 0x9999_0000;
            ctx.regs[15] = pc_c3;
            lockstep_execute(&mut ctx, &block_c3).expect("cond ARM BL lockstep");
        }

        let pc_c4 = 0x39e0u32;
        mem.write(MutPtr::from_bits(pc_c4), 0xfb00_0005u32); // BLX imm (H=1 -> +2 byte offset, switch to Thumb!)
        let block_c4 = JitCompiler::compile_at_least(&mem, pc_c4, 8, 1).expect("ARM BLX imm");
        let mut ctx_c4 = CpuContext { cpsr: 0x0000_0010, ticks_remaining: 50, ..Default::default() };
        ctx_c4.regs[15] = pc_c4;
        lockstep_execute(&mut ctx_c4, &block_c4).expect("ARM BLX imm lockstep");
        assert_ne!(ctx_c4.cpsr & 0x20, 0, "BLX imm must set CPSR.T");

        let pc_c5 = 0x3a00u32;
        mem.write(MutPtr::from_bits(pc_c5), 0x012f_ff1cu32); // BXEQ r12
        let block_c5 = JitCompiler::compile_at_least(&mem, pc_c5, 8, 1).expect("cond ARM BX r12");
        for (cpsr, target) in [(0x4000_0010u32, 0x2601u32), (0x4000_0010u32, 0x2600u32), (0x0000_0010u32, 0x2601u32)] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[12] = target;
            ctx.regs[15] = pc_c5;
            lockstep_execute(&mut ctx, &block_c5).expect("cond ARM BX r12 lockstep");
        }

        // Part D: Thumb NOP, BX pc, BX r12, and unaligned-SP PUSH {r4, lr} + POP {r4, pc}.
        let pc_d1 = 0x3a40u32;
        mem.write(MutPtr::from_bits(pc_d1), 0xbf00u16); // NOP
        mem.write(MutPtr::from_bits(pc_d1 + 2), 0x4778u16); // BX pc (pc=0x3a42 -> (0x3a46)&!3 = 0x3a44, ARM)
        let block_d1 = JitCompiler::compile_thumb_at_least(&mem, pc_d1, 8, 1).expect("Thumb NOP + BX pc");
        assert_eq!(block_d1.instruction_count(), 2);
        let mut ctx_d1 = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
        ctx_d1.regs[14] = 0x7777_1235;
        ctx_d1.regs[15] = pc_d1;
        lockstep_execute(&mut ctx_d1, &block_d1).expect("Thumb NOP + BX pc lockstep");
        assert_eq!(ctx_d1.cpsr & 0x20, 0, "BX pc must switch to ARM");
        assert_eq!(ctx_d1.regs[14], 0x7777_1235, "BX pc must not clobber LR");

        let pc_d2 = 0x3a60u32;
        mem.write(MutPtr::from_bits(pc_d2), 0x4760u16); // BX r12
        let block_d2 = JitCompiler::compile_thumb_at_least(&mem, pc_d2, 8, 1).expect("Thumb BX r12");
        let mut ctx_d2 = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
        ctx_d2.regs[12] = 0x2801;
        ctx_d2.regs[15] = pc_d2;
        lockstep_execute(&mut ctx_d2, &block_d2).expect("Thumb BX r12 lockstep");

        let pc_d3 = 0x3a80u32;
        mem.write(MutPtr::from_bits(pc_d3), 0xb530u16);     // PUSH {r4, r5, lr}
        mem.write(MutPtr::from_bits(pc_d3 + 2), 0xbd30u16); // POP  {r4, r5, pc}
        let block_d3 = JitCompiler::compile_thumb_at_least(&mem, pc_d3, 8, 1).expect("Thumb PUSH/POP unaligned");
        assert_eq!(block_d3.instruction_count(), 2);
        for sp_off in [0u32, 1, 2, 3] {
            let mut ctx = CpuContext { cpsr: 0x30, ticks_remaining: 50, ..Default::default() };
            ctx.regs[4] = 0x1234_5678;
            ctx.regs[5] = 0x9abc_def0;
            ctx.regs[13] = 0x5_2000 + sp_off;
            ctx.regs[14] = 0x2a01;
            ctx.regs[15] = pc_d3;
            lockstep_execute(&mut ctx, &block_d3).expect("Thumb PUSH/POP unaligned lockstep");
        }

        TEST_MEM_BASE.with(|c| c.set(prev_base));
    }

    #[test]
    fn v13_3d_hotspots_lockstep_match_interpreter() {
        let mut mem = Memory::new();
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));

        // 1. ARM PC-relative register ALU (`ADD/SUB/RSB Rd, PC, Rm [, shift]` for low & high regs, cond & uncond).
        let pc1 = 0x4100u32;
        let prog1: [u32; 6] = [
            0xe08f_1001, // ADD   r1, pc, r1         (ADS PIC hotspot!)
            0xe08f_0000, // ADD   r0, pc, r0
            0xe08f_c082, // ADD   r12, pc, r2, lsl #1 (high rd)
            0xe04f_300b, // SUB   r3, pc, r11        (high rm)
            0x006f_a00a, // RSBEQ r10, pc, r10       (cond + high rd==rm)
            0x108f_4001, // ADDNE r4, pc, r1         (cond untaken/taken)
        ];
        for (i, w) in prog1.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc1 + i as u32 * 4), w);
        }
        let block1 = JitCompiler::compile_at_least(&mem, pc1, 6, 1).expect("PC-rel reg ALU");
        assert_eq!(block1.instruction_count(), 6);
        for cpsr in [0x4000_0010u32, 0x0000_0010u32] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[0] = 0x100;
            ctx.regs[1] = 0x200;
            ctx.regs[2] = 0x33;
            ctx.regs[10] = 0x5555;
            ctx.regs[11] = 0x1234;
            ctx.regs[15] = pc1;
            lockstep_execute(&mut ctx, &block1).expect("PC-rel reg ALU lockstep");
        }

        // 2. High-register ARM MUL / MLA (from simlink3d.ext 3D matrix transform loops).
        let pc2 = 0x4140u32;
        let prog2: [u32; 7] = [
            0xe00b_0b90, // MUL   r11, r0, r11
            0xe000_0b95, // MUL   r0, r5, r11
            0xe02c_ec90, // MLA   r12, r0, r12, lr
            0xe023_c390, // MLA   r3, r0, r3, r12
            0xe02c_ce93, // MLA   r12, r3, lr, r12
            0x001a_0590, // MULSEQ r10, r0, r5
            0x102a_b594, // MLANE r10, r4, r5, r11
        ];
        for (i, w) in prog2.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc2 + i as u32 * 4), w);
        }
        let block2 = JitCompiler::compile_at_least(&mem, pc2, 7, 1).expect("high-reg MUL/MLA");
        assert_eq!(block2.instruction_count(), 7);
        for cpsr in [0x4000_0010u32, 0x0000_0010u32] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[0] = 7;
            ctx.regs[3] = 11;
            ctx.regs[4] = 13;
            ctx.regs[5] = 17;
            ctx.regs[10] = 19;
            ctx.regs[11] = 23;
            ctx.regs[12] = 29;
            ctx.regs[14] = 31;
            ctx.regs[15] = pc2;
            lockstep_execute(&mut ctx, &block2).expect("high-reg MUL/MLA lockstep");
        }

        // 3. ARM STMIA/LDMIA with high base (sp/lr) and STMIB/LDMIB (including rn-in-list & unaligned).
        let pc3a = 0x4180u32;
        let prog3a: [u32; 3] = [
            0xe88e_100c, // STMIA lr, {r2, r3, r12}
            0xe88d_4004, // STMIA sp, {r2, lr}
            0xe98d_000f, // STMIB sp, {r0, r1, r2, r3}
        ];
        for (i, w) in prog3a.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc3a + i as u32 * 4), w);
        }
        let block3a = JitCompiler::compile_at_least(&mem, pc3a, 3, 1).expect("high-base/IB STM");
        assert_eq!(block3a.instruction_count(), 3);

        let pc3b = 0x41a0u32;
        let prog3b: [u32; 3] = [
            0xe9bd_000f, // LDMIB sp!, {r0, r1, r2, r3}
            0xe89e_4030, // LDMIA lr, {r4, r5, lr} (rn == lr in list!)
            0xe9b6_0003, // LDMIB r6!, {r0, r1}
        ];
        for (i, w) in prog3b.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc3b + i as u32 * 4), w);
        }
        let block3b = JitCompiler::compile_at_least(&mem, pc3b, 3, 1).expect("high-base/IB LDM");
        assert_eq!(block3b.instruction_count(), 3);

        for off in [0u32, 1, 2, 3] {
            let mut ctx = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
            ctx.regs[0] = 0x1111_2222;
            ctx.regs[1] = 0x3333_4444;
            ctx.regs[2] = 0x5555_6666;
            ctx.regs[3] = 0x7777_8888;
            ctx.regs[6] = 0x6_1000 + off;
            ctx.regs[12] = 0x9999_aaaa;
            ctx.regs[13] = 0x6_2000 + off;
            ctx.regs[14] = 0x6_3000 + off;
            ctx.regs[15] = pc3a;
            lockstep_execute(&mut ctx, &block3a).expect("high-base/IB STM lockstep");
            ctx.regs[15] = pc3b;
            lockstep_execute(&mut ctx, &block3b).expect("high-base/IB LDM lockstep");
        }

        // 4. Single-register ARM POP {pc}: `LDR{cond} pc, [sp], #imm12` (e.g. #4 and #20, ARM & Thumb return).
        let pc4 = 0x41c0u32;
        mem.write(MutPtr::from_bits(pc4), 0xe28d_d00c_u32); // ADD sp, sp, #12
        mem.write(MutPtr::from_bits(pc4 + 4), 0xe49d_f014_u32); // LDR pc, [sp], #20
        let block4 = JitCompiler::compile_at_least(&mem, pc4, 8, 1).expect("LDR pc, [sp], #20");
        assert_eq!(block4.instruction_count(), 2);
        for (sp_off, target) in [(0u32, 0x2400u32), (2u32, 0x2401u32)] {
            mem.write(MutPtr::from_bits(0x6_400c), target);
            let mut ctx = CpuContext { cpsr: 0x10, ticks_remaining: 50, ..Default::default() };
            ctx.regs[13] = 0x6_4000 + sp_off;
            ctx.regs[15] = pc4;
            lockstep_execute(&mut ctx, &block4).expect("LDR pc, [sp], #20 lockstep");
        }

        TEST_MEM_BASE.with(|c| c.set(prev_base));
    }

    #[test]
    fn v19_cross_isa_burst_chaining_and_arm_indirect_ldr_pc_lockstep() {
        let mut mem = Memory::new();
        let prev_base = TEST_MEM_BASE.with(|c| c.replace(mem.raw_data_ptr_mut()));

        // 1. ARM `MOV{cond} Rd, pc` + `LDR{cond} pc, [Rn, #+/-imm12]` + `LDR{cond} pc, [pc, Rm, LSL #2]`.
        let pc_mov = 0x4300u32;
        let prog_mov: [u32; 4] = [
            0xe1a0_e00f, // MOV   lr, pc  (lr = pc_mov + 8)
            0x01a0_300f, // MOVEQ r3, pc  (r3 = pc_mov + 12 when Z=1)
            0x11a0_c00f, // MOVNE r12, pc (r12 = pc_mov + 16 when Z=0)
            0xe280_0001, // ADD   r0, r0, #1
        ];
        for (i, w) in prog_mov.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(pc_mov + i as u32 * 4), w);
        }
        mem.write(MutPtr::from_bits(pc_mov + 16), 0xef00_0000_u32); // SWI 0 sentinel
        let block_mov = JitCompiler::compile_at_least(&mem, pc_mov, 8, 1).expect("MOV Rd, pc");
        assert_eq!(block_mov.instruction_count(), 4);
        for cpsr in [0x4000_0010u32, 0x0000_0010u32] {
            let mut ctx = CpuContext { cpsr, ticks_remaining: 50, ..Default::default() };
            ctx.regs[3] = 0x1111;
            ctx.regs[12] = 0x2222;
            ctx.regs[14] = 0x3333;
            ctx.regs[15] = pc_mov;
            lockstep_execute(&mut ctx, &block_mov).expect("MOV Rd, pc lockstep");
            assert_eq!(ctx.regs[14], pc_mov + 8);
        }

        // ADS 1.2 `MR_C_FUNCTION_TABLE` indirect call: `MOV lr, pc; LDR pc, [r9, #132]`
        // tested across ARM target, Thumb target (bit0=1), unaligned table base, and OOB base.
        let pc_ind = 0x4340u32;
        mem.write(MutPtr::from_bits(pc_ind), 0xe1a0_e00f_u32);     // MOV lr, pc
        mem.write(MutPtr::from_bits(pc_ind + 4), 0xe599_f084_u32); // LDR pc, [r9, #132]
        let block_ind = JitCompiler::compile_at_least(&mem, pc_ind, 8, 1).expect("MOV lr, pc + LDR pc, [r9, #132]");
        assert_eq!(block_ind.instruction_count(), 2);
        let tbl_base = 0x6_5000u32;
        for target in [0x0000_4600u32, 0x0000_4621u32] {
            mem.write(MutPtr::from_bits(tbl_base + 132), target);
            for residue in [0u32, 1, 2, 3] {
                let mut ctx = CpuContext { cpsr: 0xa000_0010, ticks_remaining: 50, ..Default::default() };
                ctx.regs[0] = 0xdead_beef;
                ctx.regs[9] = tbl_base + residue;
                ctx.regs[15] = pc_ind;
                lockstep_execute(&mut ctx, &block_ind).expect("LDR pc, [r9, #132] lockstep");
            }
        }
        // OOB table base -> loads 0 cleanly without crashing.
        {
            let mut ctx_oob = CpuContext { cpsr: 0x0000_0010, ticks_remaining: 50, ..Default::default() };
            ctx_oob.regs[9] = 0x0190_0000;
            ctx_oob.regs[15] = pc_ind;
            lockstep_execute(&mut ctx_oob, &block_ind).expect("OOB LDR pc lockstep");
            assert_eq!(ctx_oob.regs[15], 0);
        }

        // Conditional ARM switch jump table: `CMP r0, #2; LDRLS pc, [pc, r0, LSL #2]`
        // At pc_sw + 4 (`0x4384`), `pc + 8 == 0x438c`, so table entries live at `0x438c + r0 * 4`.
        let pc_sw = 0x4380u32;
        mem.write(MutPtr::from_bits(pc_sw), 0xe350_0002_u32);     // CMP   r0, #2
        mem.write(MutPtr::from_bits(pc_sw + 4), 0x979f_f100_u32); // LDRLS pc, [pc, r0, LSL #2]
        mem.write(MutPtr::from_bits(pc_sw + 8), 0xe3a0_10ff_u32); // fallthrough sentinel
        mem.write(MutPtr::from_bits(0x438c), 0x0000_4700_u32);    // case 0: ARM target
        mem.write(MutPtr::from_bits(0x4390), 0x0000_4721_u32);    // case 1: Thumb target!
        mem.write(MutPtr::from_bits(0x4394), 0x0000_4740_u32);    // case 2: ARM target
        let block_sw = JitCompiler::compile_at_least(&mem, pc_sw, 8, 1).expect("switch LDRLS pc, [pc, r0, LSL #2]");
        assert_eq!(block_sw.instruction_count(), 2);
        for case_idx in 0..=4u32 {
            let mut ctx = CpuContext { cpsr: 0x0000_0010, ticks_remaining: 50, ..Default::default() };
            ctx.regs[0] = case_idx;
            ctx.regs[15] = pc_sw;
            lockstep_execute(&mut ctx, &block_sw).expect("switch LDRLS pc lockstep");
        }

        // 2. Cross-ISA Burst Chaining (`Thumb loop -> BLX r4 ARM native stub -> BX lr -> Thumb`):
        // 5 full Thumb <-> ARM round-trips must execute inside ONE single burst (`bursts == 1`)!
        // 0x4400 (Thumb): ADDS r0, #1 (3001); BLX r4 (47a0)
        // 0x4404 (Thumb): SUBS r5, #1 (3d01); BNE 0x4400 (d1fb: pc=0x4406, +4=0x440a, -10 => -5 = 0xfb)
        // 0x4408 (Thumb): ADDS r0, #100 (3064); SWI 0 (df00)
        // 0x4500 (ARM):   LDR r2, [pc, #56] (e59f2038 -> [0x4540]); ADD r0, r0, r2 (e0800002); BX lr (e12fff1e)
        for (addr, hw) in [
            (0x4400u32, 0x3001u16),
            (0x4402, 0x47a0),
            (0x4404, 0x3d01),
            (0x4406, 0xd1fb),
            (0x4408, 0x3032),
            (0x440a, 0x3032),
            (0x440c, 0xdf00),
        ] {
            mem.write(MutPtr::from_bits(addr), hw);
        }
        mem.write(MutPtr::from_bits(0x4500), 0xe59f_2038_u32);
        mem.write(MutPtr::from_bits(0x4504), 0xe080_0002_u32);
        mem.write(MutPtr::from_bits(0x4508), 0xe12f_ff1e_u32);
        mem.write(MutPtr::from_bits(0x4540), 10u32);

        let mut engine = Engine::default();
        engine.enable_test_oracle();
        let prev_ls = engine::TEST_NATIVE_LOCKSTEP.with(|c| c.replace(true));

        let (slot_head, _, _) = engine.prepare_thumb_execution(&mut mem, 0x4400, 500).unwrap();
        let _ = engine.prepare_execution(&mut mem, 0x4500, 500).unwrap();
        let _ = engine.prepare_thumb_execution(&mut mem, 0x4404, 500).unwrap();
        let _ = engine.prepare_thumb_execution(&mut mem, 0x4408, 500).unwrap();

        let mut bctx = CpuContext {
            cpsr: 0x0000_0030, // User + Thumb
            mem_base: mem.raw_data_ptr_mut() as u32,
            ticks_remaining: 500,
            ..Default::default()
        };
        bctx.regs[4] = 0x4500; // ARM stub (bit 0 == 0)
        bctx.regs[5] = 5;      // 5 loop iterations
        bctx.regs[15] = 0x4400;

        let (_ticks, blocks) = engine.execute_burst_from_slot(slot_head, &mut bctx, true).unwrap();
        engine::TEST_NATIVE_LOCKSTEP.with(|c| c.set(prev_ls));

        // 5 * (block@4400 + block@4500 + block@4404) + block@4408 = 16 blocks in 1 burst!
        assert_eq!(blocks, 16, "all 5 Thumb<->ARM iterations + exit block must chain in 1 burst");
        assert_eq!(bctx.regs[0], 5 * (1 + 10) + 100);
        assert_eq!(bctx.regs[5], 0);
        assert_eq!(bctx.regs[15], 0x440c, "must stop right at uncompiled SWI 0");
        assert_ne!(bctx.cpsr & 0x20, 0, "must finish in Thumb state");

        TEST_MEM_BASE.with(|c| c.set(prev_base));
    }
}
