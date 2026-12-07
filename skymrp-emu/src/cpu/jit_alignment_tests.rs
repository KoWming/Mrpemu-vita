// Included inside jit.rs::tests so these regressions use the independent
// ARMv7 transfer model in execute_emitted_native_words, not the guest's
// ARMv5 AlignmentWrapper for native loads/stores.
mod alignment_regressions {
    use super::*;

    const DATA: u32 = 0x4000;
    const BYTES: [u8; 12] = [0x11, 0x80, 0x33, 0x84, 0x55, 0xaa, 0xfe, 0xdd, 0x99, 0x66, 0xbb, 0xcc];

    // A guest sequence can span multiple fixed-capacity native images. Keep
    // checking every emitted image, including the final guest instruction, rather
    // than coupling semantic regressions to the emitter's current image density.
    pub(super) fn execute_arm_sequence(
        native_mem: &mut Memory,
        oracle_mem: &mut Memory,
        native: &mut CpuContext,
        oracle: &mut CpuContext,
        start: u32,
        instruction_count: usize,
    ) {
        let mut executed = 0;
        while executed < instruction_count {
            let pc = start + executed as u32 * 4;
            assert_eq!(native.regs[15], pc, "guest sequence left before its final instruction");
            assert_eq!(oracle.regs[15], pc);
            let block = JitCompiler::compile_block(native_mem, pc, instruction_count - executed).unwrap();
            let count = block.instruction_count();
            assert!(count > 0 && count <= instruction_count - executed);
            assert!(block.writes_pc(), "each native image must publish its successor PC");
            assert!(!block.is_loop(), "this helper exercises finite straight-line/forward-branch sequences");
            TEST_MEM_BASE.with(|p| p.set(oracle_mem.raw_data_ptr_mut()));
            oracle_execute(oracle, &block).unwrap();
            oracle.ticks_remaining = oracle.ticks_remaining.saturating_sub(count as u32);
            TEST_MEM_BASE.with(|p| p.set(std::ptr::null_mut()));
            execute_emitted_native_words(native_mem, native, &block);
            assert_eq!(native.regs, oracle.regs, "guest registers after image at {pc:#x}");
            assert_eq!(native.cpsr & 0xf800_0020, oracle.cpsr & 0xf800_0020, "NZCVQ/T after image at {pc:#x}");
            assert_eq!(native.ticks_remaining, oracle.ticks_remaining, "ticks after image at {pc:#x}");
            executed += count;
        }
        assert_eq!(executed, instruction_count, "the entire guest sequence must execute");
    }

    fn initial(thumb: bool) -> CpuContext {
        let mut ctx = CpuContext { cpsr: 0xb800_0010 | if thumb { 0x20 } else { 0 }, ticks_remaining: 100, ..Default::default() };
        for i in 0..15 { ctx.regs[i] = 0x1020_3040u32.wrapping_add(i as u32 * 0x1111); }
        ctx
    }

    fn seed(mem: &mut Memory) {
        for (i, byte) in BYTES.into_iter().enumerate() {
            mem.write(MutPtr::from_bits(DATA - 4 + i as u32), byte);
        }
        mem.write(MutPtr::from_bits(0), 0x4433_2211u32);
        mem.write(MutPtr::from_bits(LINEAR_MEMORY_SIZE - 4), 0xaabb_ccddu32);
    }

