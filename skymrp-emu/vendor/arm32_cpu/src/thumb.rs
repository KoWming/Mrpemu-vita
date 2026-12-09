use log::*;

use crate::util::arm::*;
use crate::util::bit::BitUtilExt;

use crate::exception::Exception;
use crate::reg::{self, cpsr, Reg};
use crate::{Cpu, Memory};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Instruction {
    Shifted,
    AddSub,
    ImmOp,
    AluOp,
    HiRegBx, // Mix of high register access and BX
    PcLoad,
    SingleXferR,
    HwSgnXfer,
    SingleXferI,
    HwXferI,
    SpXfer,
    LoadAddr,
    SpAdd,
    PushPop,
    BlockXfer,
    CondBranch,
    SoftwareInt,
    Branch,
    LongBranch,
    Nop,
    Undefined,
}

#[allow(dead_code)]
const INST_MATCH_ORDER: [Instruction; 21] = [
    Instruction::Branch,
    Instruction::AddSub,
    Instruction::AluOp,
    Instruction::Shifted,
    Instruction::ImmOp,
    Instruction::HiRegBx,
    Instruction::PcLoad,
    Instruction::SingleXferR,
    Instruction::HwSgnXfer,
    Instruction::SingleXferI,
    Instruction::HwXferI,
    Instruction::SpXfer,
    Instruction::LoadAddr,
    Instruction::SpAdd,
    Instruction::PushPop,
    Instruction::BlockXfer,
    Instruction::SoftwareInt,
    Instruction::CondBranch,
    Instruction::LongBranch,
    Instruction::Nop,
    Instruction::Undefined,
];

#[allow(dead_code)]
impl Instruction {
    #[inline]
    #[rustfmt::skip]
    const fn pattern(self) -> (u16, u16) {
        use self::Instruction::*;
        match self {
            Shifted     => (0xe000, 0x0000),
            AddSub      => (0xf800, 0x1800),
            ImmOp       => (0xe000, 0x2000),
            AluOp       => (0xfc00, 0x4000),
            HiRegBx     => (0xfc00, 0x4400),
            PcLoad      => (0xf800, 0x4800),
            SingleXferR => (0xf200, 0x5000),
            HwSgnXfer   => (0xf200, 0x5200),
            SingleXferI => (0xe000, 0x6000),
            HwXferI     => (0xf000, 0x8000),
            SpXfer      => (0xf000, 0x9000),
            LoadAddr    => (0xf000, 0xa000),
            SpAdd       => (0xff00, 0xb000),
            PushPop     => (0xf600, 0xb400),
            BlockXfer   => (0xf000, 0xc000),
            CondBranch  => (0xf000, 0xd000),
            SoftwareInt => (0xff00, 0xdf00),
            Branch      => (0xf800, 0xe000),
            LongBranch  => (0xf000, 0xf000),
            Nop         => (0xffff, 0xbf00),
            Undefined   => (0x0000, 0x0000),
        }
    }

    // Keep the ordered patterns as the canonical decoder: this const scan is
    // both the table generator and the independent runtime test oracle.
    #[inline]
    const fn decode_reference(inst: u16) -> Instruction {
        let mut index = 0;
        while index < INST_MATCH_ORDER.len() {
            let typ = INST_MATCH_ORDER[index];
            let (mask, test) = typ.pattern();
            if inst & mask == test {
                return typ;
            }
            index += 1;
        }
        Instruction::Undefined
    }

    #[cfg(any(test, not(feature = "thumb-decode-reference")))]
    const fn build_decode_table() -> [Instruction; 256] {
        let mut table = [Instruction::Undefined; 256];
        let mut high = 0;
        while high < table.len() {
            // All patterns except the exact BF00 NOP depend only on the high
            // byte. A nonzero low byte leaves the BF bucket Undefined.
            table[high] = Self::decode_reference(((high as u16) << 8) | 1);
            high += 1;
        }
        table
    }

    #[cfg(any(test, not(feature = "thumb-decode-reference")))]
    #[inline]
    fn decode_table(inst: u16) -> Instruction {
        if inst == 0xbf00 {
            Instruction::Nop
        } else {
            INST_DECODE_TABLE[(inst >> 8) as usize]
        }
    }

    #[inline]
    fn decode(inst: u16) -> Instruction {
        #[cfg(feature = "thumb-decode-reference")]
        {
            Self::decode_reference(inst)
        }
        #[cfg(not(feature = "thumb-decode-reference"))]
        {
            Self::decode_table(inst)
        }
    }
}

#[cfg(any(test, not(feature = "thumb-decode-reference")))]
const INST_DECODE_TABLE: [Instruction; 256] = Instruction::build_decode_table();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum ThumbOp {
    LslImm = 0,
    LsrImm,
    AsrImm,
    AddReg,
    SubReg,
    AddImm3,
    SubImm3,
    MovImm8,
    CmpImm8,
    AddImm8,
    SubImm8,
    And,
    Eor,
    LslReg,
    LsrReg,
    AsrReg,
    Adc,
    Sbc,
    RorReg,
    Tst,
    Neg,
    CmpReg,
    CmnReg,
    Orr,
    Mul,
    Bic,
    Mvn,
    HiAdd,
    HiCmp,
    HiMov,
    Bx,
    PcLoad,
    StrReg,
    StrhReg,
    StrbReg,
    LdsbR,
    LdrReg,
    LdrhReg,
    LdrbReg,
    LdshR,
    StrImm,
    LdrImm,
    StrbImm,
    LdrbImm,
    StrhImm,
    LdrhImm,
    StrSp,
    LdrSp,
    LoadAddrPc,
    LoadAddrSp,
    AddSp,
    SubSp,
    Push,
    PushLr,
    Pop,
    PopPc,
    Stmia,
    Ldmia,
    CondBranch,
    Swi,
    Branch,
    LongBranch,
    Nop,
    Undefined,
}

