//! Internally generated ALU-only probe inputs and an independent interpreter oracle.
//! This module does not allocate executable memory or execute native instructions.
use arm32_cpu::{reg, Cpu as ArmCpu, Memory as ArmMemory, Mode};

pub const FLAGS_MASK: u32 = 0xf800_0000; // NZCVQ, never host control/state bits
pub const CODE_BASE: u32 = 0x1000;
pub const MAX_WORDS: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeContext {
    pub regs: [u32; 16],
    pub cpsr: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(ProbeContext, regs) == 0);
    assert!(std::mem::offset_of!(ProbeContext, cpsr) == 64);
    assert!(std::mem::size_of::<ProbeContext>() == 68);
};

#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    /// Only guest ALU words, NOT the native BX LR trailer.
    pub words: Vec<u32>,
    pub initial: ProbeContext,
}

/// Exact canonical ARM data-processing allowlist. The trusted emitter alone
/// appends unconditional BX LR; that instruction is deliberately rejected here.
pub fn allowed_word(word: u32) -> bool {
    if word >> 28 == 15 || word & 0x0c00_0000 != 0 { return false; }
    let immediate = word & (1 << 25) != 0;
    let opcode = (word >> 21) & 15;
    let rn = (word >> 16) & 15;
    let rd = (word >> 12) & 15;
    let test = (8..=11).contains(&opcode);
    let mov = opcode == 13 || opcode == 15;
    if test && (word & (1 << 20) == 0 || rd != 0) { return false; }
    if mov && rn != 0 { return false; }
    if !mov && rn > 9 { return false; }
    if !test && rd > 9 { return false; }
    if !immediate {
        if word & 0x90 == 0x90 { return false; }
        if word & 15 > 9 { return false; }
        if word & 0x10 != 0 && (word >> 8) & 15 > 9 { return false; }
    }
    true
}

pub fn rejection_words() -> Vec<u32> {
    let mut words = vec![
        0xe000_0291, 0xe100_1092, 0xe1d0_10b0, 0xe1c0_10b0,
        0xe120_0070, 0xe1a1_0002, 0xe151_1002, 0xe10f_0000,
        0xe129_f000, 0xe328_f001, 0xe12f_ff10, 0xe12f_ff30,
        0xe16f_0f11, 0xe100_0050, 0xe160_0182, 0xe590_1000,
        0xe580_1000, 0xe890_0003, 0xe880_0003, 0xea00_0000,
        0xef00_0001, 0xf280_0001, 0xe12f_ff1e,
    ];
    for reg in 10..16 {
        words.extend([
            0xe080_0001 | reg << 12, 0xe080_0001 | reg << 16,
            0xe1a0_0000 | reg, 0xe1a0_0011 | reg << 8,
        ]);
    }
    words
}

fn initial(flags: u32) -> ProbeContext {
    let mut regs = [0; 16];
    for (i, value) in regs.iter_mut().enumerate() {
        *value = 0x91a2_b3c4u32.rotate_left(i as u32 * 3) ^ (i as u32 * 0x0101_0101);
    }
    // Guest SP/LR are deliberately meaningless addresses: native must not load them.
    regs[13] = 0xd13d_0003;
    regs[14] = 0xe14e_0001;
    regs[15] = CODE_BASE;
    // GE and IRQ/FIQ-mask bits are opaque guest canaries, never written to host CPSR.
    ProbeContext { regs, cpsr: (flags & FLAGS_MASK) | 0x0005_00d0 }
}

fn word(cond: u32, op: u32, s: bool, rn: u32, rd: u32, operand: u32, imm: bool) -> u32 {
    let test = (8..=11).contains(&op);
    let mov = op == 13 || op == 15;
    (cond << 28) | ((imm as u32) << 25) | (op << 21)
        | (((s || test) as u32) << 20)
        | ((if mov { 0 } else { rn }) << 16)
        | ((if test { 0 } else { rd }) << 12) | operand
}

fn add(out: &mut Vec<Case>, name: String, words: Vec<u32>, initial: ProbeContext) {
    assert!(!words.is_empty() && words.len() <= MAX_WORDS);
    assert!(words.iter().copied().all(allowed_word), "bad generated case: {name}");
    out.push(Case { name, words, initial });
}