    fn compare(arm: &[u32], thumb: &[u16], mut ctx: CpuContext) -> CpuContext {
        let mut native_mem = Memory::new();
        let mut oracle_mem = Memory::new();
        seed(&mut native_mem);
        seed(&mut oracle_mem);
        let pc = 0x1000;
        for mem in [&mut native_mem, &mut oracle_mem] {
            for (i, &word) in arm.iter().enumerate() {
                mem.write(MutPtr::from_bits(pc + i as u32 * 4), word);
            }
            for (i, &halfword) in thumb.iter().enumerate() {
                mem.write(MutPtr::from_bits(pc + i as u32 * 2), halfword);
            }
        }
        let block = if thumb.is_empty() {
            JitCompiler::compile_block(&native_mem, pc, arm.len()).unwrap()
        } else {
            JitCompiler::compile_thumb_block(&native_mem, pc, thumb.len()).unwrap()
        };
        assert_eq!(block.instruction_count(), arm.len().max(thumb.len()), "regression must execute the complete test block");
        ctx.regs[15] = pc;
        let mut oracle = ctx;
        TEST_MEM_BASE.with(|p| p.set(oracle_mem.raw_data_ptr_mut()));
        oracle_execute(&mut oracle, &block).unwrap();
        // oracle_execute accounts ticks for loops itself, but not straight-line
        // snapshots. The native epilogue always charges those guest instructions.
        if !block.is_loop() {
            oracle.ticks_remaining = oracle.ticks_remaining.saturating_sub(block.instruction_count() as u32);
        }
        TEST_MEM_BASE.with(|p| p.set(std::ptr::null_mut()));
        execute_emitted_native_words(&mut native_mem, &mut ctx, &block);
        assert_eq!(ctx.regs, oracle.regs, "guest registers differ for ARM={arm:08x?} Thumb={thumb:04x?}");
        assert_eq!(ctx.cpsr & 0xf800_0020, oracle.cpsr & 0xf800_0020, "NZCVQ/T changed across alignment lowering");
        assert_eq!(ctx.ticks_remaining, oracle.ticks_remaining);
        for (start, len) in [(0, 8), (DATA - 8, 24), (LINEAR_MEMORY_SIZE - 8, 8)] {
            for addr in start..start + len {
                assert_eq!(native_mem.read::<u8, false>(ConstPtr::from_bits(addr)),
                    oracle_mem.read::<u8, false>(ConstPtr::from_bits(addr)), "memory differs at {addr:#x}");
            }
        }
        ctx
    }

    #[test]
    fn alignment_arm_word_immediate_register_special_base_and_alias_match_guest() {
        for residue in 0..4 {
            for rn in [0u32, 1, 10, 11, 12, 13, 14] {
                let mut ctx = initial(false);
                ctx.regs[rn as usize] = DATA + residue;
                compare(&[0xe590_0000 | (rn << 16), 0xe1a0_9009], &[], ctx); // LDR r0,[Rn]; MOV r9,r9
            }
            // Both signs, split imm12 encoding, and register LSL/ASR offsets.
            for (word, base, rm) in [
                (0xe591_0123, DATA + residue - 0x123, 0),
                (0xe511_0123, DATA + residue + 0x123, 0),
                (0xe791_0102, DATA + residue - 16, 4),
                (0xe791_0142, DATA + residue + 4, 0xffff_fff0),
            ] {
                let mut ctx = initial(false);
                ctx.regs[1] = base;
                ctx.regs[2] = rm;
                compare(&[word, 0xe1a0_9009], &[], ctx);
            }
        }
    }

    #[test]
    fn alignment_arm_stores_and_signed_halfwords_match_guest() {
        for residue in 0..4 {
            for word in [0xe581_0000, 0xe781_0002, 0xe1c1_00b0, 0xe181_00b2,
                         0xe1d1_00b0, 0xe1d1_00f0, 0xe191_00b2, 0xe191_00f2,
                         0xe1d1_00d0, 0xe5c1_0000] {
                let mut ctx = initial(false);
                ctx.regs[0] = 0x7654_3210;
                ctx.regs[1] = DATA + residue;
                ctx.regs[2] = 0;
                compare(&[word, 0xe1a0_9009], &[], ctx);
            }
        }
    }

    #[test]
    fn alignment_thumb_word_halfword_register_immediate_and_sp_match_guest() {
        for residue in 0..4 {
            for hw in [0x6808, 0x6008, 0x5888, 0x5088, 0x8808, 0x8008,
                       0x5a88, 0x5288, 0x5e88, 0x5688, 0x9800, 0x9000] {
                let mut ctx = initial(true);
                ctx.regs[0] = 0x7654_3210;
                ctx.regs[1] = DATA + residue;
                ctx.regs[2] = 0;
                ctx.regs[13] = DATA + residue;
                compare(&[], &[hw, 0x46c0], ctx); // second instruction leaves NZCVQ live
            }
        }
    }