impl ThumbOp {
    #[inline(always)]
    pub(crate) const fn class(self) -> Instruction {
        match self {
            ThumbOp::LslImm | ThumbOp::LsrImm | ThumbOp::AsrImm => Instruction::Shifted,
            ThumbOp::AddReg | ThumbOp::SubReg | ThumbOp::AddImm3 | ThumbOp::SubImm3 => Instruction::AddSub,
            ThumbOp::MovImm8 | ThumbOp::CmpImm8 | ThumbOp::AddImm8 | ThumbOp::SubImm8 => Instruction::ImmOp,
            ThumbOp::And | ThumbOp::Eor | ThumbOp::LslReg | ThumbOp::LsrReg | ThumbOp::AsrReg
            | ThumbOp::Adc | ThumbOp::Sbc | ThumbOp::RorReg | ThumbOp::Tst | ThumbOp::Neg
            | ThumbOp::CmpReg | ThumbOp::CmnReg | ThumbOp::Orr | ThumbOp::Mul | ThumbOp::Bic
            | ThumbOp::Mvn => Instruction::AluOp,
            ThumbOp::HiAdd | ThumbOp::HiCmp | ThumbOp::HiMov | ThumbOp::Bx => Instruction::HiRegBx,
            ThumbOp::PcLoad => Instruction::PcLoad,
            ThumbOp::StrReg | ThumbOp::StrbReg | ThumbOp::LdrReg | ThumbOp::LdrbReg => Instruction::SingleXferR,
            ThumbOp::StrhReg | ThumbOp::LdsbR | ThumbOp::LdrhReg | ThumbOp::LdshR => Instruction::HwSgnXfer,
            ThumbOp::StrImm | ThumbOp::LdrImm | ThumbOp::StrbImm | ThumbOp::LdrbImm => Instruction::SingleXferI,
            ThumbOp::StrhImm | ThumbOp::LdrhImm => Instruction::HwXferI,
            ThumbOp::StrSp | ThumbOp::LdrSp => Instruction::SpXfer,
            ThumbOp::LoadAddrPc | ThumbOp::LoadAddrSp => Instruction::LoadAddr,
            ThumbOp::AddSp | ThumbOp::SubSp => Instruction::SpAdd,
            ThumbOp::Push | ThumbOp::PushLr | ThumbOp::Pop | ThumbOp::PopPc => Instruction::PushPop,
            ThumbOp::Stmia | ThumbOp::Ldmia => Instruction::BlockXfer,
            ThumbOp::CondBranch => Instruction::CondBranch,
            ThumbOp::Swi => Instruction::SoftwareInt,
            ThumbOp::Branch => Instruction::Branch,
            ThumbOp::LongBranch => Instruction::LongBranch,
            ThumbOp::Nop => Instruction::Nop,
            ThumbOp::Undefined => Instruction::Undefined,
        }
    }
}

