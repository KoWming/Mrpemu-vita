/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::abi::{CallFromGuest, GuestFunction};
use crate::mem::{Memory, MutPtr};
use crate::mythroad::Mythroad;

type HostFunction = &'static dyn CallFromGuest;
type HostData = fn(&Mythroad) -> u32;

#[derive(Clone, Copy)]
pub struct NamedHostFunction {
    pub name: &'static str,
    pub func: HostFunction,
}

#[derive(Clone, Copy)]
pub enum Export {
    Func(NamedHostFunction),
    Data(HostData),
}

pub type FunctionExports = &'static [Export];

const FUNCTION_TABLE: FunctionExports = crate::mythroad::MR_C_FUNCTION_TABLE;

#[macro_export]
macro_rules! export_c_func {
    ($name:ident ($($_:ty),*)) => {
        $crate::syscall::NamedHostFunction {
            name: stringify!($name),
            func: &($name as fn(&mut $crate::Environment, $($_),*) -> _),
        }
    };
}
pub use crate::export_c_func;

#[macro_export]
macro_rules! export_c_data {
    ($($field:ident).+) => {
        |mythroad: &$crate::mythroad::Mythroad| mythroad.$($field).+.to_bits()
    };
}
pub use crate::export_c_data;

pub struct Syscall {
    host_functions: Vec<HostFunction>,
    host_function_names: Vec<&'static str>,
    return_to_host_routine: Option<GuestFunction>,
    function_table: Option<MutPtr<u32>>,
    mr_get_time_table_entry: Option<MutPtr<u32>>,
    mr_get_time_svc_stub: Option<MutPtr<u32>>,
    mr_get_time_native_stub: Option<MutPtr<u32>>,
    mr_time_ms_slot: Option<MutPtr<u32>>,
    pub svc_memcpy: u32,
    pub svc_memmove: u32,
    pub svc_memset: u32,
    pub svc_draw_point: u32,
    pub svc_draw_bitmap: u32,
    pub svc_draw_rect: u32,
    pub svc_plat_draw_char: u32,
    pub svc_get_time: u32,
    pub svc_strlen: u32,
    pub svc_strcmp: u32,
    pub svc_strncmp: u32,
    pub svc_strcpy: u32,
    pub svc_strncpy: u32,
    pub svc_memcmp: u32,
    pub svc_malloc: u32,
    pub svc_free: u32,
    pub svc_get_screen_info: u32,
    pub svc_get_char_bitmap: u32,
    pub svc_rand: u32,
    pub svc_div: u32,
    pub svc_mod: u32,
    pub svc_open: u32,
    pub svc_close: u32,
    pub svc_read: u32,
    pub svc_seek: u32,
    pub svc_info: u32,
    pub svc_get_len: u32,
    pub svc_find_start: u32,
    pub svc_find_get_next: u32,
    pub svc_find_stop: u32,
    pub svc_atoi: u32,
    pub svc_c2u: u32,
    pub svc_draw_text: u32,
}

fn encode_a32_svc(imm: u32) -> u32 {
    assert!(imm & 0xff000000 == 0);
    imm | 0xef000000
}
fn encode_a32_ret() -> u32 {
    0xe12fff1e
}
fn encode_a32_trap() -> u32 {
    0xe7ffdefe
}
fn encode_a32_b(cond: u32, from_word: usize, to_word: usize) -> u32 {
    let offset = (to_word as isize) - (from_word as isize + 2);
    assert!((-0x80_0000..=0x7f_ffff).contains(&offset));
    (cond << 28) | 0x0a00_0000 | ((offset as i32 as u32) & 0x00ff_ffff)
}

fn write_arm_routine(mem: &mut Memory, routine: &[u32]) -> MutPtr<u32> {
    let ptr: MutPtr<u32> = mem.alloc((routine.len() * 4) as u32).cast();
    for (i, &word) in routine.iter().enumerate() {
        mem.write(ptr + i as u32, word);
    }
    ptr
}

/// Install a 2-instruction JIT-compilable ARM routine for `mr_get_time()` (`ldr r0, [pc, #56]; bx lr`)
/// paired with a live `u32` millisecond slot placed 64 bytes away (>= 2 32-byte lines from the stub
/// code so host clock updates never touch a marked JIT code line or advance `code_epoch`).
fn install_native_get_time_stub(mem: &mut Memory) -> (MutPtr<u32>, MutPtr<u32>) {
    let stub: MutPtr<u32> = mem.calloc(17 * 4).cast();
    mem.write(stub + 0, 0xe59f_0038); // ldr r0, [pc, #56] -> loads [stub + 64]
    mem.write(stub + 1, encode_a32_ret()); // bx lr
    mem.write(stub + 2, encode_a32_trap());
    (stub, stub + 16)
}