    #[test]
    fn alignment_flags_conditions_and_dead_flag_elimination_match_guest() {
        for flags in [0, 0xf800_0000] {
            for cond in [0, 1, 2, 3] {
                let mut ctx = initial(false);
                ctx.cpsr = flags | 0x10;
                ctx.regs[1] = DATA + 3;
                compare(&[(cond << 28) | 0x0591_0000, 0xe2a3_3000], &[], ctx); // conditional LDR; ADC observes incoming C
                compare(&[(cond << 28) | 0x0581_0000, 0xe2a3_3000], &[], ctx); // conditional STR
            }
        }
        let mut ctx = initial(false);
        ctx.regs[1] = DATA + 1;
        // An unconditional CMP kills incoming NZCV, allowing the alignment check to omit MRS/MSR.
        compare(&[0xe591_0000, 0xe350_0000], &[], ctx);
        let mut ctx = initial(true);
        ctx.regs[1] = DATA + 3;
        compare(&[], &[0x6808, 0x2800], ctx);
    }

    #[test]
    fn alignment_end_of_ram_oob_and_wrapping_effective_addresses_match_guest() {
        for addr in [LINEAR_MEMORY_SIZE - 4, LINEAR_MEMORY_SIZE - 3, LINEAR_MEMORY_SIZE - 2,
                     LINEAR_MEMORY_SIZE - 1, LINEAR_MEMORY_SIZE, 0xffff_fffd, 0xffff_ffff] {
            for word in [0xe591_0000, 0xe581_0000, 0xe1d1_00b0, 0xe1c1_00b0, 0xe1d1_00f0] {
                let mut ctx = initial(false);
                ctx.regs[0] = 0x1357_9bdf;
                ctx.regs[1] = addr;
                compare(&[word, 0xe1a0_9009], &[], ctx);
            }
        }
        for (word, base) in [(0xe591_0001, 0xffff_ffff), (0xe511_0001, 0)] {
            let mut ctx = initial(false);
            ctx.regs[1] = base;
            compare(&[word, 0xe1a0_9009], &[], ctx);
        }
    }

    #[test]
    fn alignment_pc_relative_low_high_byte_and_conditional_loads_match_guest() {
        for pc in [0x100u32, 0x5000] {
            for residue in 0..4 {
                for is_byte in [false, true] {
                    for cond in [0u32, 1, 14] {
                        let mut mem = Memory::new();
                        let mut oracle_mem = Memory::new();
                        let target = pc + 0x200 + residue;
                        let word = (cond << 28) | 0x059f_0000 | ((is_byte as u32) << 22) | (target - pc - 8);
                        for m in [&mut mem, &mut oracle_mem] {
                            m.write(MutPtr::from_bits(pc), word);
                            m.write(MutPtr::from_bits(pc + 4), 0xe1a0_9009u32);
                            m.write(MutPtr::from_bits(target & !3), 0x8433_8011u32);
                            m.write(MutPtr::from_bits((target & !3) + 4), 0x6655_aaccu32);
                        }
                        let block = JitCompiler::compile_block(&mem, pc, 2).unwrap();
                        assert_eq!(block.instruction_count(), 2);
                        let mut ctx = initial(false);
                        ctx.regs[15] = pc;
                        let mut oracle = ctx;
                        TEST_MEM_BASE.with(|p| p.set(oracle_mem.raw_data_ptr_mut()));
                        oracle_execute(&mut oracle, &block).unwrap();
                        TEST_MEM_BASE.with(|p| p.set(std::ptr::null_mut()));
                        execute_emitted_native_words(&mut mem, &mut ctx, &block);
                        assert_eq!(ctx.regs, oracle.regs, "PC-relative target={target:#x} byte={is_byte} cond={cond}");
                        assert_eq!(ctx.cpsr & 0xf800_0020, oracle.cpsr & 0xf800_0020);
                    }
                }
            }
        }
        // Thumb literal targets are architecturally word-aligned even at PC%4 == 2.
        for pc in [0x2000u32, 0x2002] {
            let mut mem = Memory::new();
            mem.write(MutPtr::from_bits(pc), 0x4801u16); // LDR r0,[PC,#4]
            mem.write(MutPtr::from_bits(pc + 2), 0x46c0u16);
            let target = ((pc + 4) & !3) + 4;
            mem.write(MutPtr::from_bits(target), 0x8433_8011u32);
            let block = JitCompiler::compile_thumb_block(&mem, pc, 2).unwrap();
            let mut ctx = initial(true);
            ctx.regs[15] = pc;
            execute_emitted_native_words(&mut mem, &mut ctx, &block);
            assert_eq!(ctx.regs[0], 0x8433_8011);
            assert_eq!(ctx.cpsr, initial(true).cpsr);
        }
    }
}