const fn decode_thumb_op(inst: u16) -> ThumbOp {
    if (inst >> 13) == 0 && (inst >> 11) < 3 {
        return match (inst >> 11) & 3 {
            0 => ThumbOp::LslImm,
            1 => ThumbOp::LsrImm,
            2 => ThumbOp::AsrImm,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 11) == 3 {
        return match (inst >> 9) & 3 {
            0 => ThumbOp::AddReg,
            1 => ThumbOp::SubReg,
            2 => ThumbOp::AddImm3,
            3 => ThumbOp::SubImm3,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 13) == 1 {
        return match (inst >> 11) & 3 {
            0 => ThumbOp::MovImm8,
            1 => ThumbOp::CmpImm8,
            2 => ThumbOp::AddImm8,
            3 => ThumbOp::SubImm8,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 10) == 0b010000 {
        return match (inst >> 6) & 0xf {
            0x0 => ThumbOp::And,
            0x1 => ThumbOp::Eor,
            0x2 => ThumbOp::LslReg,
            0x3 => ThumbOp::LsrReg,
            0x4 => ThumbOp::AsrReg,
            0x5 => ThumbOp::Adc,
            0x6 => ThumbOp::Sbc,
            0x7 => ThumbOp::RorReg,
            0x8 => ThumbOp::Tst,
            0x9 => ThumbOp::Neg,
            0xa => ThumbOp::CmpReg,
            0xb => ThumbOp::CmnReg,
            0xc => ThumbOp::Orr,
            0xd => ThumbOp::Mul,
            0xe => ThumbOp::Bic,
            0xf => ThumbOp::Mvn,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 10) == 0b010001 {
        return match (inst >> 8) & 3 {
            0 => ThumbOp::HiAdd,
            1 => ThumbOp::HiCmp,
            2 => ThumbOp::HiMov,
            3 => ThumbOp::Bx,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 11) == 0b01001 {
        return ThumbOp::PcLoad;
    }
    if (inst >> 12) == 0b0101 {
        return match (inst >> 9) & 7 {
            0 => ThumbOp::StrReg,
            1 => ThumbOp::StrhReg,
            2 => ThumbOp::StrbReg,
            3 => ThumbOp::LdsbR,
            4 => ThumbOp::LdrReg,
            5 => ThumbOp::LdrhReg,
            6 => ThumbOp::LdrbReg,
            7 => ThumbOp::LdshR,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 13) == 0b011 {
        return match (inst >> 11) & 3 {
            0 => ThumbOp::StrImm,
            1 => ThumbOp::LdrImm,
            2 => ThumbOp::StrbImm,
            3 => ThumbOp::LdrbImm,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 12) == 0b1000 {
        return if (inst >> 11) & 1 == 0 {
            ThumbOp::StrhImm
        } else {
            ThumbOp::LdrhImm
        };
    }
    if (inst >> 12) == 0b1001 {
        return if (inst >> 11) & 1 == 0 {
            ThumbOp::StrSp
        } else {
            ThumbOp::LdrSp
        };
    }
    if (inst >> 12) == 0b1010 {
        return if (inst >> 11) & 1 == 0 {
            ThumbOp::LoadAddrPc
        } else {
            ThumbOp::LoadAddrSp
        };
    }
    if (inst >> 8) == 0b10110000 {
        return if (inst >> 7) & 1 == 0 {
            ThumbOp::AddSp
        } else {
            ThumbOp::SubSp
        };
    }
    if (inst >> 12) == 0b1011 && ((inst >> 9) & 3) == 2 {
        let l = (inst >> 11) & 1;
        let r = (inst >> 8) & 1;
        return match (l, r) {
            (0, 0) => ThumbOp::Push,
            (0, 1) => ThumbOp::PushLr,
            (1, 0) => ThumbOp::Pop,
            (1, 1) => ThumbOp::PopPc,
            _ => ThumbOp::Undefined,
        };
    }
    if (inst >> 12) == 0b1100 {
        return if (inst >> 11) & 1 == 0 {
            ThumbOp::Stmia
        } else {
            ThumbOp::Ldmia
        };
    }
    if (inst >> 8) == 0b11011111 {
        return ThumbOp::Swi;
    }
    if (inst >> 12) == 0b1101 {
        return ThumbOp::CondBranch;
    }
    if (inst >> 11) == 0b11100 {
        return ThumbOp::Branch;
    }
    if (inst >> 12) == 0b1111 {
        return ThumbOp::LongBranch;
    }

    ThumbOp::Undefined
}

const fn build_thumb_op_table() -> [ThumbOp; 1024] {
    let mut table = [ThumbOp::Undefined; 1024];
    let mut i = 0;
    while i < 1024 {
        table[i] = decode_thumb_op((i as u16) << 6);
        i += 1;
    }
    table
}

const THUMB_OP_TABLE: [ThumbOp; 1024] = build_thumb_op_table();

impl Cpu {
    /// Executes one instruction and returns whether the CPU should continue
    /// executing.
    #[inline]
    pub(crate) fn execute_thumb(&mut self, mmu: &mut impl Memory) -> bool {
        #[cfg(feature = "thumb-decode-reference")]
        {
            self.execute_thumb_with_decoder(mmu, Instruction::decode)
        }
        #[cfg(not(feature = "thumb-decode-reference"))]
        {
            self.execute_thumb_direct(mmu)
        }
    }

    #[inline]
    fn execute_thumb_direct(&mut self, mmu: &mut impl Memory) -> bool {
        let pc = self.reg[reg::PC];
        let inst = mmu.r16(pc) as u32;

        let op = if (inst & 0xff00) == 0xbf00 {
            if inst == 0xbf00 {
                ThumbOp::Nop
            } else {
                ThumbOp::Undefined
            }
        } else {
            THUMB_OP_TABLE[(inst >> 6) as usize]
        };

        if self.sample_classes {
            self.class_counts_thumb[op.class() as usize] += 1;
        }
        let cpsr = self.reg[reg::CPSR];
        let c = cpsr.get_bit(cpsr::C);
        let v = cpsr.get_bit(cpsr::V);

        #[cfg(not(feature = "advanced_disasm"))]
        {
            trace!("THM: pc: {:#010x}, inst: {:#06x}", pc, inst);
            trace!("Instruction: {:?}", op.class());
        }

        self.reg[reg::PC] = self.reg[reg::PC].wrapping_add(2);

        macro_rules! set_flags {
            ($res: expr , $new_v: expr , $new_c: expr) => {
                let new_z = ($res == 0) as u32;
                let new_n = u32::is_neg($res) as u32;
                let new_flags = build_flags($new_v, $new_c, new_z, new_n);
                self.reg[reg::CPSR] = self.reg[reg::CPSR].set_bit(28, 4, new_flags);
            };
        }

        match op {
            ThumbOp::LslImm => {
                let shift = (inst >> 6) & 0x1f;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let val = self.reg[rs];
                let (res, new_c) = if shift == 0 {
                    (val, c)
                } else {
                    arg_shift(val, shift, 0)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::LsrImm => {
                let shift = (inst >> 6) & 0x1f;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let val = self.reg[rs];
                let (res, new_c) = if shift == 0 {
                    arg_shift(val, 32, 1)
                } else {
                    arg_shift(val, shift, 1)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::AsrImm => {
                let shift = (inst >> 6) & 0x1f;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let val = self.reg[rs];
                let (res, new_c) = if shift == 0 {
                    arg_shift(val, 32, 2)
                } else {
                    arg_shift(val, shift, 2)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::AddReg => {
                let rn = ((inst >> 6) & 7) as Reg;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rs].add_flags(self.reg[rn], 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::SubReg => {
                let rn = ((inst >> 6) & 7) as Reg;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rs].sub_flags(self.reg[rn], 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::AddImm3 => {
                let imm = (inst >> 6) & 7;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rs].add_flags(imm, 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::SubImm3 => {
                let imm = (inst >> 6) & 7;
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rs].sub_flags(imm, 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::MovImm8 => {
                let rd = ((inst >> 8) & 7) as Reg;
                let imm = inst & 0xff;
                self.reg[rd] = imm;
                set_flags!(imm, v, c);
            }
            ThumbOp::CmpImm8 => {
                let rd = ((inst >> 8) & 7) as Reg;
                let imm = inst & 0xff;
                let (res, new_v, new_c) = self.reg[rd].sub_flags(imm, 0);
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::AddImm8 => {
                let rd = ((inst >> 8) & 7) as Reg;
                let imm = inst & 0xff;
                let (res, new_v, new_c) = self.reg[rd].add_flags(imm, 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::SubImm8 => {
                let rd = ((inst >> 8) & 7) as Reg;
                let imm = inst & 0xff;
                let (res, new_v, new_c) = self.reg[rd].sub_flags(imm, 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::And => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd] & self.reg[rs];
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::Eor => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd] ^ self.reg[rs];
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::LslReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let shift = self.reg[rs] & 0xff;
                let (res, new_c) = if shift == 0 {
                    (self.reg[rd], c)
                } else {
                    arg_shift(self.reg[rd], shift, 0)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::LsrReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let shift = self.reg[rs] & 0xff;
                let (res, new_c) = if shift == 0 {
                    (self.reg[rd], c)
                } else {
                    arg_shift(self.reg[rd], shift, 1)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::AsrReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let shift = self.reg[rs] & 0xff;
                let (res, new_c) = if shift == 0 {
                    (self.reg[rd], c)
                } else {
                    arg_shift(self.reg[rd], shift, 2)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::Adc => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rd].add_flags(self.reg[rs], c);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::Sbc => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rd].sub_flags(self.reg[rs], 1 - c);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::RorReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let shift = self.reg[rs] & 0xff;
                let (res, new_c) = if shift == 0 {
                    (self.reg[rd], c)
                } else {
                    arg_shift(self.reg[rd], shift, 3)
                };
                self.reg[rd] = res;
                set_flags!(res, v, new_c);
            }
            ThumbOp::Tst => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd] & self.reg[rs];
                set_flags!(res, v, c);
            }
            ThumbOp::Neg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = 0.sub_flags(self.reg[rs], 0);
                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::CmpReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rd].sub_flags(self.reg[rs], 0);
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::CmnReg => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let (res, new_v, new_c) = self.reg[rd].add_flags(self.reg[rs], 0);
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::Orr => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd] | self.reg[rs];
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::Mul => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd].wrapping_mul(self.reg[rs]);
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::Bic => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = self.reg[rd] & !self.reg[rs];
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::Mvn => {
                let rs = ((inst >> 3) & 7) as Reg;
                let rd = (inst & 7) as Reg;
                let res = !self.reg[rs];
                self.reg[rd] = res;
                set_flags!(res, v, c);
            }
            ThumbOp::HiAdd => {
                let hd = inst.get_bit(7);
                let hs = inst.get_bit(6);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let crs = ((hs * 8) as Reg) + rs;
                let crd = ((hd * 8) as Reg) + rd;
                let vals = self.reg[crs].wrapping_add(((crs == reg::PC) as u32) * 2);
                let vald = self.reg[crd].wrapping_add(((crd == reg::PC) as u32) * 2);
                self.reg[crd] = vald.wrapping_add(vals);
                if crd == reg::PC {
                    self.reg[reg::PC] &= !1;
                }
            }
            ThumbOp::HiCmp => {
                let hd = inst.get_bit(7);
                let hs = inst.get_bit(6);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let crs = ((hs * 8) as Reg) + rs;
                let crd = ((hd * 8) as Reg) + rd;
                let vals = self.reg[crs].wrapping_add(((crs == reg::PC) as u32) * 2);
                let vald = self.reg[crd].wrapping_add(((crd == reg::PC) as u32) * 2);
                let (res, new_v, new_c) = vald.sub_flags(vals, 0);
                set_flags!(res, new_v, new_c);
            }
            ThumbOp::HiMov => {
                let hd = inst.get_bit(7);
                let hs = inst.get_bit(6);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let crs = ((hs * 8) as Reg) + rs;
                let crd = ((hd * 8) as Reg) + rd;
                let vals = self.reg[crs].wrapping_add(((crs == reg::PC) as u32) * 2);
                self.reg[crd] = vals;
                if crd == reg::PC {
                    self.reg[reg::PC] &= !1;
                }
            }
            ThumbOp::Bx => {
                let hd = inst.get_bit(7);
                let hs = inst.get_bit(6);
                let rs = inst.extract(3, 3) as Reg;
                let crs = ((hs * 8) as Reg) + rs;
                let vals = self.reg[crs].wrapping_add(((crs == reg::PC) as u32) * 2);
                let new_t = vals.get_bit(0);
                let mask: u32 = if new_t == 0 { !3 } else { !1 };
                self.reg[reg::PC] = vals & mask;
                let cpsr_mask = 1 << cpsr::T;
                self.reg[reg::CPSR] = (cpsr & !cpsr_mask) | (new_t << cpsr::T);
                if hd == 1 {
                    self.reg[reg::LR] = pc.wrapping_add(2) | 1;
                }
            }
            ThumbOp::PcLoad => {
                let rd = inst.extract(8, 3) as Reg;
                let offset = inst.extract(0, 8);
                let addr = self.reg[reg::PC].wrapping_add(2).wrapping_add(offset * 4) & !3;
                self.reg[rd] = mmu.r32(addr);
            }
            ThumbOp::StrReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                mmu.w32(addr, self.reg[rd]);
            }
            ThumbOp::StrhReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                mmu.w16(addr & !1, self.reg[rd] as u16);
            }
            ThumbOp::StrbReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                mmu.w8(addr, self.reg[rd] as u8);
            }
            ThumbOp::LdsbR => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                self.reg[rd] = mmu.r8(addr) as i8 as u32;
            }
            ThumbOp::LdrReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                self.reg[rd] = mmu.r32(addr);
            }
            ThumbOp::LdrhReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                self.reg[rd] = mmu.r16(addr & !1) as u32;
            }
            ThumbOp::LdrbReg => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                self.reg[rd] = mmu.r8(addr) as u32;
            }
            ThumbOp::LdshR => {
                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(self.reg[ro]);
                self.reg[rd] = mmu.r16(addr & !1) as i16 as u32;
            }
            ThumbOp::StrImm => {
                let offset = inst.extract(6, 5) * 4;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset);
                mmu.w32(addr, self.reg[rd]);
            }
            ThumbOp::LdrImm => {
                let offset = inst.extract(6, 5) * 4;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset);
                self.reg[rd] = mmu.r32(addr);
            }
            ThumbOp::StrbImm => {
                let offset = inst.extract(6, 5);
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset);
                mmu.w8(addr, self.reg[rd] as u8);
            }
            ThumbOp::LdrbImm => {
                let offset = inst.extract(6, 5);
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset);
                self.reg[rd] = mmu.r8(addr) as u32;
            }
            ThumbOp::StrhImm => {
                let offset = inst.extract(6, 5) * 2;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset) & !1;
                mmu.w16(addr, self.reg[rd] as u16);
            }
            ThumbOp::LdrhImm => {
                let offset = inst.extract(6, 5) * 2;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;
                let addr = self.reg[rb].wrapping_add(offset) & !1;
                self.reg[rd] = mmu.r16(addr) as u32;
            }
            ThumbOp::StrSp => {
                let rd = inst.extract(8, 3) as Reg;
                let offset = inst.extract(0, 8) * 4;
                let addr = self.reg[reg::SP].wrapping_add(offset);
                mmu.w32(addr, self.reg[rd]);
            }
            ThumbOp::LdrSp => {
                let rd = inst.extract(8, 3) as Reg;
                let offset = inst.extract(0, 8) * 4;
                let addr = self.reg[reg::SP].wrapping_add(offset);
                self.reg[rd] = mmu.r32(addr);
            }
            ThumbOp::LoadAddrPc => {
                let rd = inst.extract(8, 3) as Reg;
                let imm = inst.extract(0, 8);
                let base = self.reg[reg::PC].wrapping_add(2) & !2;
                self.reg[rd] = base.wrapping_add(imm * 4);
            }
            ThumbOp::LoadAddrSp => {
                let rd = inst.extract(8, 3) as Reg;
                let imm = inst.extract(0, 8);
                let base = self.reg[reg::SP];
                self.reg[rd] = base.wrapping_add(imm * 4);
            }
            ThumbOp::AddSp => {
                let imm = inst.extract(0, 7) * 4;
                self.reg[reg::SP] = self.reg[reg::SP].wrapping_add(imm);
            }
            ThumbOp::SubSp => {
                let imm = inst.extract(0, 7) * 4;
                self.reg[reg::SP] = self.reg[reg::SP].wrapping_sub(imm);
            }
            ThumbOp::Push => {
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones();
                let base = self.reg[reg::SP];
                let post_addr = base.wrapping_sub(total * 4);
                let mut rem = rlist;
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    mmu.w32(post_addr.wrapping_add(i * 4), self.reg[reg]);
                    rem -= 1 << reg;
                }
                self.reg[reg::SP] = post_addr;
            }
            ThumbOp::PushLr => {
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones() + 1;
                let base = self.reg[reg::SP];
                let post_addr = base.wrapping_sub(total * 4);
                let mut rem = rlist | (1 << reg::LR);
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    mmu.w32(post_addr.wrapping_add(i * 4), self.reg[reg]);
                    rem -= 1 << reg;
                }
                self.reg[reg::SP] = post_addr;
            }
            ThumbOp::Pop => {
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones();
                let base = self.reg[reg::SP];
                let mut rem = rlist;
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    self.reg[reg] = mmu.r32(base.wrapping_add(i * 4));
                    rem -= 1 << reg;
                }
                self.reg[reg::SP] = base.wrapping_add(total * 4);
            }
            ThumbOp::PopPc => {
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones() + 1;
                let base = self.reg[reg::SP];
                let mut rem = rlist | (1 << reg::PC);
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    let val = mmu.r32(base.wrapping_add(i * 4));
                    self.reg[reg] = val;
                    if reg == reg::PC {
                        let new_t = val.get_bit(0);
                        let mask = 1 << cpsr::T;
                        self.reg[reg::CPSR] = (cpsr & !mask) | (new_t << cpsr::T);
                        self.reg[reg::PC] = val & if new_t == 0 { !3u32 } else { !1u32 };
                    }
                    rem -= 1 << reg;
                }
                self.reg[reg::SP] = base.wrapping_add(total * 4);
            }
            ThumbOp::Stmia => {
                let rb = inst.extract(8, 3) as Reg;
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones();
                let base = self.reg[rb];
                self.reg[rb] = base.wrapping_add(total * 4);
                let mut rem = rlist;
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    let val = if i == 0 && reg == rb { base } else { self.reg[reg] };
                    mmu.w32(base.wrapping_add(i * 4), val);
                    rem -= 1 << reg;
                }
            }
            ThumbOp::Ldmia => {
                let rb = inst.extract(8, 3) as Reg;
                let rlist = inst.extract(0, 8);
                let total = rlist.count_ones();
                let base = self.reg[rb];
                self.reg[rb] = base.wrapping_add(total * 4);
                let mut rem = rlist;
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    self.reg[reg] = mmu.r32(base.wrapping_add(i * 4));
                    rem -= 1 << reg;
                }
            }
            ThumbOp::CondBranch => {
                let cond = inst.extract(8, 4);
                let offset = inst.extract(0, 8) as i8 as u32;
                if cond_met(cond, cpsr) {
                    self.reg[reg::PC] = pc.wrapping_add(4).wrapping_add(offset << 1);
                }
            }
            ThumbOp::Swi => {
                self.pending_svc_imm = Some(inst & 0xff);
                self.exception(Exception::Software);
            }
            ThumbOp::Branch => {
                let offset = (inst.extract(0, 11) << 1).sign_extend(12);
                self.reg[reg::PC] = pc.wrapping_add(4).wrapping_add(offset);
            }
            ThumbOp::LongBranch => {
                let inst2 = mmu.r16(pc.wrapping_add(2)) as u32;
                let offset_hi = inst.extract(0, 11);
                let offset_lo = inst2.extract(0, 11);
                let lr = pc.wrapping_add(4).wrapping_add((offset_hi << 12).sign_extend(23));
                if inst2.mask_match(0xf800, 0xf800) {
                    self.reg[reg::PC] = lr.wrapping_add(offset_lo << 1);
                    self.reg[reg::LR] = pc.wrapping_add(4) | 1;
                } else if inst2.mask_match(0xf801, 0xe800) {
                    self.reg[reg::PC] = lr.wrapping_add(offset_lo << 1) & !3;
                    self.reg[reg::LR] = pc.wrapping_add(4) | 1;
                    let mask = 1 << cpsr::T;
                    self.reg[reg::CPSR] &= !mask;
                } else {
                    return false;
                }
            }
            ThumbOp::Nop => {}
            ThumbOp::Undefined => return false,
        }

        true
    }

    // The function item is monomorphized, not a function pointer or a runtime
    // decoder switch. Tests can exercise both classifiers through the exact
    // same instruction implementation without adding hot-path dispatch.
    #[allow(dead_code)]
    #[inline]
    fn execute_thumb_with_decoder(
        &mut self,
        mmu: &mut impl Memory,
        decode: impl FnOnce(u16) -> Instruction,
    ) -> bool {
        let pc = self.reg[reg::PC];
        let inst = mmu.r16(pc) as u32;
        let inst_type = decode(inst as u16);
        if self.sample_classes {
            self.class_counts_thumb[inst_type as usize] += 1;
        }
        let cpsr = self.reg[reg::CPSR];
        let c = cpsr.get_bit(cpsr::C);
        let v = cpsr.get_bit(cpsr::V);

        #[cfg(not(feature = "advanced_disasm"))]
        {
            trace!("THM: pc: {:#010x}, inst: {:#06x}", pc, inst);
            trace!("Instruction: {:?}", inst_type);
        }
        #[cfg(feature = "advanced_disasm")]
        {
            if log_enabled!(log::Level::Trace) {
                let cs = self.cs.as_mut().unwrap();
                cs.set_mode(capstone::Mode::Thumb).unwrap();
                if let Ok(inst) = cs.disasm_count(&inst.to_le_bytes(), pc as u64, 1) {
                    let s = format!("{}", inst);
                    trace!("{}", s.trim());
                } else {
                    trace!("failed to disasm instruction");
                }
            }
        }

        self.reg[reg::PC] = self.reg[reg::PC].wrapping_add(2);

        macro_rules! set_flags {
            ($res: expr , $new_v: expr , $new_c: expr) => {
                let new_z = ($res == 0) as u32;
                let new_n = u32::is_neg($res) as u32;
                let new_flags = build_flags($new_v, $new_c, new_z, new_n);
                self.reg[reg::CPSR] = self.reg[reg::CPSR].set_bit(28, 4, new_flags);
            };
        }

        use self::Instruction::*;
        match inst_type {
            Shifted => {
                let op = inst.extract(11, 2);
                let shift = inst.extract(6, 5);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let val = self.reg[rs];

                let (res, new_c) = if shift == 0 {
                    arg_shift0(val, op, c)
                } else {
                    arg_shift(val, shift, op)
                };

                self.reg[rd] = res;

                set_flags!(res, v, new_c);
            }
            AddSub => {
                let i = inst.get_bit(10);
                let op = inst.get_bit(9);

                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let rn = inst.extract(6, 3) as Reg;
                let val2 = if i == 0 { self.reg[rn] } else { rn as u32 };

                let (res, new_v, new_c) = match op {
                    0 => self.reg[rs].add_flags(val2, 0),
                    1 => self.reg[rs].sub_flags(val2, 0),
                    _ => unreachable!(),
                };

                self.reg[rd] = res;
                set_flags!(res, new_v, new_c);
            }
            ImmOp => {
                let op = inst.extract(11, 2);
                let rd = inst.extract(8, 3) as Reg;
                let imm = inst.extract(0, 8);

                let (res, new_v, new_c) = match op {
                    0 /* MOV */ => (imm, v, c),
                    1 /* CMP */ |
                    3 /* SUB */ => self.reg[rd].sub_flags(imm, 0),
                    2 /* ADD */ => self.reg[rd].add_flags(imm, 0),
                    _ => unreachable!(),
                };

                if op != 1 {
                    self.reg[rd] = res;
                }

                set_flags!(res, new_v, new_c);
            }
            AluOp => {
                let op = inst.extract(6, 4);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let vals = self.reg[rs];
                let vald = self.reg[rd];

                let (res, new_v, new_c) = match op {
                    0x0 /* AND */ |
                    0x8 /* TST */ => (vald & vals, v, c),
                    0x1 /* EOR */ => (vald ^ vals, v, c),
                    0x2 /* LSL */ |
                    0x3 /* LSR */ |
                    0x4 /* ASR */ |
                    0x7 /* ROR */ => {
                        let shift = vals & 0xff;
                        let (res, new_c) = if shift == 0 {
                            (vald, c)
                        } else {
                            let shift_type = ((op >> 1) & 2) | (op & 1);
                            arg_shift(vald, shift, shift_type)
                        };
                        (res, v, new_c)
                    },
                    0x5 /* ADC */ => vald.add_flags(vals, c),
                    0x6 /* SBC */ => vald.sub_flags(vals, 1-c),
                    0x9 /* NEG */ => 0.sub_flags(vals, 0),
                    0xA /* CMP */ => vald.sub_flags(vals, 0),
                    0xB /* CMN */ => vald.add_flags(vals, 0),
                    0xC /* ORR */ => (vald | vals, v, c),
                    0xD /* MUL */ => (vald.wrapping_mul(vals), v, c),
                    0xE /* BIC */ => (vald & !vals, v, c),
                    0xF /* MVN */ => (!vals, v, c),
                    _ => unreachable!(),
                };

                match op {
                    0x8 | 0xA | 0xB => (),
                    _ => self.reg[rd] = res,
                };

                set_flags!(res, new_v, new_c);
            }
            HiRegBx => {
                let op = inst.extract(8, 2);
                let hd = inst.get_bit(7);
                let hs = inst.get_bit(6);
                let rs = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let crs = ((hs * 8) as Reg) + rs;
                let crd = ((hd * 8) as Reg) + rd;

                let vals = self.reg[crs].wrapping_add(((crs == reg::PC) as u32) * 2);
                let vald = self.reg[crd].wrapping_add(((crd == reg::PC) as u32) * 2);

                match op {
                    0 /* ADD */ => self.reg[crd] = vald.wrapping_add(vals),
                    1 /* CMP */ => {
                        let (res, new_v, new_c) = vald.sub_flags(vals, 0);
                        set_flags!(res, new_v, new_c);
                    },
                    2 /* MOV */ => self.reg[crd] = vals,
                    3 /* BX or BLX */ => {
                        let new_t = vals.get_bit( 0);
                        let mask: u32 = if new_t == 0 { !3 } else { !1 };

                        self.reg[reg::PC] = vals & mask;

                        let cpsr_mask = 1 << cpsr::T;
                        self.reg[reg::CPSR] = (cpsr & !cpsr_mask) | (new_t << cpsr::T);
                        if hd == 1 {
                            self.reg[reg::LR] = pc.wrapping_add(2) | 1;
                        }
                    },
                    _ => unreachable!(),
                };
                if crd == reg::PC {
                    self.reg[reg::PC] &= !1;
                }
            }
            PcLoad => {
                let rd = inst.extract(8, 3) as Reg;
                let offset = inst.extract(0, 8);

                let addr = self.reg[reg::PC].wrapping_add(2).wrapping_add(offset * 4) & !3;

                self.reg[rd] = mmu.r32(addr);
            }
            SingleXferR => {
                let l = inst.get_bit(11);
                let b = inst.get_bit(10);

                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let offset = self.reg[ro];
                let addr = self.reg[rb].wrapping_add(offset);
                match (l, b) {
                    (0, 0) => {
                        let v = self.reg[rd];
                        mmu.w32(addr, v)
                    }
                    (0, 1) => {
                        let v = self.reg[rd];
                        mmu.w8(addr, v as u8)
                    }
                    (1, 0) => self.reg[rd] = mmu.r32(addr),
                    (1, 1) => self.reg[rd] = mmu.r8(addr) as u32,
                    _ => unreachable!(),
                };
            }
            HwSgnXfer => {
                let h = inst.get_bit(11);
                let s = inst.get_bit(10);

                let ro = inst.extract(6, 3) as Reg;
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let offset = self.reg[ro];
                let addr = self.reg[rb].wrapping_add(offset);

                match (s, h) {
                    (0, 0) => mmu.w16(addr & !1, self.reg[rd] as u16),
                    (0, 1) => self.reg[rd] = mmu.r16(addr & !1) as u32,
                    (1, 0) => self.reg[rd] = mmu.r8(addr) as i8 as u32,
                    (1, 1) => self.reg[rd] = mmu.r16(addr & !1) as i16 as u32,
                    _ => unreachable!(),
                }
            }
            SingleXferI => {
                let l = inst.get_bit(11);
                let b = inst.get_bit(12);

                let offset = inst.extract(6, 5);
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                if b == 0 {
                    let addr = self.reg[rb].wrapping_add(offset * 4);
                    if l == 0 {
                        let val = self.reg[rd];
                        mmu.w32(addr, val);
                    } else {
                        self.reg[rd] = mmu.r32(addr);
                    }
                } else {
                    let addr = self.reg[rb].wrapping_add(offset);
                    if l == 0 {
                        mmu.w8(addr, self.reg[rd] as u8);
                    } else {
                        self.reg[rd] = mmu.r8(addr) as u32;
                    }
                }
            }
            HwXferI => {
                let l = inst.get_bit(11);

                let offset = inst.extract(6, 5);
                let rb = inst.extract(3, 3) as Reg;
                let rd = inst.extract(0, 3) as Reg;

                let addr = self.reg[rb].wrapping_add(offset * 2) & !1;
                if l == 0 {
                    mmu.w16(addr, self.reg[rd] as u16);
                } else {
                    self.reg[rd] = mmu.r16(addr) as u32;
                }
            }
            SpXfer => {
                let l = inst.get_bit(11);

                let rd = inst.extract(8, 3) as Reg;
                let offset = inst.extract(0, 8) * 4;

                let addr = self.reg[reg::SP].wrapping_add(offset);

                if l == 0 {
                    let val = self.reg[rd];
                    mmu.w32(addr, val);
                } else {
                    self.reg[rd] = mmu.r32(addr);
                }
            }
            LoadAddr => {
                let s = inst.get_bit(11);
                let rd = inst.extract(8, 3) as Reg;
                let imm = inst.extract(0, 8);

                let base = if s == 0 {
                    self.reg[reg::PC].wrapping_add(2) & !2
                } else {
                    self.reg[reg::SP]
                };

                self.reg[rd] = base.wrapping_add(imm * 4);
            }
            SpAdd => {
                let s = inst.get_bit(7);
                let imm = inst.extract(0, 7) * 4;

                let sp = self.reg[reg::SP];

                self.reg[reg::SP] = if s == 0 {
                    sp.wrapping_add(imm)
                } else {
                    sp.wrapping_sub(imm)
                };
            }
            PushPop => {
                let l = inst.get_bit(11);
                let r = inst.get_bit(8);

                let rlist = inst.extract(0, 8);

                let total = rlist.count_ones() + r;

                let base = self.reg[reg::SP];
                let post_addr = if l == 0 {
                    base.wrapping_sub(total * 4)
                } else {
                    base.wrapping_add(total * 4)
                };

                let addr = if l == 0 { post_addr } else { base };

                let mut rem = rlist
                    | if r == 1 {
                        1 << (if l == 0 { reg::LR } else { reg::PC })
                    } else {
                        0
                    };

                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    let idx_addr = addr.wrapping_add(i * 4);
                    if l == 0 {
                        let val = self.reg[reg];
                        mmu.w32(idx_addr, val);
                    } else {
                        let val = mmu.r32(idx_addr);
                        self.reg[reg] = val;

                        if reg == reg::PC {
                            // change mode
                            let new_t = val.get_bit(0);
                            let mask = 1 << cpsr::T;
                            self.reg[reg::CPSR] = (cpsr & !mask) | (new_t << cpsr::T);
                            self.reg[reg::PC] = val & if new_t == 0 { !3u32 } else { !1u32 };
                        }
                    }

                    rem -= 1 << reg;
                }

                self.reg[reg::SP] = post_addr;
            }
            BlockXfer => {
                let l = inst.get_bit(11);
                let rb = inst.extract(8, 3) as Reg;

                let rlist = inst.extract(0, 8);

                let total = rlist.count_ones();

                let base = self.reg[rb];
                // FIXME: if rlist is empty weird stuff happens
                self.reg[rb] = base.wrapping_add(total * 4);

                let mut rem = rlist;
                for i in 0..total {
                    let reg = rem.trailing_zeros() as Reg;
                    let idx_addr = base.wrapping_add(i * 4);

                    if l == 0 {
                        let val = if i == 0 && reg == rb {
                            base
                        } else {
                            self.reg[reg]
                        };
                        mmu.w32(idx_addr, val);
                    } else {
                        self.reg[reg] = mmu.r32(idx_addr);
                    }

                    rem -= 1 << reg;
                }
            }
            CondBranch => {
                let cond = inst.extract(8, 4);
                let offset = inst.extract(0, 8) as i8 as u32;

                if cond_met(cond, cpsr) {
                    self.reg[reg::PC] = pc.wrapping_add(4).wrapping_add(offset << 1);
                }
            }
            SoftwareInt => {
                self.pending_svc_imm = Some(inst & 0xff);
                self.exception(Exception::Software);
            }
            Branch => {
                let offset = (inst.extract(0, 11) << 1).sign_extend(12);

                self.reg[reg::PC] = pc.wrapping_add(4).wrapping_add(offset);
            }
            LongBranch => {
                let inst2 = mmu.r16(pc.wrapping_add(2)) as u32;
                let offset_hi = inst.extract(0, 11);
                let offset_lo = inst2.extract(0, 11);
                let lr = pc
                    .wrapping_add(4)
                    .wrapping_add((offset_hi << 12).sign_extend(23));

                if inst2.mask_match(0xf800, 0xf800) {
                    self.reg[reg::PC] = lr.wrapping_add(offset_lo << 1);
                    self.reg[reg::LR] = pc.wrapping_add(4) | 1;
                } else if inst2.mask_match(0xf801, 0xe800) {
                    self.reg[reg::PC] = lr.wrapping_add(offset_lo << 1) & !3;
                    self.reg[reg::LR] = pc.wrapping_add(4) | 1;

                    let mask = 1 << cpsr::T;
                    self.reg[reg::CPSR] &= !mask;
                } else {
                    return false;
                }
            }
            Nop => {}
            Undefined => return false,
        };

        true
    }
}