/// Install an ARM guest stub for `mr_sprintf(buf, fmt, ...)` that runs the host
/// variadic formatter with untouched `r0..r3` and `sp`, then materializes the exact
/// ARM ADS 1.2 variadic prologue stack footprint (`push {r1-r3}; push {r4, lr}`)
/// at `[orig_sp - 20 .. orig_sp)` before restoring `sp` and returning via `bx lr`.
///
/// Games compiled with ARM ADS 1.2 (such as `罪恶都市 版本二.mrp` / `gghjt.mrp`)
/// rely on `mr_sprintf` populating `[orig_sp - 16]` with a valid code return address
/// (`lr >= 0x20_0000`) when a subsequent helper passes an uninitialized stack `len`
/// variable at that exact slot to `mrc_readFileFromMrpEx`.
fn install_native_sprintf_stub(mem: &mut Memory, svc: u32) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            encode_a32_svc(svc), // 0: svc  #svc_sprintf  ; host sprintf reads r0..r3 & [sp+0..], sets r0 = len
            0xe92d_000e,         // 1: push {r1, r2, r3}  ; [orig_sp - 12 .. orig_sp - 4] = r1..r3
            0xe92d_4010,         // 2: push {r4, lr}      ; [orig_sp - 20] = r4, [orig_sp - 16] = lr
            0xe28d_d014,         // 3: add  sp, sp, #20   ; restore sp = orig_sp
            0xe12f_ff1e,         // 4: bx   lr            ; return r0 (ARM or Thumb interworking)
        ],
    )
}

/// On PS Vita hardware, `mr_printf` is a pure debug no-op returning 0; run it as a
/// 5-word native ARM block (including the ADS 1.2 variadic stack frame) with zero SVC exits.
#[cfg(target_os = "vita")]
fn install_native_printf_noop_stub(mem: &mut Memory) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe92d_000e, // 0: push {r1, r2, r3}
            0xe92d_4010, // 1: push {r4, lr}
            0xe3a0_0000, // 2: mov  r0, #0
            0xe28d_d014, // 3: add  sp, sp, #20
            0xe12f_ff1e, // 4: bx   lr
        ],
    )
}

/// Install a pure-ARMv4T/v5 guest routine for `mr_strlen(s: *const u8) -> u32`.
/// Empty strings return in a single JIT block (`BXEQ lr`); non-empty strings run a
/// 3-instruction `BackwardLoop` block (~6 host instructions/byte) with zero SVC exits.
fn install_native_strlen_stub(mem: &mut Memory) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe5d0_2000, //  0: ldrb  r2, [r0]       ; r2 = s[0]
            0xe280_1001, //  1: add   r1, r0, #1     ; r1 = s + 1
            0xe352_0000, //  2: cmp   r2, #0
            0x03a0_0000, //  3: moveq r0, #0
            0x012f_ff1e, //  4: bxeq  lr             ; fast 1-block return for ""
            0xe4d1_2001, //  5: ldrb  r2, [r1], #1   ; BackwardLoop header: r2 = *r1++
            0xe352_0000, //  6: cmp   r2, #0
            0x1aff_fffc, //  7: bne   5              ; loop while r2 != 0
            0xe041_0000, //  8: sub   r0, r1, r0     ; (s + len + 1) - s
            0xe240_0001, //  9: sub   r0, r0, #1     ; len
            0xe12f_ff1e, // 10: bx    lr
        ],
    )
}

/// Install a pure-ARMv4T/v5 guest routine for `mr_strcmp(s1: *const u8, s2: *const u8) -> i32`.
/// Entry word 0 is a 5-instruction `BackwardLoop` block; exits immediately on first mismatch
/// or NUL and returns exact `-1` / `0` / `1` using unsigned byte order (`u8`, GBK-safe).
fn install_native_strcmp_stub(mem: &mut Memory) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe4d0_2001, // 0: ldrb  r2, [r0], #1    ; BackwardLoop header: r2 = *s1++
            0xe4d1_3001, // 1: ldrb  r3, [r1], #1    ; r3 = *s2++
            0xe352_0001, // 2: cmp   r2, #1          ; C=1 (HS) iff r2 >= 1; Z=0 if r2 == 0
            0x2152_0003, // 3: cmphs r2, r3          ; if r2 >= 1: Z=1 (EQ) iff r2 == r3
            0x0aff_fffa, // 4: beq   0               ; continue iff r2 >= 1 && r2 == r3
            0xe152_0003, // 5: cmp   r2, r3          ; unsigned byte compare of final (ca, cb)
            0x33e0_0000, // 6: mvnlo r0, #0          ; ca < cb -> -1
            0x83a0_0001, // 7: movhi r0, #1          ; ca > cb -> +1
            0x03a0_0000, // 8: moveq r0, #0          ; ca == cb == 0 -> 0
            0xe12f_ff1e, // 9: bx    lr
        ],
    )
}

/// Install a pure-ARMv4T/v5 guest routine for `mr_strcpy(dst: *mut u8, src: *const u8) -> *mut u8`.
/// Preserves `r0 = dst`, copies `""` in a single JIT block, and copies non-empty strings
/// in a 4-instruction `BackwardLoop` block with inline JIT SMC tracking and zero SVC exits.
fn install_native_strcpy_stub(mem: &mut Memory) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe4d1_2001, // 0: ldrb  r2, [r1], #1    ; r2 = *src++
            0xe280_3001, // 1: add   r3, r0, #1      ; r3 = dst + 1 (preserves r0 = dst)
            0xe5c0_2000, // 2: strb  r2, [r0]        ; dst[0] = r2
            0xe352_0000, // 3: cmp   r2, #0
            0x012f_ff1e, // 4: bxeq  lr              ; fast 1-block return for ""
            0xe4d1_2001, // 5: ldrb  r2, [r1], #1    ; BackwardLoop header: r2 = *src++
            0xe4c3_2001, // 6: strb  r2, [r3], #1    ; *r3++ = r2
            0xe352_0000, // 7: cmp   r2, #0
            0x1aff_fffb, // 8: bne   5               ; loop until NUL copied
            0xe12f_ff1e, // 9: bx    lr              ; return r0 (dst)
        ],
    )
}

