use log::*;

use crate::util::arm::*;
use crate::util::bit::{combine64, split64, BitUtilExt};

use crate::exception::Exception;
use crate::mode::Mode;
use crate::reg::{self, cpsr, Reg};
use crate::{Cpu, Memory};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Instruction {
    BranchEx, // Branch and exchange, optionally with link
    Branch,
    Clz,
    DataProc0,
    DataProc1,
    DataProc2,
    PsrImm,
    PsrReg,
    Multiply,
    MulLong,
    Smulxy, // ARMv5TE signed halfword multiply
    Smlaxy, // ARMv5TE signed halfword multiply-accumulate
    SingleXferI, // Single data transfer, immediate offset
    SingleXferR, // Single data transfer, register offset
    HwSgnXferR,  // Halfword, signed and doubleword, register offset
    HwSgnXferI,  // Halfword, signed and doubleword, immediate offset
    BlockXfer,
    Swap,
    SoftwareInt,
    CoprocReg,
    Undefined,
}

const INST_MATCH_ORDER: [Instruction; 21] = [
    Instruction::Branch,
    Instruction::BranchEx,
    Instruction::Clz,
    Instruction::Swap,
    Instruction::PsrImm,
    Instruction::PsrReg,
    // ARMv5TE halfword multiplies share the data-processing encoding space:
    // bits[27:20]=0001_0110 with bit4=0 and bit7=1 is SMULxy, not an ADC-S
    // form (that combination is not encodable for data processing on v5TE).
    // They must therefore be tested before the generic DataProc entries.
    Instruction::Smlaxy,
    Instruction::Smulxy,
    Instruction::DataProc0,
    Instruction::DataProc1,
    Instruction::DataProc2,
    Instruction::Multiply,
    Instruction::MulLong,
    Instruction::SingleXferI,
    Instruction::SingleXferR,
    Instruction::HwSgnXferR,
    Instruction::HwSgnXferI,
    Instruction::BlockXfer,
    Instruction::SoftwareInt,
    Instruction::CoprocReg,
    Instruction::Undefined,
];

impl Instruction {
    #[inline]
    #[rustfmt::skip]
    const fn pattern(self) -> (u32, u32) {
        use self::Instruction::*;
        match self {
            BranchEx    => (0x0fff_ffd0, 0x012f_ff10),
            Branch      => (0x0e00_0000, 0x0a00_0000),
            Clz         => (0x0fff_0ff0, 0x016f_0f10),
            DataProc0   => (0x0e00_0010, 0x0000_0000),
            DataProc1   => (0x0e00_0090, 0x0000_0010),
            DataProc2   => (0x0e00_0000, 0x0200_0000),
            PsrImm      => (0x0fb0_0000, 0x0320_0000),
            PsrReg      => (0x0f90_0ff0, 0x0100_0000),
            Multiply    => (0x0fc0_00f0, 0x0000_0090),
            MulLong     => (0x0f80_00f0, 0x0080_0090),
            // bits[27:20] = 0b0001_000x_xxxx: accumulate form, Rn holds the addend.
            Smlaxy      => (0x0ff0_0090, 0x0100_0080),
            // bits[27:20] = 0b0001_0110, bits[15:12] must be zero in this encoding.
            Smulxy      => (0x0ff0_f090, 0x0160_0080),
            SingleXferI => (0x0e00_0000, 0x0400_0000),
            SingleXferR => (0x0e00_0010, 0x0600_0000),
            HwSgnXferR  => (0x0e40_0f90, 0x0000_0090),
            HwSgnXferI  => (0x0e40_0090, 0x0040_0090),
            BlockXfer   => (0x0e00_0000, 0x0800_0000),
            Swap        => (0x0fb0_0ff0, 0x0100_0090),
            SoftwareInt => (0x0f00_0000, 0x0f00_0000),
            CoprocReg   => (0x0f00_0010, 0x0e00_0010),
            Undefined   => (0x0000_0000, 0x0000_0000),
        }
    }

    // Keep the original ordered scan as both the ambiguous-bucket fallback
    // and the independently selectable reference classifier.
    #[inline]
    fn decode_reference(inst: u32) -> Instruction {
        for typ in INST_MATCH_ORDER.iter() {
            let (mask, test) = typ.pattern();
            if inst.mask_match(mask, test) {
                return *typ;
            }
        }
        Instruction::Undefined
    }