#[cfg(test)]
#[path = "thumb_decode_tests.rs"]
mod decode_tests;

#[cfg(test)]
mod test {
    use super::*;
    use crate::{ExampleMem, Mode};

    #[test]
    #[rustfmt::skip]
    fn test_decode() {
        use super::Instruction::*;

        macro_rules! check (
            ($inst: expr, $val: expr) => {
                assert_eq!($inst, Instruction::decode($val));
            }
        );
        check!(Shifted,     0x0fb4);
        check!(AddSub,      0x1c0a);
        check!(ImmOp,       0x200a);
        check!(AluOp,       0x4042);
        check!(HiRegBx,     0x466c);
        check!(PcLoad,      0x4d00);
        check!(SingleXferR, 0x5045);
        check!(HwSgnXfer,   0x5fb9);
        check!(SingleXferI, 0x7078);
        check!(HwXferI,     0x80b9);
        check!(SpXfer,      0x9102);
        check!(LoadAddr,    0xa001);
        check!(SpAdd,       0xb082);
        check!(PushPop,     0xb407);
        check!(BlockXfer,   0xc103);
        check!(CondBranch,  0xd1fb);
        check!(Branch,      0xe002);
        check!(LongBranch,  0xf801);
        check!(Nop,          0xbf00);
        check!(Undefined,   0xe800);
    }