/// Install an ARM guest routine for `mr_strncpy(dst: *mut u8, src: *const u8, n: u32) -> *mut u8`.
/// Handles `n == 0` in 1 block, executes non-overlapping copies + C-standard NUL padding up to
/// 4096 B in pure hardware registers `r0..r3` inside two `BackwardLoop` blocks (with inline JIT
/// SMC tracking and zero SVC exits), and delegates `n > 4096`, overlaps, or OOB to `svc_strncpy`.
fn install_native_strncpy_stub(mem: &mut Memory, svc: u32) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe352_0000,               //  0: cmp    r2, #0
            0x012f_ff1e,               //  1: bxeq   lr                ; n == 0 -> return dst
            0xe352_0a01,               //  2: cmp    r2, #0x1000       ; n <= 4096?
            0x9350_0506,               //  3: cmpls  r0, #0x0180_0000  ; dst <= LINEAR_MEMORY_SIZE?
            0x9351_0506,               //  4: cmpls  r1, #0x0180_0000  ; src <= LINEAR_MEMORY_SIZE?
            0x9080_3002,               //  5: addls  r3, r0, r2        ; dst + n
            0x9353_0506,               //  6: cmpls  r3, #0x0180_0000  ; dst + n <= LINEAR_MEMORY_SIZE?
            0x9081_3002,               //  7: addls  r3, r1, r2        ; src + n
            0x9353_0506,               //  8: cmpls  r3, #0x0180_0000  ; src + n <= LINEAR_MEMORY_SIZE?
            encode_a32_b(0x8, 9, 29),  //  9: bhi    29                ; n > 4096 or OOB -> .Lsvc_fallback
            0xe350_0000,               // 10: cmp    r0, #0            ; dst == NULL?
            0x1351_0000,               // 11: cmpne  r1, #0            ; or src == NULL?
            encode_a32_b(0x0, 12, 29), // 12: beq    29                ; NULL -> .Lsvc_fallback
            0xe040_3001,               // 13: sub    r3, r0, r1        ; dst.wrapping_sub(src)
            0xe153_0002,               // 14: cmp    r3, r2            ; LO iff 0 <= dst - src < n
            encode_a32_b(0x3, 15, 29), // 15: blo    29                ; overlap -> .Lsvc_fallback
            0xe1a0_c000,               // 16: mov    r12, r0           ; save orig_dst once outside loops
            0xe4d1_3001,               // 17: ldrb   r3, [r1], #1      ; .Lcopy BackwardLoop header: r3 = *src++
            0xe4c0_3001,               // 18: strb   r3, [r0], #1      ; *dst++ = r3 (copies first NUL too)
            0xe252_2001,               // 19: subs   r2, r2, #1        ; r2 -= 1; Z=1 iff r2 == 0
            0x1353_0000,               // 20: cmpne  r3, #0            ; if r2 > 0: Z=1 iff r3 == 0
            encode_a32_b(0x1, 21, 17), // 21: bne    17                ; continue iff r2 > 0 && r3 != 0
            0xe352_0000,               // 22: cmp    r2, #0
            encode_a32_b(0x0, 23, 27), // 23: beq    27                ; r2 == 0 -> .Ldone
            0xe4c0_3001,               // 24: strb   r3, [r0], #1      ; .Lpad BackwardLoop header (r3 == 0)
            0xe252_2001,               // 25: subs   r2, r2, #1
            encode_a32_b(0x1, 26, 24), // 26: bne    24
            0xe1a0_000c,               // 27: mov    r0, r12           ; .Ldone: restore orig_dst
            0xe12f_ff1e,               // 28: bx     lr
            encode_a32_svc(svc),       // 29: svc    #svc_strncpy      ; .Lsvc_fallback
            0xe12f_ff1e,               // 30: bx     lr
        ],
    )
}