/// A fixed-order, bounded suite; no clock, entropy, files, or MRP input.
/// Orthogonal exhaustive dimensions avoid an impractical full Cartesian product.
pub fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    // Every executable condition x every NZCV x both Q values, both S settings.
    for cond in 0..15 {
        for nzcv in 0..16 {
            for q in 0..2 {
                for s in [false, true] {
                    let mut ctx = initial((nzcv << 28) | (q << 27));
                    ctx.regs[1] = 0xffff_ffff;
                    add(&mut out, format!("cond/{cond:x}/{nzcv:x}/{q}/{}", s as u8),
                        vec![word(cond, 5, s, 1, 2, 1, true)], ctx);
                }
            }
        }
    }
    let edge = [0, 1, 2, 0x7fff_fffe, 0x7fff_ffff, 0x8000_0000,
        0x8000_0001, 0xffff_fffe, 0xffff_ffff, 0xaaaa_5555];
    let counts = [0, 1, 2, 15, 16, 31, 32, 33, 63, 64, 65, 127, 128, 255,
        0x100, 0xffff_ff20];
    for op in 0..16 {
        for s in [false, true] {
            if (8..=11).contains(&op) && !s { continue; }
            // All 5-bit immediate shift encodings, including LSR/ASR #32 and RRX.
            for shift in 0..4 {
                for amount in 0..32 {
                    let idx = (op * 13 + shift * 7 + amount) as usize;
                    let mut ctx = initial(((idx as u32) & 31) << 27);
                    ctx.regs[1] = edge[idx % edge.len()];
                    ctx.regs[3] = edge[(idx / 3 + 4) % edge.len()];
                    add(&mut out, format!("shift-imm/{op:x}/{}/{shift}/{amount}", s as u8),
                        vec![word(14, op, s, 1, 2, 3 | shift << 5 | amount << 7, false)], ctx);
                }
                // Register shifts consume low eight bits, not the full register.
                for (i, count) in counts.iter().copied().enumerate() {
                    let mut ctx = initial((((op as usize + i) & 31) as u32) << 27);
                    ctx.regs[1] = edge[(i + 3) % edge.len()];
                    ctx.regs[3] = edge[i % edge.len()];
                    ctx.regs[4] = count;
                    add(&mut out, format!("shift-reg/{op:x}/{}/{shift}/{count:08x}", s as u8),
                        vec![word(14, op, s, 1, 2, 3 | 0x10 | shift << 5 | 4 << 8, false)], ctx);
                }
            }
            // Every immediate rotate with zero/nonzero data; carry 0 and 1 are
            // explicitly covered by extra logical flag checkpoints below.
            for rotate in 0..16 {
                for imm in [0, 0x81] {
                    let mut ctx = initial(((rotate + op) & 31) << 27);
                    ctx.regs[1] = edge[(rotate as usize) % edge.len()];
                    add(&mut out, format!("imm/{op:x}/{}/{rotate}/{imm:02x}", s as u8),
                        vec![word(14, op, s, 1, 2, rotate << 8 | imm, true)], ctx);
                }
            }
            // All set partitions of four operand roles cover pair/triple/all
            // aliasing. Rotating physical registers also exercises r0 and r9.
            for (i, [rn, rd, rm, rs]) in alias_partitions().into_iter().enumerate() {
                let map = |r: u32| (r + (op as usize + i) as u32) % 10;
                let (rn, rd, rm, rs) = (map(rn), map(rd), map(rm), map(rs));
                let mut ctx = initial(((i as u32) & 31) << 27);
                ctx.regs[rs as usize] = [0, 1, 31, 32, 33][i % 5];
                add(&mut out, format!("alias/{op:x}/{}/{i}", s as u8),
                    vec![word(14, op, s, rn, rd, rm | 0x10 | 3 << 5 | rs << 8, false)], ctx);
            }
        }
    }
    // Carry/borrow/overflow arithmetic: ordered Cartesian edge operands, both C.
    for op in [2, 3, 4, 5, 6, 7, 10, 11] {
        for (a, lhs) in edge.iter().copied().enumerate() {
            for (b, rhs) in edge.iter().copied().enumerate() {
                for c in 0..2 {
                    let mut ctx = initial(0x9800_0000 | c << 29);
                    ctx.regs[1] = lhs;
                    ctx.regs[3] = rhs;
                    add(&mut out, format!("arith/{op:x}/{a}/{b}/{c}"),
                        vec![word(14, op, true, 1, 2, 3, false)], ctx);
                }
            }
        }
    }
    // Immediate logical carry/V preservation: every rotate, both input carries.
    for op in [0, 1, 8, 9, 12, 13, 14, 15] {
        for rotate in 0..16 {
            for c in 0..2 {
                let ctx = initial(0x1800_0000 | c << 29);
                add(&mut out, format!("logical-carry/{op:x}/{rotate}/{c}"),
                    vec![word(14, op, true, 1, 2, rotate << 8 | 0x81, true)], ctx);
            }
        }
    }
    // Cross carry-in with both signs and every shift encoding/boundary. MOVS
    // isolates shifter carry from arithmetic carry; V/Q must remain set.
    for shift in 0..4 {
        for c in 0..2 {
            for (sign, value) in [0x7fff_fffe, 0x8000_0001].into_iter().enumerate() {
                let mut ctx = initial(0x1800_0000 | c << 29);
                ctx.regs[3] = value;
                for amount in 0..32 {
                    add(&mut out, format!("shift-carry-imm/{shift}/{c}/{sign}/{amount}"),
                        vec![word(14, 13, true, 0, 2, 3 | shift << 5 | amount << 7, false)], ctx);
                }
                for count in counts {
                    let mut ctx = ctx;
                    ctx.regs[4] = count;
                    add(&mut out, format!("shift-carry-reg/{shift}/{c}/{sign}/{count:08x}"),
                        vec![word(14, 13, true, 0, 2, 3 | 0x10 | shift << 5 | 4 << 8, false)], ctx);
                }
            }
        }
    }
    // Carry propagation and condition evaluation must use the preceding word's flags.
    for nzcv in 0..16 {
        let mut ctx = initial(nzcv << 28 | 1 << 27);
        ctx.regs[0] = 0xffff_ffff;
        ctx.regs[1] = 0;
        add(&mut out, format!("chain/{nzcv}"), vec![
            0xe290_0001, // ADDS r0,r0,#1 => Z=C=1
            0x02a1_1000, // ADCEQ r1,r1,#0 => 1, preserve flags
            0x1281_1008, // ADDNE must not execute
            0xe251_1001, // SUBS r1,r1,#1 => 0, Z=C=1
            0xe2d1_2000, // SBCS r2,r1,#0 => 0
            0xe1b0_3062, // MOVS r3,r2,RRX => 0x80000000, C=0
        ], ctx);
    }
    for length in [1, 2, 3, 31, 32, 63, 64] {
        let mut ctx = initial(0xf800_0000);
        ctx.regs[9] = 0;
        add(&mut out, format!("return-length/{length}"), vec![0xe289_9001; length], ctx);
    }
    out
}