    #[test]
    fn nop_hint() {
        let mut mmu = ExampleMem::new_with_data(&[0x00, 0xbf]);
        let mut cpu = Cpu::new();

        cpu.reg_set(Mode::User, reg::PC, 0x00);
        cpu.reg_set(
            Mode::User,
            reg::CPSR,
            (0xd3 & !(1 << cpsr::T)) | (1 << cpsr::T),
        );

        assert!(cpu.step(&mut mmu));
        assert_eq!(cpu.reg_get(Mode::User, reg::PC), 0x02);
    }

    macro_rules! emutest {
        ($name:ident, $mem_checks: expr) => {
            #[test]
            fn $name() {
                let prog = include_bytes!(concat!("../tests/data/", stringify!($name), ".bin"));
                let mut mmu = ExampleMem::new_with_data(prog);
                let mut cpu = Cpu::new();

                // Start at 0, with a stack pointer, and in thumb mode
                cpu.reg_set(Mode::User, reg::PC, 0x00);
                cpu.reg_set(Mode::User, reg::SP, 0x200);
                cpu.reg_set(Mode::User, reg::CPSR, 0x10);

                // set thumb mode
                let mask = 1u32 << cpsr::T;
                let cpsr = cpu.reg[reg::CPSR];
                cpu.reg[reg::CPSR] = (cpsr & !mask) | mask;

                while cpu.step(&mut mmu) {}

                for &(addr, val) in ($mem_checks).iter() {
                    assert_eq!(val, mmu.r32(addr), "addr: {:#010x}", addr);
                }
            }
        };
    }

    emutest!(
        emutest_thm0,
        [
            (0x1ec, 10),
            (0x1f0, 15),
            (0x1f4, 5),
            (0x1f8, 60),
            (0x1fc, 0x200),
        ]
    );
    emutest!(emutest_thm1, [(0x200, 0xdead_beef)]);
    emutest!(
        emutest_thm2,
        [(0x200, 0xff00), (0x204, 0xff80), (0x208, 0x7fff_ff80)]
    );
    emutest!(emutest_thm3, [(0x1f8, 8), (0x1fc, 0x200), (0x200, 64)]);
    emutest!(emutest_thm4, [(0x200, 4), (0x204, 5)]);
    emutest!(emutest_thm5, [(0x200, 10), (0x204, 83)]);
    emutest!(emutest_thm6, [(0x1fc, 0)]);
    emutest!(emutest_thm7, [(0x1fc, 0xff)]);
    emutest!(emutest_thm8, [(0x1fc, 0x0123_4567)]);
    emutest!(emutest_thm9, [(0x200, 11), (0x204, 22)]);
    emutest!(emutest_thm10, [(0x1fc, 0x55)]);
    emutest!(emutest_thm11, [(0x200, 11), (0x204, 22)]);
}