/// Install a pure-ARMv4T/v5 guest routine for `mr_strncmp(s1: *const u8, s2: *const u8, n: u32) -> i32`.
/// Handles `n == 0` in 1 block and compares up to `n` unsigned bytes (`u8`, GBK-safe) in a
/// 6-instruction `BackwardLoop` block with zero stack traffic and zero SVC exits.
fn install_native_strncmp_stub(mem: &mut Memory) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe252_c001,               //  0: subs  r12, r2, #1   ; r12 = n - 1; LO (C=0) iff n == 0
            0x33a0_0000,               //  1: movlo r0, #0
            0x312f_ff1e,               //  2: bxlo  lr            ; fast 1-block return for n == 0
            0xe4d0_2001,               //  3: ldrb  r2, [r0], #1  ; BackwardLoop header: r2 = *s1++
            0xe4d1_3001,               //  4: ldrb  r3, [r1], #1  ; r3 = *s2++
            0xe25c_c001,               //  5: subs  r12, r12, #1  ; HS iff old_r12 >= 1; LO+NE if last byte
            0x2352_0001,               //  6: cmphs r2, #1        ; if HS: C=1 iff r2 >= 1, C=0/Z=0 if NUL
            0x2152_0003,               //  7: cmphs r2, r3        ; if HS: EQ iff r2 == r3
            encode_a32_b(0x0, 8, 3),   //  8: beq   3             ; continue iff budget > 0 && r2 >= 1 && r2 == r3
            0xe152_0003,               //  9: cmp   r2, r3
            0x33e0_0000,               // 10: mvnlo r0, #0        ; -1
            0x83a0_0001,               // 11: movhi r0, #1        ; +1
            0x03a0_0000,               // 12: moveq r0, #0        ;  0
            0xe12f_ff1e,               // 13: bx    lr
        ],
    )
}

/// Install an ARM guest routine for `mr_memcmp(a: *const c_void, b: *const c_void, n: u32) -> i32`.
/// Handles `n == 0` in 1 block, runs `1 <= n <= 4096` unsigned byte comparisons (including
/// embedded NULs) in a 5-instruction `BackwardLoop` block with zero stack traffic or SVC exits,
/// and delegates `n > 4096` to `svc_memcmp`.
fn install_native_memcmp_stub(mem: &mut Memory, svc: u32) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe352_0000,               //  0: cmp   r2, #0
            0x03a0_0000,               //  1: moveq r0, #0
            0x012f_ff1e,               //  2: bxeq  lr             ; fast 1-block return for n == 0
            0xe352_0a01,               //  3: cmp   r2, #0x1000    ; n <= 4096?
            encode_a32_b(0x8, 4, 16),  //  4: bhi   16             ; n > 4096 -> svc_memcmp
            0xe242_c001,               //  5: sub   r12, r2, #1    ; r12 = n - 1 (0..=4095)
            0xe4d0_2001,               //  6: ldrb  r2, [r0], #1   ; BackwardLoop header: r2 = *a++
            0xe4d1_3001,               //  7: ldrb  r3, [r1], #1   ; r3 = *b++
            0xe25c_c001,               //  8: subs  r12, r12, #1   ; HS iff old_r12 >= 1; LO+NE on last byte
            0x2152_0003,               //  9: cmphs r2, r3         ; if HS: EQ iff r2 == r3
            encode_a32_b(0x0, 10, 6),  // 10: beq   6              ; continue iff budget > 0 && r2 == r3
            0xe152_0003,               // 11: cmp   r2, r3
            0x33e0_0000,               // 12: mvnlo r0, #0         ; -1
            0x83a0_0001,               // 13: movhi r0, #1         ; +1
            0x03a0_0000,               // 14: moveq r0, #0         ;  0
            0xe12f_ff1e,               // 15: bx    lr
            encode_a32_svc(svc),       // 16: svc   #svc_memcmp    ; fallback for n > 4096
            0xe12f_ff1e,               // 17: bx    lr
        ],
    )
}