    #[cfg(any(test, not(feature = "arm-decode-reference")))]
    const fn build_decode_table() -> [Option<Instruction>; 4096] {
        let mut table = [None; 4096];
        let mut index = 0;
        while index < table.len() {
            let inst = (((index as u32) & 0xff0) << 16) | (((index as u32) & 0xf) << 4);
            let mut candidate = 0;
            while candidate < INST_MATCH_ORDER.len() {
                let typ = INST_MATCH_ORDER[candidate];
                let (mask, test) = typ.pattern();
                if inst & (mask & DECODE_INDEX_MASK) == test & DECODE_INDEX_MASK {
                    // The first compatible rule wins throughout this bucket
                    // only if it tests no omitted bits. Otherwise retain the
                    // original scan, including all ordered overlaps.
                    if mask & !DECODE_INDEX_MASK == 0 {
                        table[index] = Some(typ);
                    }
                    break;
                }
                candidate += 1;
            }
            index += 1;
        }
        table
    }

    #[cfg(any(test, not(feature = "arm-decode-reference")))]
    #[inline]
    fn decode_table(inst: u32) -> Instruction {
        let index = ((inst >> 16) & 0xff0) | ((inst >> 4) & 0xf);
        match INST_DECODE_TABLE[index as usize] {
            Some(typ) => typ,
            None => Self::decode_reference(inst),
        }
    }

    #[inline]
    fn decode(inst: u32) -> Instruction {
        #[cfg(feature = "arm-decode-reference")]
        {
            Self::decode_reference(inst)
        }
        #[cfg(not(feature = "arm-decode-reference"))]
        {
            Self::decode_table(inst)
        }
    }
}

// bits[27:20] and bits[7:4]; condition bits never participate in classification.
#[cfg(any(test, not(feature = "arm-decode-reference")))]
const DECODE_INDEX_MASK: u32 = 0x0ff0_00f0;

// Option uses an unused Instruction discriminant: 4096 bytes, no transmute.
// The current canonical patterns produce 4028 direct and 68 fallback buckets.
#[cfg(any(test, not(feature = "arm-decode-reference")))]
const INST_DECODE_TABLE: [Option<Instruction>; 4096] = Instruction::build_decode_table();

impl Cpu {
    /// Executes one instruction and returns whether the CPU should continue
    /// executing.
    #[inline]
    pub(crate) fn execute_arm(&mut self, mmu: &mut impl Memory) -> bool {
        self.execute_arm_with_decoder(mmu, Instruction::decode)
    }