fn alias_partitions() -> Vec<[u32; 4]> {
    let mut out = Vec::new();
    for b in 0..=1 {
        for c in 0..=b + 1 {
            for d in 0..=b.max(c) + 1 {
                out.push([0, b, c, d]);
            }
        }
    }
    out
}

struct CodeMemory<'a> {
    words: &'a [u32],
    base: u32,
    fault: Option<String>,
    reads: usize,
}
impl CodeMemory<'_> {
    fn unexpected(&mut self, what: &str, addr: u32) {
        if self.fault.is_none() { self.fault = Some(format!("unexpected {what} at {addr:#x}")); }
    }
}
impl ArmMemory for CodeMemory<'_> {
    fn r32(&mut self, addr: u32) -> u32 {
        if addr == self.base.wrapping_add(self.reads as u32 * 4) && self.reads < self.words.len() {
            let word = self.words[self.reads];
            self.reads += 1;
            word
        } else { self.unexpected("r32", addr); 0 }
    }
    fn r8(&mut self, addr: u32) -> u8 { self.unexpected("r8", addr); 0 }
    fn r16(&mut self, addr: u32) -> u16 { self.unexpected("r16", addr); 0 }
    fn w8(&mut self, addr: u32, _: u8) { self.unexpected("w8", addr); }
    fn w16(&mut self, addr: u32, _: u16) { self.unexpected("w16", addr); }
    fn w32(&mut self, addr: u32, _: u32) { self.unexpected("w32", addr); }
}