/// Install an ARM guest routine for `mr_memset(dst: *mut c_void, ch: u32, n: u32) -> *mut c_void`.
/// Executes `0 <= n <= 4096` in-bounds fills natively inside JIT bursts (head alignment + 8-byte
/// `BackwardLoop` + branchless bit-test tail, with automatic JIT 32B SMC tracking), while
/// delegating `n > 4096` (e.g. full-screen clears) or NULL/OOB writes to `svc_memset`.
fn install_native_memset_stub(mem: &mut Memory, svc: u32) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe352_0000,               //  0: cmp    r2, #0
            0x012f_ff1e,               //  1: bxeq   lr                ; n == 0 -> return dst
            0xe352_0a01,               //  2: cmp    r2, #0x1000       ; n <= 4096?
            0x9350_0506,               //  3: cmpls  r0, #0x0180_0000  ; dst <= LINEAR_MEMORY_SIZE?
            0x9080_3002,               //  4: addls  r3, r0, r2        ; dst + n (no u32 overflow)
            0x9353_0506,               //  5: cmpls  r3, #0x0180_0000  ; dst + n <= LINEAR_MEMORY_SIZE?
            encode_a32_b(0x8, 6, 39),  //  6: bhi    39                ; n > 4096 or OOB -> svc_memset
            0xe350_0000,               //  7: cmp    r0, #0            ; dst == NULL?
            encode_a32_b(0x0, 8, 39),  //  8: beq    39                ; NULL -> svc_memset warning
            0xe201_10ff,               //  9: and    r1, r1, #0xff     ; ch &= 0xff
            0xe1a0_3000,               // 10: mov    r3, r0            ; cursor = dst (preserves r0)
            0xe352_0004,               // 11: cmp    r2, #4
            encode_a32_b(0x3, 12, 34), // 12: blo    34                ; 1..=3 bytes -> .Lsmall_tail
            0xe181_1401,               // 13: orr    r1, r1, r1, lsl #8
            0xe313_0001,               // 14: tst    r3, #1            ; align bit 0
            0x14c3_1001,               // 15: strbne r1, [r3], #1
            0x1242_2001,               // 16: subne  r2, r2, #1
            0xe313_0002,               // 17: tst    r3, #2            ; align bit 1 (r3 is 2B-aligned)
            0x10c3_10b2,               // 18: strhne r1, [r3], #2
            0x1242_2002,               // 19: subne  r2, r2, #2        ; r3 is now 4B-aligned, r2 >= 1
            0xe181_1801,               // 20: orr    r1, r1, r1, lsl #16
            0xe252_2008,               // 21: subs   r2, r2, #8        ; HS iff remaining >= 8
            encode_a32_b(0x3, 22, 27), // 22: blo    27                ; < 8 -> .Lword_tail
            0xe483_1004,               // 23: str    r1, [r3], #4      ; .Lloop8 BackwardLoop header
            0xe483_1004,               // 24: str    r1, [r3], #4
            0xe252_2008,               // 25: subs   r2, r2, #8
            encode_a32_b(0x2, 26, 23), // 26: bhs    23
            0xe312_0004,               // 27: tst    r2, #4            ; .Lword_tail: bits[2:0] == rem
            0x1483_1004,               // 28: strne  r1, [r3], #4
            0xe312_0002,               // 29: tst    r2, #2
            0x10c3_10b2,               // 30: strhne r1, [r3], #2
            0xe312_0001,               // 31: tst    r2, #1
            0x14c3_1001,               // 32: strbne r1, [r3], #1
            0xe12f_ff1e,               // 33: bx     lr
            0xe252_2002,               // 34: subs   r2, r2, #2        ; .Lsmall_tail: n in 1..=3
            0xe4c3_1001,               // 35: strb   r1, [r3], #1
            0x24c3_1001,               // 36: strbhs r1, [r3], #1
            0x84c3_1001,               // 37: strbhi r1, [r3], #1
            0xe12f_ff1e,               // 38: bx     lr
            encode_a32_svc(svc),       // 39: svc    #svc_memset       ; .Lsvc_fallback
            0xe12f_ff1e,               // 40: bx     lr
        ],
    )
}

/// Install an ARM guest routine for `mr_memcpy(dst: *mut c_void, src: *const c_void, n: u32) -> *mut c_void`.
/// Validates exact guest bounds (including `n == 0` OOB rejection) and backward-overlap safety:
/// non-overlapping (or `dst <= src`) copies up to 4096 B run in pure hardware registers `r0..r3`
/// inside JIT bursts (8-byte word `BackwardLoop` when co-aligned, byte `BackwardLoop` otherwise),
/// while `n > 4096`, backward overlaps (`0 < dst - src < n`), or OOB ranges delegate to `svc_memcpy`.
fn install_native_memcpy_stub(mem: &mut Memory, svc: u32) -> MutPtr<u32> {
    write_arm_routine(
        mem,
        &[
            0xe352_0a01,               //  0: cmp    r2, #0x1000       ; n <= 4096?
            0x9350_0506,               //  1: cmpls  r0, #0x0180_0000  ; dst <= LINEAR_MEMORY_SIZE?
            0x9351_0506,               //  2: cmpls  r1, #0x0180_0000  ; src <= LINEAR_MEMORY_SIZE?
            0x9080_3002,               //  3: addls  r3, r0, r2        ; dst + n
            0x9353_0506,               //  4: cmpls  r3, #0x0180_0000  ; dst + n <= LINEAR_MEMORY_SIZE?
            0x9081_3002,               //  5: addls  r3, r1, r2        ; src + n
            0x9353_0506,               //  6: cmpls  r3, #0x0180_0000  ; src + n <= LINEAR_MEMORY_SIZE?
            encode_a32_b(0x8, 7, 43),  //  7: bhi    43                ; OOB or n > 4096 -> svc_memcpy
            0xe352_0000,               //  8: cmp    r2, #0            ; n == 0?
            0x1150_0001,               //  9: cmpne  r0, r1            ; or dst == src?
            0x012f_ff1e,               // 10: bxeq   lr                ; fast return dst
            0xe040_3001,               // 11: sub    r3, r0, r1        ; dst.wrapping_sub(src)
            0xe153_0002,               // 12: cmp    r3, r2            ; LO iff 0 < dst - src < n
            encode_a32_b(0x3, 13, 43), // 13: blo    43                ; backward overlap -> svc_memcpy
            0xe1a0_c000,               // 14: mov    r12, r0           ; save orig_dst in r12
            0xe180_3001,               // 15: orr    r3, r0, r1
            0xe313_0003,               // 16: tst    r3, #3            ; co-aligned to 4 bytes?
            encode_a32_b(0x1, 17, 37), // 17: bne    37                ; unaligned -> .Lbyte_loop
            0xe252_2008,               // 18: subs   r2, r2, #8
            encode_a32_b(0x3, 19, 26), // 19: blo    26                ; < 8 -> .Laligned_tail
            0xe491_3004,               // 20: ldr    r3, [r1], #4      ; .Lword8_loop BackwardLoop header
            0xe480_3004,               // 21: str    r3, [r0], #4
            0xe491_3004,               // 22: ldr    r3, [r1], #4
            0xe480_3004,               // 23: str    r3, [r0], #4
            0xe252_2008,               // 24: subs   r2, r2, #8
            encode_a32_b(0x2, 25, 20), // 25: bhs    20
            0xe312_0004,               // 26: tst    r2, #4            ; .Laligned_tail: bits[2:0] == rem
            0x1491_3004,               // 27: ldrne  r3, [r1], #4
            0x1480_3004,               // 28: strne  r3, [r0], #4
            0xe312_0002,               // 29: tst    r2, #2
            0x10d1_30b2,               // 30: ldrhne r3, [r1], #2
            0x10c0_30b2,               // 31: strhne r3, [r0], #2
            0xe312_0001,               // 32: tst    r2, #1
            0x14d1_3001,               // 33: ldrbne r3, [r1], #1
            0x14c0_3001,               // 34: strbne r3, [r0], #1
            0xe1a0_000c,               // 35: mov    r0, r12
            0xe12f_ff1e,               // 36: bx     lr
            0xe4d1_3001,               // 37: ldrb   r3, [r1], #1      ; .Lbyte_loop BackwardLoop header
            0xe252_2001,               // 38: subs   r2, r2, #1
            0xe4c0_3001,               // 39: strb   r3, [r0], #1
            encode_a32_b(0x1, 40, 37), // 40: bne    37
            0xe1a0_000c,               // 41: mov    r0, r12
            0xe12f_ff1e,               // 42: bx     lr
            encode_a32_svc(svc),       // 43: svc    #svc_memcpy       ; .Lsvc_fallback
            0xe12f_ff1e,               // 44: bx     lr
        ],
    )
}