    // Function items monomorphize this helper: no function pointer or runtime
    // switch is added. Differential tests share the unchanged execution body.
    #[inline]
    fn execute_arm_with_decoder(
        &mut self,
        mmu: &mut impl Memory,
        decode: impl FnOnce(u32) -> Instruction,
    ) -> bool {
        let pc = self.reg[reg::PC];
        let inst = mmu.r32(pc);
        let inst_type = decode(inst);
        if self.sample_classes {
            self.class_counts_arm[inst_type as usize] += 1;
        }

        let cond = inst.extract(28, 4);
        let cpsr = self.reg[reg::CPSR];

        #[cfg(not(feature = "advanced_disasm"))]
        {
            let cflags = cpsr.extract(28, 4);
            trace!(
                "ARM: pc: {:#010x}, inst: {:#010x}, cond: {:#03x}, cflags: {:04b}",
                pc,
                inst,
                cond,
                cflags
            );
            trace!("Instruction: {:?}", inst_type);
        }
        #[cfg(feature = "advanced_disasm")]
        {
            if log_enabled!(log::Level::Trace) {
                let cs = self.cs.as_mut().unwrap();
                cs.set_mode(capstone::Mode::Arm).unwrap();
                if let Ok(inst) = cs.disasm_count(&inst.to_le_bytes(), pc as u64, 1) {
                    let s = format!("{}", inst);
                    trace!("{}", s.trim());
                } else {
                    trace!("failed to disasm instruction");
                }
            }
        }

        self.reg[reg::PC] = self.reg[reg::PC].wrapping_add(4);

        if !cond_met(cond, cpsr) {
            trace!("cond not met");
            return true;
        }

        // cond=1111 is reserved, not an unconditional form of these encodings.
        // cond_met() treats it as "always", so reject it here and let step()
        // raise the Undefined exception exactly once.
        if cond == 0xf && matches!(inst_type, Smulxy | Smlaxy) {
            return false;
        }

        use self::Instruction::*;
        match inst_type {
            BranchEx => {
                let rn = inst.extract(0, 4) as Reg;
                let link = inst.get_bit(5);
                if link == 1 && rn == reg::PC {
                    return false;
                }
                let new_pc = self.reg[rn].wrapping_add(((rn == reg::PC) as u32) * 4);
                if link == 1 {
                    self.reg[reg::LR] = pc.wrapping_add(4);
                }
                let new_t = new_pc.get_bit(0);
                let mask = if new_t == 0 { !3u32 } else { !1u32 };
                self.reg[reg::PC] = new_pc & mask;
                self.reg[reg::CPSR] = cpsr.set_bit(cpsr::T, 1, new_t);
            }
            Branch => {
                let offset = inst.extract(0, 24);
                // Shift up to sign extend
                // shift right by 6 (instead of 8) to multiply by 4
                let s_offset = ((offset << 8) as i32 >> 6) as u32;

                if cond == 0b1111 {
                    // blx
                    let h = inst.get_bit(24);

                    let s_offset = s_offset | (h << 1);

                    self.reg[reg::PC] = pc.wrapping_add(s_offset).wrapping_add(8);
                    self.reg[reg::LR] = pc.wrapping_add(4);
                    self.reg[reg::CPSR] |= 1 << cpsr::T;
                } else {
                    let l = inst.get_bit(24);

                    self.reg[reg::PC] = pc.wrapping_add(s_offset).wrapping_add(8);
                    if l != 0 {
                        self.reg[reg::LR] = pc.wrapping_add(4);
                    }
                }
            }
            Clz => {
                let rm = inst.extract(0, 4) as Reg;
                let rd = inst.extract(12, 4) as Reg;

                if rm == reg::PC || rd == reg::PC {
                    return false;
                }

                self.reg[rd] = self.reg[rm].leading_zeros();
            }
            DataProc0 | DataProc1 | DataProc2 => {
                let i = inst.get_bit(25);
                let s = inst.get_bit(20);
                let r = inst.get_bit(4);

                let c = cpsr.get_bit(cpsr::C);
                let v = cpsr.get_bit(cpsr::V);

                let opcode = inst.extract(21, 4);

                let rn = inst.extract(16, 4) as Reg;
                let rd = inst.extract(12, 4) as Reg;

                // Three modes:
                let (valm, shift_carry) = if inst_type == DataProc0 || inst_type == DataProc1 {
                    debug_assert!((r == 1) == (inst_type == DataProc1));
                    let rm = inst.extract(0, 4) as Reg;
                    let shift_type = inst.extract(5, 2);

                    let shift = if inst_type == DataProc0 {
                        inst.extract(7, 5)
                    } else {
                        let rs = inst.extract(8, 4) as Reg;
                        debug_assert!(rs <= 14u8);

                        self.reg[rs] & 0xffu32
                    };

                    let valm = self.reg[rm].wrapping_add(((rm == reg::PC) as u32) * (4 + 4 * r));

                    if r == 0 && shift == 0 {
                        arg_shift0(valm, shift_type, c)
                    } else if shift != 0 {
                        arg_shift(valm, shift, shift_type)
                    } else {
                        // [Rs] == 0, so we do nothing
                        (valm, c)
                    }
                } else {
                    let shift = inst.extract(8, 4) * 2;
                    let imm = inst.extract(0, 8);
                    if shift == 0 {
                        (imm, c)
                    } else {
                        imm.shift_ror(shift)
                    }
                };

                let valn = self.reg[rn].wrapping_add(if rn == reg::PC {
                    4 + 4 * (i == 0 && r == 1) as u32
                } else {
                    0
                });

                // execute the instruction now
                let (res, new_v, new_c) = match opcode {
                    0x0 /* AND */ |
                    0x8 /* TST */ => (valn & valm, v, shift_carry),
                    0x1 /* EOR */ |
                    0x9 /* TEQ */ => (valn ^ valm, v, shift_carry),
                    0x2 /* SUB */ |
                    0xA /* CMP */ => valn.sub_flags(valm, 0),
                    0x3 /* RSB */ => valm.sub_flags(valn, 0),
                    0x4 /* ADD */ |
                    0xB /* CMN */ => valn.add_flags(valm, 0),
                    0x5 /* ADC */ => valn.add_flags(valm, c),
                    0x6 /* SBC */ => valn.sub_flags(valm, 1-c),
                    0x7 /* RSC */ => valm.sub_flags(valn, 1-c),
                    0xC /* ORR */ => (valn | valm, v, shift_carry),
                    0xD /* MOV */ => (valm, v, shift_carry),
                    0xE /* BIC */ => (valn & !valm, v, shift_carry),
                    0xF /* MVN */ => (!valm, v, shift_carry),
                    _ => unreachable!(),
                };

                if s == 1 {
                    if rd != reg::PC {
                        let new_z = (res == 0) as u32;
                        let new_n = res.is_neg() as u32;
                        let new_flags = build_flags(new_v, new_c, new_z, new_n);
                        self.reg[reg::CPSR] = self.reg[reg::CPSR].set_bit(28, 4, new_flags);
                    } else {
                        let spsr = self.reg[reg::SPSR];
                        self.reg.set(0, reg::CPSR, spsr);
                    }
                }

                match opcode {
                    0x8 | 0x9 | 0xA | 0xB => (), // no writeback
                    _ => {
                        if rd == reg::PC {
                            if s == 1 {
                                let new_t = self.reg[reg::CPSR].get_bit(cpsr::T);
                                self.reg[reg::PC] = res & if new_t == 0 { !3u32 } else { !1u32 };
                            } else {
                                // ARMv7 ALUWritePC -> BXWritePC: interworking on bit 0,
                                // 4-byte aligned in ARM state, 2-byte aligned in Thumb state.
                                let new_t = res.get_bit(0);
                                self.reg[reg::CPSR] = cpsr.set_bit(cpsr::T, 1, new_t);
                                self.reg[reg::PC] = res & if new_t == 0 { !3u32 } else { !1u32 };
                            }
                        } else {
                            self.reg[rd] = res;
                        }
                    }
                }
            }
            PsrImm | PsrReg => {
                let p = inst.get_bit(22);
                let rs = if p == 0 { reg::CPSR } else { reg::SPSR };

                let op = inst.get_bit(21);

                if op == 0 {
                    // Move psr to rd
                    let rd = inst.extract(12, 4) as Reg;
                    self.reg[rd] = self.reg[rs];
                } else {
                    let i = inst.get_bit(25);
                    let f = inst.get_bit(19);
                    let c = inst.get_bit(16);

                    // user mode can't change the control bits
                    let ctrl = ((self.reg.mode() != Mode::User) as u32) * c;

                    let mask = 0xf000_0000 * f + 0x0000_00ff * ctrl;

                    let val = if i == 0 {
                        let rm = inst.extract(0, 4) as Reg;
                        self.reg[rm]
                    } else {
                        let rot = inst.extract(8, 4) * 2;
                        let imm = inst.extract(0, 8);
                        imm.rotate_right(rot)
                    };

                    let cur = self.reg[rs];
                    let next = (cur & !mask) | (val & mask);
                    if rs == reg::CPSR {
                        self.reg.set(0, reg::CPSR, next);
                    } else {
                        self.reg[rs] = next;
                    }
                };
            }
            Multiply => {
                let a = inst.get_bit(21);
                let s = inst.get_bit(20);

                let rd = inst.extract(16, 4) as Reg;
                let rn = inst.extract(12, 4) as Reg;
                let rs = inst.extract(8, 4) as Reg;
                let rm = inst.extract(0, 4) as Reg;

                let res = self.reg[rm]
                    .wrapping_mul(self.reg[rs])
                    .wrapping_add(if a == 0 { 0 } else { self.reg[rn] });

                self.reg[rd] = res;

                if s == 1 {
                    let new_z = (res == 0) as u32;
                    let new_n = res.get_bit(31);

                    self.reg[reg::CPSR] = self.reg[reg::CPSR].set_bit(30, 2, new_z | (new_n << 1));
                }
            }
            MulLong => {
                let u = inst.get_bit(22);
                let a = inst.get_bit(21);
                let s = inst.get_bit(20);

                let rdhi = inst.extract(16, 4) as Reg;
                let rdlo = inst.extract(12, 4) as Reg;
                let rs = inst.extract(8, 4) as Reg;
                let rm = inst.extract(0, 4) as Reg;

                let res: u64 = if u == 0 {
                    let vs = self.reg[rs];
                    let vm = self.reg[rm];

                    let prod = (vs as u64) * (vm as u64);
                    prod.wrapping_add(if a == 0 {
                        0u64
                    } else {
                        combine64(self.reg[rdhi], self.reg[rdlo])
                    })
                } else {
                    let vs = self.reg[rs] as i32;
                    let vm = self.reg[rm] as i32;

                    let prod = (vs as i64) * (vm as i64);
                    prod.wrapping_add(if a == 0 {
                        0i64
                    } else {
                        combine64(self.reg[rdhi], self.reg[rdlo]) as i64
                    }) as u64
                };

                let (reshi, reslo) = split64(res);
                self.reg[rdhi] = reshi;
                self.reg[rdlo] = reslo;

                if s != 0 {
                    let new_z = (res == 0) as u32;
                    let new_n = reshi.get_bit(31);

                    self.reg[reg::CPSR] = self.reg[reg::CPSR].set_bit(30, 2, new_z | (new_n << 1));
                }
            }
            Smulxy | Smlaxy => {
                let accumulate = inst_type == Smlaxy;
                let rd = inst.extract(16, 4) as Reg;
                let rn = inst.extract(12, 4) as Reg;
                let rs = inst.extract(8, 4) as Reg;
                let rm = inst.extract(0, 4) as Reg;
                // PC operands are architecturally UNPREDICTABLE. Returning
                // false here makes step() raise the Undefined exception once,
                // instead of executing an unrelated instruction.
                if rd == reg::PC
                    || rs == reg::PC
                    || rm == reg::PC
                    || (accumulate && rn == reg::PC)
                {
                    return false;
                }
                let x_shift = ((inst >> 5) & 1) * 16;
                let y_shift = ((inst >> 6) & 1) * 16;
                let left = (self.reg[rm] >> x_shift) as i16 as i32;
                let right = (self.reg[rs] >> y_shift) as i16 as i32;
                let product = left * right;
                // Read every source before writeback: Rd may alias Rm/Rs/Rn.
                let result = if accumulate {
                    let (result, overflow) = product.overflowing_add(self.reg[rn] as i32);
                    // Q is sticky; neither operation changes NZCV.
                    if overflow {
                        self.reg[reg::CPSR] |= 1 << 27;
                    }
                    result
                } else {
                    product // SMULxy also preserves Q.
                };
                self.reg[rd] = result as u32;
            }
            SingleXferI | SingleXferR => {
                // PLD is an unconditional hint, with no data memory access.
                if inst.mask_match(0xfd70_f000, 0xf550_f000) {
                    return true;
                }
                let p = inst.get_bit(24);
                let u = inst.get_bit(23);
                let b = inst.get_bit(22);
                let w = inst.get_bit(21);
                let l = inst.get_bit(20);

                let rn = inst.extract(16, 4) as Reg;
                let rd = inst.extract(12, 4) as Reg;

                let offset = if inst_type == SingleXferI {
                    inst.extract(0, 12)
                } else {
                    // We use the same logic here as for DataProc0
                    let shift = inst.extract(7, 5);
                    let shift_type = inst.extract(5, 2);

                    let rm = inst.extract(0, 4) as Reg;

                    let valm = self.reg[rm];

                    let (shifted, _) = if shift == 0 {
                        let c = cpsr.get_bit(cpsr::C);
                        arg_shift0(valm, shift_type, c)
                    } else {
                        arg_shift(valm, shift, shift_type)
                    };
                    shifted
                };

                let base = self.reg[rn].wrapping_add(((rn == reg::PC) as u32) * 4);
                let post_addr = if u == 0 {
                    base.wrapping_sub(offset)
                } else {
                    base.wrapping_add(offset)
                };

                let addr = if p == 0 { base } else { post_addr };

                if l == 0 {
                    // store
                    let val = self.reg[rd].wrapping_add(((rd == reg::PC) as u32) * 8);
                    if b == 0 {
                        // force alignment of the store
                        mmu.w32(addr, val);
                    } else {
                        mmu.w8(addr, val as u8);
                    };
                } else {
                    self.reg[rd] = if b == 0 {
                        mmu.r32(addr)
                    } else {
                        mmu.r8(addr) as u32
                    };
                    if rd == reg::PC && b == 0 {
                        let new_t = self.reg[rd].get_bit(0);
                        self.reg[reg::CPSR] = cpsr.set_bit(cpsr::T, 1, new_t);
                        self.reg[rd] &= if new_t == 0 { !3u32 } else { !1u32 };
                    }
                };

                // post-indexing implies writeback
                // make sure we don't overwrite rd if it was a load
                if (p == 0 || w == 1) && (rd != rn || l == 0) {
                    self.reg[rn] = post_addr;
                }
            }
            HwSgnXferR | HwSgnXferI => {
                let p = inst.get_bit(24);
                let u = inst.get_bit(23);
                let w = inst.get_bit(21);
                let l = inst.get_bit(20);

                let s = inst.get_bit(6);
                let h = inst.get_bit(5);

                let rn = inst.extract(16, 4) as Reg;
                let rd = inst.extract(12, 4) as Reg;

                let offset = if inst_type == HwSgnXferR {
                    let rm = inst.extract(0, 4) as Reg;
                    self.reg[rm]
                } else {
                    (inst.extract(8, 4) << 4) | inst.extract(0, 4)
                };

                let base = self.reg[rn].wrapping_add(((rn == reg::PC) as u32) * 4);
                let post_addr = if u == 0 {
                    base.wrapping_sub(offset)
                } else {
                    base.wrapping_add(offset)
                };

                let addr = if p == 0 { base } else { post_addr };

                if l == 0 && s == 1 {
                    // ARMv5TE LDRD/STRD share mode 3; H selects load/store.
                    let writeback = p == 0 || w == 1;
                    if rd & 1 != 0
                        || rd == reg::LR
                        || addr & 7 != 0
                        || (p == 0 && w == 1)
                        || (writeback && (rn == reg::PC || rn == rd || rn == rd + 1))
                    {
                        return false;
                    }
                    if inst_type == HwSgnXferR {
                        let rm = inst.extract(0, 4) as Reg;
                        if rm == reg::PC
                            || (writeback && rm == rn)
                            || (h == 0 && (rm == rd || rm == rd + 1))
                        {
                            return false;
                        }
                    }
                    if h == 0 {
                        self.reg[rd] = mmu.r32(addr);
                        self.reg[rd + 1] = mmu.r32(addr.wrapping_add(4));
                    } else {
                        mmu.w32(addr, self.reg[rd]);
                        mmu.w32(addr.wrapping_add(4), self.reg[rd + 1]);
                    }
                } else if l == 0 {
                    // store: only (s=0, h=1) is a defined STRH encoding here
                    if s != 0 || h != 1 {
                        return false;
                    }
                    let val = self.reg[rd].wrapping_add(((rd == reg::PC) as u32) * 8);
                    mmu.w16(addr & !1, val as u16);
                } else {
                    self.reg[rd] = match (s, h) {
                        (0, 0) /* Undefined / non-SWP hole */ => return false,
                        (0, 1) /* halfword load */  => mmu.r16(addr & !1) as u32,
                        (1, 0) /* signed byte */    => mmu.r8(addr) as i8 as u32,
                        (1, 1) /* signed half */    => mmu.r16(addr & !1) as i16 as u32,
                        _ => return false,
                    };
                };

                // post-indexing implies writeback
                // make sure we don't overwrite rd if it was a load
                if (p == 0 || w == 1) && (rd != rn || l == 0) {
                    self.reg[rn] = post_addr;
                }
            }
            BlockXfer => {
                let p = inst.get_bit(24);
                let u = inst.get_bit(23);
                let s = inst.get_bit(22);
                let w = inst.get_bit(21);
                let l = inst.get_bit(20);

                let rn = inst.extract(16, 4) as Reg;

                let reglist = inst.extract(0, 16);

                // FIXME: implement S bit correctly
                // FIXME: if reglist is empty apparently theres weird behaviour
                //        ignore this for now
                let total = reglist.count_ones();

                let orig_base = self.reg[rn];
                let base = orig_base;

                let post_addr = if u == 0 {
                    base.wrapping_sub(total * 4)
                } else {
                    base.wrapping_add(total * 4)
                };

                let addr = if u == 0 { post_addr } else { base };

                // If we are going up, and pre-incrementing,
                // or going down, and post-decrementing,
                // then we will be using the range [addr+4, addr+total*4+4]
                let pre_incr = (p == u) as u32;

                let mut rem = reglist;
                if s == 0 || (rem & (1 << reg::PC)) != 0 {
                    if w == 1 {
                        self.reg[rn] = post_addr;
                    }

                    for i in 0..16 {
                        if rem == 0 {
                            break;
                        }
                        let r = rem.trailing_zeros() as Reg;
                        let idx_addr = addr.wrapping_add((i + pre_incr) * 4);
                        if l == 0 {
                            // store
                            let val = if r == reg::PC {
                                pc.wrapping_add(12)
                            } else if r == rn && w == 1 && i == 0 {
                                orig_base
                            } else {
                                self.reg[r]
                            };
                            mmu.w32(idx_addr, val);
                        } else {
                            // load
                            self.reg[r] = mmu.r32(idx_addr);
                            if r == reg::PC && s == 1 {
                                let spsr = self.reg[reg::SPSR];
                                self.reg.set(0, reg::CPSR, spsr);
                                let new_t = self.reg[reg::CPSR].get_bit(cpsr::T);
                                self.reg[r] &= if new_t == 0 { !3u32 } else { !1u32 };
                            } else if r == reg::PC {
                                let new_t = self.reg[r].get_bit(0);
                                self.reg[reg::CPSR] = cpsr.set_bit(cpsr::T, 1, new_t);
                                self.reg[r] &= if new_t == 0 { !3u32 } else { !1u32 };
                            }
                        };
                        rem -= 1u32 << r;
                    }
                } else {
                    for i in 0..16 {
                        if rem == 0 {
                            break;
                        }
                        let r = rem.trailing_zeros() as Reg;
                        let idx_addr = addr.wrapping_add((i + pre_incr) * 4);
                        if l == 0 {
                            // store
                            let val = self.reg.get(0, r);
                            mmu.w32(idx_addr, val);
                        } else {
                            // load
                            let val = mmu.r32(idx_addr);
                            self.reg.set(0, r, val);
                        };
                        rem -= 1u32 << r;
                    }
                }
            }
            Swap => {
                let b = inst.get_bit(22);

                let rn = inst.extract(16, 4) as Reg;
                let rd = inst.extract(12, 4) as Reg;
                let rm = inst.extract(0, 4) as Reg;

                // If it is not a byte operation then force word align
                let addr = self.reg[rn] & !((1 - b) * 3);

                let val = match b {
                    0 => mmu.r32(addr),
                    1 => mmu.r8(addr) as u32,
                    _ => unreachable!(),
                };
                let oval = self.reg[rm];
                match b {
                    0 => mmu.w32(addr, oval),
                    1 => mmu.w8(addr, oval as u8),
                    _ => unreachable!(),
                };

                self.reg[rd] = val;
            }
            SoftwareInt => {
                self.pending_svc_imm = Some(inst & 0x00ff_ffff);
                self.exception(Exception::Software);
            }
            CoprocReg => {
                let cpopc = inst.extract(21, 3);
                let d = inst.get_bit(20);
                let cn = inst.extract(16, 4);
                let rd = inst.extract(12, 4) as Reg;
                let pn = inst.extract(8, 4);
                let cpinf = inst.extract(5, 3);
                let cm = inst.extract(0, 4);

                if d == 0 {
                    info!(
                        "Writing {:010x?} to P{},C{},C{},{}, cpinfo {}, mode: {:?}",
                        self.reg[rd],
                        pn,
                        cn,
                        cm,
                        cpopc,
                        cpinf,
                        self.mode()
                    );
                } else {
                    info!(
                        "Reading to R{} from P{},C{},C{},{}, cpinfo {}, mode: {:?}",
                        rd,
                        pn,
                        cn,
                        cm,
                        cpopc,
                        cpinf,
                        self.mode()
                    );
                    self.reg[rd] = 0;
                }
            }
            Undefined => return false,
        };

        true
    }
}