/// Execute exactly the guest words, excluding the native return trailer.
/// Native caller must separately advance context.regs[15] by 4 * words.len().
pub fn expected(case: &Case) -> Result<ProbeContext, String> {
    if case.words.is_empty() || case.words.len() > MAX_WORDS {
        return Err("invalid instruction count".into());
    }
    if !case.words.iter().copied().all(allowed_word) { return Err("outside ALU allowlist".into()); }
    // ARM User mode only; reject Thumb, Jazelle, and both IT-state fields.
    if case.initial.cpsr & (0x1f | 0x20 | 0x0100_0000 | 0x0600_fc00) != 0x10 {
        return Err("oracle requires ARM User state without IT/J".into());
    }
    let pc = case.initial.regs[15];
    if pc & 3 != 0 || pc.checked_add(case.words.len() as u32 * 4).is_none() {
        return Err("invalid code address".into());
    }
    let mut cpu = ArmCpu::new();
    cpu.reg_set(Mode::User, reg::CPSR, case.initial.cpsr);
    for i in 0..16 { cpu.reg_set(Mode::User, i as u8, case.initial.regs[i]); }
    let mut mem = CodeMemory { words: &case.words, base: pc, fault: None, reads: 0 };
    for i in 0..case.words.len() {
        if !cpu.step(&mut mem) { return Err(format!("undefined instruction at index {i}")); }
        if let Some(error) = mem.fault.as_ref() { return Err(error.clone()); }
        if cpu.pending_svc() || cpu.mode() != Mode::User || cpu.thumb_mode() {
            return Err(format!("unexpected control-state transition at index {i}"));
        }
        if cpu.reg_get(Mode::User, reg::PC) != pc + (i as u32 + 1) * 4 {
            return Err(format!("unexpected PC at index {i}"));
        }
    }
    let mut result = case.initial;
    for i in 0..16 { result.regs[i] = cpu.reg_get(Mode::User, i as u8); }
    result.cpsr = cpu.reg_get(Mode::User, reg::CPSR);
    if result.regs[10..15] != case.initial.regs[10..15]
        || (result.cpsr ^ case.initial.cpsr) & !FLAGS_MASK != 0
        || (result.cpsr ^ case.initial.cpsr) & (1 << 27) != 0 {
        return Err("oracle violated restricted-state invariants".into());
    }
    Ok(result)
}

/// Stable FNV-1a over explicit little-endian fields, never struct padding.
pub fn fingerprint(ctx: &ProbeContext) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for value in ctx.regs.iter().chain(std::iter::once(&ctx.cpsr)) {
        for byte in value.to_le_bytes() { hash = (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3); }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_suite_is_bounded_deterministic_and_oracle_safe() {
        let suite = cases();
        assert_eq!(suite.len(), 10299);
        let again = cases();
        let mut names = std::collections::HashSet::new();
        for (case, copy) in suite.iter().zip(&again) {
            assert!(names.insert(&case.name), "duplicate {}", case.name);
            assert_eq!(case.words, copy.words);
            assert_eq!(case.initial, copy.initial);
            let result = expected(case).unwrap_or_else(|error| panic!("{}: {error}", case.name));
            assert_eq!(result.regs[15], CODE_BASE + case.words.len() as u32 * 4);
            assert_eq!(fingerprint(&result), fingerprint(&expected(copy).unwrap()));
        }
        assert_eq!(alias_partitions().len(), 15);
    }

    #[test]
    fn rejects_special_encodings_and_registers() {
        for word in rejection_words() { assert!(!allowed_word(word), "{word:08x}"); }
        for cond in 0..15 {
            for word in rejection_words() {
                // Keep cond=15 as its own negative; changing it can make a valid ADD.
                if word >> 28 != 15 {
                    assert!(!allowed_word(word & 0x0fff_ffff | cond << 28), "{word:08x}");
                }
            }
        }
    }

    #[test]
    fn all_conditions_match_independent_truth_table() {
        for nzcv in 0..16 {
            let n = nzcv & 8 != 0;
            let z = nzcv & 4 != 0;
            let c = nzcv & 2 != 0;
            let v = nzcv & 1 != 0;
            let passed = [z, !z, c, !c, n, !n, v, !v, c && !z, !c || z,
                n == v, n != v, !z && n == v, z || n != v, true];
            for cond in 0..15 {
                let ctx = initial(nzcv << 28);
                let case = Case { name: "condition-truth".into(), initial: ctx,
                    words: vec![word(cond, 13, false, 0, 2, 42, true)] };
                let result = expected(&case).unwrap();
                assert_eq!(result.regs[2], if passed[cond as usize] { 42 } else { ctx.regs[2] });
                assert_eq!(result.cpsr, ctx.cpsr);
            }
        }
    }

    #[test]
    fn architectural_checkpoints_do_not_depend_on_interpreter_predictions() {
        let mut ctx = initial(1 << 27);
        ctx.regs[1] = 0x7fff_ffff;
        let case = Case { name: "signed-overflow".into(), words: vec![0xe291_2001], initial: ctx };
        let actual = expected(&case).unwrap();
        assert_eq!(actual.regs[2], 0x8000_0000);
        assert_eq!(actual.cpsr & FLAGS_MASK, 0x9800_0000);
        let chain = cases().into_iter().find(|c| c.name == "chain/0").unwrap();
        let result = expected(&chain).unwrap();
        assert_eq!(&result.regs[..4], &[0, 0, 0, 0x8000_0000]);
        assert_eq!(result.cpsr & FLAGS_MASK, 0x8800_0000);
        for c in cases().into_iter().filter(|c| c.name.starts_with("return-length/")) {
            let result = expected(&c).unwrap();
            assert_eq!(result.regs[9], c.words.len() as u32);
            assert_eq!(result.cpsr, c.initial.cpsr);
        }
    }
}