/// Install a pure-ARMv4T/v5 guest routine for `draw_point(x: i16, y: i16, color: u16)`
/// that compiles into a single JIT block (~80 native words <= MAX_NATIVE_WORDS) with
/// zero SVC exits, zero high-register spills, and exact bounds / NULL-buffer checks.
fn install_native_draw_point_stub(mem: &mut Memory, mythroad: &Mythroad) -> MutPtr<u32> {
    // Inputs: r0 = x (i16), r1 = y (i16), r2 = native_color (u16), lr = return addr.
    // Clobbers: r0, r1, r3, CPSR NZCV (standard ATPCS caller-saved).
    //
    // Bounds-check invariant:
    //   `CMP r3, #0` always produces C=1 (no borrow for `r3 - 0`) and GT iff `r3 > 0`.
    //   `CMPGT rN, r3` runs iff `r3 > 0`, producing LO (C=0) iff `(rN as u32) < (r3 as u32)`
    //   i.e., `0 <= rN < r3`. When `r3 <= 0`, `CMPGT` is skipped so C stays 1 (LO=false).
    //   `MVNHS r0, #0` poisons `x = -1` whenever y is out of bounds, so the x check yields
    //   LO iff BOTH `0 <= y < screen_h` AND `0 <= x < screen_w`.
    write_arm_routine(
        mem,
        &[
            0xe1a0_0800, //  0: mov    r0, r0, lsl #16      ; sign-extend i16 x -> i32
            0xe1a0_0840, //  1: mov    r0, r0, asr #16
            0xe1a0_1801, //  2: mov    r1, r1, lsl #16      ; sign-extend i16 y -> i32
            0xe1a0_1841, //  3: mov    r1, r1, asr #16
            0xe59f_303c, //  4: ldr    r3, [pc, #60]        ; r3 = &mr_screen_h (word 21)
            0xe593_3000, //  5: ldr    r3, [r3]             ; r3 = screen_h
            0xe353_0000, //  6: cmp    r3, #0               ; C=1 always; GT iff screen_h > 0
            0xc151_0003, //  7: cmpgt  r1, r3               ; LO iff 0 <= y < screen_h
            0x23e0_0000, //  8: mvnhs  r0, #0               ; if y OOB: poison x = -1
            0xe59f_302c, //  9: ldr    r3, [pc, #44]        ; r3 = &mr_screen_w (word 22)
            0xe593_3000, // 10: ldr    r3, [r3]             ; r3 = screen_w
            0xe353_0000, // 11: cmp    r3, #0               ; C=1 always; GT iff screen_w > 0
            0xc150_0003, // 12: cmpgt  r0, r3               ; LO iff 0 <= x < screen_w && 0 <= y < screen_h
            0x3020_0391, // 13: mlalo  r0, r1, r3, r0       ; if in-bounds: r0 = y * screen_w + x
            0xe59f_301c, // 14: ldr    r3, [pc, #28]        ; r3 = &mr_screen_buf (word 23)
            0xe593_3000, // 15: ldr    r3, [r3]             ; r3 = screen_buf (preserves LO)
            0x23a0_3000, // 16: movhs  r3, #0               ; if OOB: force r3 = 0
            0xe353_0000, // 17: cmp    r3, #0               ; NE iff in-bounds && screen_buf != 0
            0x1083_0080, // 18: addne  r0, r3, r0, lsl #1   ; r0 = screen_buf + (y * screen_w + x) * 2
            0x11c0_20b0, // 19: strhne r2, [r0]             ; *(u16*)r0 = native_color
            0xe12f_ff1e, // 20: bx     lr                   ; return (ARM or Thumb interworking)
            mythroad.state.mr_screen_h.to_bits(),   // 21
            mythroad.state.mr_screen_w.to_bits(),   // 22
            mythroad.state.mr_screen_buf.to_bits(), // 23
        ],
    )
}