#[cfg(test)]
#[path = "arm_decode_tests.rs"]
mod decode_tests;

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    #[rustfmt::skip]
    fn test_decode() {
        use super::Instruction::*;

        macro_rules! check (
            ($inst: expr, $val: expr) => {
                assert_eq!($inst, Instruction::decode($val));
            }
        );
        check!(BranchEx,    0xE12F_FF1C);
        check!(Branch,      0xEB00_00F8);
        check!(Clz,         0xE16F_6F12);
        check!(DataProc0,   0xE1A0_816C);
        check!(DataProc1,   0xE092_3011);
        check!(DataProc1,   0xC092_3011);
        check!(DataProc2,   0xE2A2_3AFF);
        check!(PsrImm,      0x1329_F000);
        check!(PsrReg,      0xE10F_A000);
        check!(Multiply,    0x8004_0393);
        check!(MulLong,     0xE083_4192);
        check!(SingleXferI, 0x85C6_7011);
        check!(SingleXferR, 0xB796_5100);
        check!(HwSgnXferR,  0xE10B_00B1);
        check!(HwSgnXferI,  0xE1EB_10B4);
        check!(BlockXfer,   0xE8BF_8006);
        check!(Swap,        0xE10D_1090);
        check!(SoftwareInt, 0xEF00_0000);
        check!(Undefined,   0xE7DE_AD10);
    }

    macro_rules! emutest {
        ($name:ident, $mem_checks: expr) => {
            #[test]
            fn $name() {
                use crate::ExampleMem;

                let prog = include_bytes!(concat!("../tests/data/", stringify!($name), ".bin"));
                let mut mmu = ExampleMem::new_with_data(prog);
                let mut cpu = Cpu::new();
                cpu.reg_set(Mode::User, reg::PC, 0x00);
                cpu.reg_set(Mode::User, reg::CPSR, 0x10);

                while cpu.step(&mut mmu) {}

                for &(addr, val) in ($mem_checks).iter() {
                    assert_eq!(val, mmu.r32(addr), "addr: {:#010x}", addr);
                }
            }
        };
    }

    emutest!(emutest_arm0, [(0x100, 5), (0x104, 0)]);
    emutest!(emutest_arm1, [(0x100, 5), (0x104, 5), (0x108, 5)]);
    emutest!(
        emutest_arm2,
        [(0x100, 6), (0x104, 0x2000_00e1), (0x108, 0xe100_001c)]
    );
    emutest!(emutest_arm3, [(0x100, 64)]);
    emutest!(
        emutest_arm4,
        [
            (0x100, 6),
            (0x104, 0x2000_00e1),
            (0x108, 0xe100_001c),
            (0x10c, 6),
            (0x110, 6 * 0x100),
        ]
    );
    emutest!(
        emutest_arm5,
        [(0x100, 0xf000), (0x104, 0xfff0), (0x108, 0x104)]
    );
    emutest!(
        emutest_arm6,
        [
            (0x1f4, 0xa),
            (0x1f8, 0xc),
            (0x1fc, 0x10),
            (0x200, 6),
            (0x204, 0x200),
        ]
    );
    emutest!(emutest_arm7, [(0x1fc, 1), (0x200, 1), (0x204, 0x200)]);
    emutest!(emutest_arm8, [(0x200, 10), (0x204, 83)]);
    emutest!(emutest_arm9, [(0x200, 55), (0x204, 66), (0x208, 77)]);
    emutest!(emutest_arm10, [(0x100, 24)]);

    #[test]
    fn hw_sgn_xfer_zero_sh_returns_undefined_without_panic() {
        use crate::{reg, Mode};
        // Cond=AL, bits 27..25=000, P=1,U=1,I=1,W=0,L=1, bit7=1, S=0, H=0, bit4=1
        let mut mem = crate::ExampleMem::new_with_data(&0xE1D0_0090u32.to_le_bytes());
        let mut cpu = Cpu::new();
        cpu.reg_set(Mode::User, reg::PC, 0x00);
        cpu.reg_set(Mode::User, reg::CPSR, 0x10);
        assert!(!cpu.step(&mut mem));
    }
}