impl Syscall {
    pub const SVC_RETURN_TO_HOST: u32 = 0;
    const SVC_HOST_FUNCTIONS_BASE: u32 = Self::SVC_RETURN_TO_HOST + 1;

    pub fn new() -> Syscall {
        Syscall {
            host_functions: Vec::new(),
            host_function_names: Vec::new(),
            return_to_host_routine: None,
            function_table: None,
            mr_get_time_table_entry: None,
            mr_get_time_svc_stub: None,
            mr_get_time_native_stub: None,
            mr_time_ms_slot: None,
            svc_memcpy: 0,
            svc_memmove: 0,
            svc_memset: 0,
            svc_draw_point: 0,
            svc_draw_bitmap: 0,
            svc_draw_rect: 0,
            svc_plat_draw_char: 0,
            svc_get_time: 0,
            svc_strlen: 0,
            svc_strcmp: 0,
            svc_strncmp: 0,
            svc_strcpy: 0,
            svc_strncpy: 0,
            svc_memcmp: 0,
            svc_malloc: 0,
            svc_free: 0,
            svc_get_screen_info: 0,
            svc_get_char_bitmap: 0,
            svc_rand: 0,
            svc_div: 0,
            svc_mod: 0,
            svc_open: 0,
            svc_close: 0,
            svc_read: 0,
            svc_seek: 0,
            svc_info: 0,
            svc_get_len: 0,
            svc_find_start: 0,
            svc_find_get_next: 0,
            svc_find_stop: 0,
            svc_atoi: 0,
            svc_c2u: 0,
            svc_draw_text: 0,
        }
    }

    pub fn return_to_host_routine(&self) -> GuestFunction {
        self.return_to_host_routine.unwrap()
    }

    pub fn function_table_ptr(&self) -> MutPtr<u32> {
        self.function_table.expect("Function table not initialized")
    }

    pub fn set_native_get_time(&self, mem: &mut Memory, enabled: bool) {
        if let (Some(entry), Some(svc_stub), Some(native_stub)) = (
            self.mr_get_time_table_entry,
            self.mr_get_time_svc_stub,
            self.mr_get_time_native_stub,
        ) {
            let target = if enabled { native_stub } else { svc_stub };
            mem.write(entry, target.to_bits());
        }
    }

    #[inline(always)]
    pub fn sync_guest_time_slot(&self, mem: &mut Memory, time_ms: u32) {
        if let Some(slot) = self.mr_time_ms_slot {
            mem.write(slot, time_ms);
        }
    }

    pub fn setup_stubs(&mut self, mem: &mut Memory, mythroad: &Mythroad) {
        assert!(self.return_to_host_routine.is_none());
        self.return_to_host_routine = {
            let routine = [encode_a32_svc(Self::SVC_RETURN_TO_HOST), encode_a32_trap()];
            let ptr: MutPtr<u32> = mem.alloc(4 * 2).cast();
            mem.write(ptr + 0, routine[0]);
            mem.write(ptr + 1, routine[1]);
            let ptr = GuestFunction::from_addr_with_thumb_bit(ptr.to_bits());
            assert!(!ptr.is_thumb());
            Some(ptr)
        };
        let export_count = FUNCTION_TABLE.len() as u32;
        let func_count = FUNCTION_TABLE
            .iter()
            .filter(|export| matches!(export, Export::Func(_)))
            .count() as u32;
        let table_size = export_count * 4;
        let stub_size = func_count * 8;

        let table_base_ptr: MutPtr<u32> = mem.alloc(table_size + stub_size).cast();
        self.function_table = Some(table_base_ptr);
        let stub_base_ptr: MutPtr<u32> = table_base_ptr + export_count;

        let mut stub_index = 0u32;

        for (export_index, export) in FUNCTION_TABLE.iter().copied().enumerate() {
            let export_index = export_index as u32;
            let table_entry_ptr = table_base_ptr + export_index;

            match export {
                Export::Func(named) => {
                    let svc = self.host_functions.len() as u32 + Self::SVC_HOST_FUNCTIONS_BASE;
                    self.host_functions.push(named.func);
                    self.host_function_names.push(named.name);

                    match named.name {
                        "mr_memcpy" => self.svc_memcpy = svc,
                        "mr_memmove" => self.svc_memmove = svc,
                        "mr_memset" => self.svc_memset = svc,
                        "mr_get_time" => self.svc_get_time = svc,
                        "draw_point" => self.svc_draw_point = svc,
                        "draw_bitmap" => self.svc_draw_bitmap = svc,
                        "draw_rect" => self.svc_draw_rect = svc,
                        "mr_plat_draw_char" => self.svc_plat_draw_char = svc,
                        "mr_strlen" => self.svc_strlen = svc,
                        "mr_strcmp" => self.svc_strcmp = svc,
                        "mr_strncmp" => self.svc_strncmp = svc,
                        "mr_strcpy" => self.svc_strcpy = svc,
                        "mr_strncpy" => self.svc_strncpy = svc,
                        "mr_memcmp" => self.svc_memcmp = svc,
                        "mr_malloc" => self.svc_malloc = svc,
                        "mr_free" => self.svc_free = svc,
                        "mr_get_screen_info" => self.svc_get_screen_info = svc,
                        "mr_get_char_bitmap" => self.svc_get_char_bitmap = svc,
                        "mr_rand" => self.svc_rand = svc,
                        "mr_div" => self.svc_div = svc,
                        "mr_mod" => self.svc_mod = svc,
                        "mr_open" => self.svc_open = svc,
                        "mr_close" => self.svc_close = svc,
                        "mr_read" => self.svc_read = svc,
                        "mr_seek" => self.svc_seek = svc,
                        "mr_info" => self.svc_info = svc,
                        "mr_get_len" => self.svc_get_len = svc,
                        "mr_find_start" => self.svc_find_start = svc,
                        "mr_find_get_next" => self.svc_find_get_next = svc,
                        "mr_find_stop" => self.svc_find_stop = svc,
                        "mr_atoi" => self.svc_atoi = svc,
                        "mr_c2u" => self.svc_c2u = svc,
                        "draw_text" => self.svc_draw_text = svc,
                        _ => {}
                    }

                    let stub_ptr = stub_base_ptr + stub_index * 2;
                    mem.write(stub_ptr, encode_a32_svc(svc));
                    mem.write(stub_ptr + 1, encode_a32_ret());

                    match named.name {
                        "draw_point" => {
                            // Point MR_C_FUNCTION_TABLE's draw_point slot at the JIT-compilable
                            // native ARM routine while keeping `svc_draw_point` intact for direct SVCs.
                            let native_ptr = install_native_draw_point_stub(mem, mythroad);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_sprintf" => {
                            let native_ptr = install_native_sprintf_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_printf" => {
                            #[cfg(target_os = "vita")]
                            let native_ptr = install_native_printf_noop_stub(mem);
                            #[cfg(not(target_os = "vita"))]
                            let native_ptr = install_native_sprintf_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_strlen" => {
                            let native_ptr = install_native_strlen_stub(mem);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_strcmp" => {
                            let native_ptr = install_native_strcmp_stub(mem);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_strncmp" => {
                            let native_ptr = install_native_strncmp_stub(mem);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_memcmp" => {
                            let native_ptr = install_native_memcmp_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_strcpy" => {
                            let native_ptr = install_native_strcpy_stub(mem);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_strncpy" => {
                            let native_ptr = install_native_strncpy_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_memset" => {
                            let native_ptr = install_native_memset_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_memcpy" => {
                            let native_ptr = install_native_memcpy_stub(mem, svc);
                            mem.write(table_entry_ptr, native_ptr.to_bits());
                        }
                        "mr_get_time" => {
                            let (native_ptr, time_slot) = install_native_get_time_stub(mem);
                            self.mr_get_time_table_entry = Some(table_entry_ptr);
                            self.mr_get_time_svc_stub = Some(stub_ptr);
                            self.mr_get_time_native_stub = Some(native_ptr);
                            self.mr_time_ms_slot = Some(time_slot);
                            mem.write(table_entry_ptr, stub_ptr.to_bits());
                        }
                        _ => {
                            mem.write(table_entry_ptr, stub_ptr.to_bits());
                        }
                    }

                    stub_index += 1;
                }

                Export::Data(resolve) => mem.write(table_entry_ptr, resolve(mythroad)),
            }
        }
    }

    /// Human-readable Mythroad export name for a given SVC number.
    pub fn svc_name(&self, svc: u32) -> &'static str {
        match svc {
            Self::SVC_RETURN_TO_HOST => "return_to_host",
            Self::SVC_HOST_FUNCTIONS_BASE.. => {
                let idx = (svc - Self::SVC_HOST_FUNCTIONS_BASE) as usize;
                self.host_function_names.get(idx).copied().unwrap_or("unknown")
            }
        }
    }

    /// Return a host function that can be called to handle an SVC instruction
    /// encountered during CPU emulation.
    pub fn get_svc_handler(&mut self, _mem: &mut Memory, _svc_pc: u32, svc: u32) -> Option<HostFunction> {
        match svc {
            Self::SVC_RETURN_TO_HOST => None,
            Self::SVC_HOST_FUNCTIONS_BASE.. => {
                let idx = (svc - Self::SVC_HOST_FUNCTIONS_BASE) as usize;
                self.host_functions.get(idx).copied()
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn tests_write_arm(mem: &mut Memory, routine: &[u32]) -> u32 {
    write_arm_routine(mem, routine).to_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_table_indices_match() {
        assert!(matches!(FUNCTION_TABLE[3], Export::Func(_)));
        assert!(matches!(FUNCTION_TABLE[4], Export::Func(_)));
        assert!(matches!(FUNCTION_TABLE[14], Export::Func(_)));
        assert!(matches!(FUNCTION_TABLE[33], Export::Func(_)));
        assert!(matches!(FUNCTION_TABLE[119], Export::Func(_)));
    }
}
