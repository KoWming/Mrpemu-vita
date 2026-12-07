//! Bounded, page-dirty-validated block scheduler with L2-resident native burst dispatch.
use super::{CpuContext, JitBlock, JitCompiler, MAX_NATIVE_WORDS};
use crate::mem::{
    CodeCoverageBitmap, Memory, CODE_LINE_FLAGS_BYTES, LINEAR_MEMORY_SIZE, PAGE_SIZE,
    SMC_BUCKET_COUNT,
};

const HOT_MIXED_PAGE_WORDS: usize = ((LINEAR_MEMORY_SIZE / PAGE_SIZE) as usize).div_ceil(64);
const FALSE_SMC_TRACKER_SLOTS: usize = 64;
const FALSE_SMC_QUARANTINE_THRESHOLD: u8 = 3;
const MAX_HOT_MIXED_LINES: usize = 256;

pub(super) const CACHE_SETS: usize = 2048;
pub(super) const CACHE_WAYS: usize = 8;
pub(super) const CACHE_SLOTS: usize = CACHE_SETS * CACHE_WAYS; // 16,384 slots * 512B = exact 8.00 MiB VM (32B aligned)
pub(super) const SLOT_BYTES: usize = MAX_NATIVE_WORDS * 4;
pub(super) const FAST_TABLE_SIZE: usize = 16384; // 16,384 * 8 B = 128 KiB L2-resident direct table
const NEG_CACHE_SIZE: usize = 16384;
const EMPTY_TAG: u32 = u32::MAX;
const MIN_BLOCK: usize = 2;
const MIN_THUMB_BLOCK: usize = 2;
const MAX_COMPILATIONS: u64 = 262_144;

/// Direct-mapped fast dispatch entry read by ARMv7 `skymrp_jit_execute_burst`.
/// Layout is fixed at 8 bytes (`tag` at +0, `code_ptr` at +4).
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(super) struct FastLookupEntry {
    pub tag: u32,
    /// On 32-bit Vita: VM executable address (`vm_base + slot * SLOT_BYTES`).
    /// On host test oracle: `slot as u32 + 1`.
    pub code_ptr: u32,
}

impl FastLookupEntry {
    const EMPTY: Self = Self { tag: EMPTY_TAG, code_ptr: 0 };
}

#[cfg(any(test, all(target_os = "vita", target_arch = "arm")))]
#[path = "jit_native.rs"]
mod native;

#[derive(Default)]
struct Stats {
    instructions: u64, blocks: u64, hits: u64, compiled: u64,
    mismatch: u64, replaced: u64, bursts: u64, chained_blocks: u64, smc_exits: u64,
    fallback_budget: u64, fallback_mode: u64,
    fallback_sampled: u64, fallback_short: u64, fallback_cutoff: u64,
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_NATIVE_LOCKSTEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(target_os = "vita", target_arch = "arm", not(test)))]
static SELFCHECK_PASSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) struct Engine {
    enabled: bool,
    error: Option<String>,
    selfcheck: &'static str,
    /// Packed tag per slot: `(pc & !1) | (is_thumb as u32)`, or `EMPTY_TAG`.
    /// 8 ways per set = 32 bytes (exact 1 Cortex-A9 L1 cache line) for fast lookup.
    tags: Vec<u32>,
    /// Per-slot `Memory::code_epoch()` when this slot's bytes were last verified.
    validated_epoch: Vec<u32>,
    /// Per-set round-robin victim cursor (0..CACHE_WAYS).
    next_victim: Vec<u8>,
    slots: Vec<Option<JitBlock>>,
    /// Direct-mapped fast lookup table for zero-trampoline native multi-block burst dispatch.
    fast_table: Vec<FastLookupEntry>,
    /// Last observed `Memory::code_epoch()`; mismatch invalidates `fast_table` cleanly.
    last_code_epoch: u32,
    /// Separate negative cache keyed by `(tag, first_word)` so ARM/Thumb never alias.
    negative_cache: Vec<Option<(u32, u32)>>,
    /// Exact two-level (4 KiB L1 + 32 B L2) coverage bitmap of currently cached JIT blocks.
    code_coverage: CodeCoverageBitmap,
    /// Per-bucket (`0..SMC_BUCKET_COUNT`) list of live slot indices for O(1) SMC checks.
    smc_buckets: Vec<Vec<u16>>,
    /// Direct-mapped `(line_plus_1, count)` tracker for repeated false-positive SMC exits
    /// caused by a hot-written global/static variable sharing a 32-byte line with `.ext` code.
    false_smc_counts: [(u32, u8); FALSE_SMC_TRACKER_SLOTS],
    /// 4 KiB page summary bitmap for `hot_mixed_lines` so cache-miss checks stay O(1).
    hot_mixed_pages: [u64; HOT_MIXED_PAGE_WORDS],
    /// Quarantined 32-byte line indices (`addr >> 5`) excluded from JIT caching so their
    /// `code_line_flags` stay 0 permanently while preserving 100% SMC soundness.
    hot_mixed_lines: Vec<u32>,
    /// Number of currently occupied `slots` entries.
    active_blocks: u32,
    stats: Stats,
    #[cfg(all(target_os = "vita", target_arch = "arm"))]
    native: Option<native::Native>,
    // This is not a native mock: it runs the independent interpreter only in
    // explicitly opted-in scheduling tests. Production host cannot enable it.
    #[cfg(test)]
    test_oracle: bool,
    #[cfg(test)]
    test_fail_install: bool,
}
impl Default for Engine {
    fn default() -> Self {
        Self {
            enabled: false,
            error: None,
            selfcheck: "not-run",
            tags: Vec::new(),
            validated_epoch: Vec::new(),
            next_victim: Vec::new(),
            slots: Vec::new(),
            fast_table: Vec::new(),
            last_code_epoch: 0,
            negative_cache: Vec::new(),
            code_coverage: CodeCoverageBitmap::new(),
            smc_buckets: Vec::new(),
            false_smc_counts: [(0, 0); FALSE_SMC_TRACKER_SLOTS],
            hot_mixed_pages: [0; HOT_MIXED_PAGE_WORDS],
            hot_mixed_lines: Vec::new(),
            active_blocks: 0,
            stats: Stats::default(),
            #[cfg(all(target_os = "vita", target_arch = "arm"))]
            native: None,
            #[cfg(test)]
            test_oracle: false,
            #[cfg(test)]
            test_fail_install: false,
        }
    }
}
impl Engine {
    pub(crate) fn enabled(&self) -> bool { self.enabled }

    #[inline(always)]
    fn make_tag(pc: u32, is_thumb: bool) -> u32 {
        (pc & !1) | u32::from(is_thumb)
    }

    #[inline(always)]
    pub(super) fn fast_index(tag: u32) -> usize {
        // Bijective Gray-like mix over 64 KiB ARM (`tag = 4w`) and 32 KiB Thumb (`tag = 2h | 1`).
        // Must match ARMv7 `.Ljit_dispatch`:
        //   `eor r12, r0, r0, lsr #1; eor r12, r12, r0, lsr #15; ubfx r12, r12, #1, #14`.
        let mixed = tag ^ (tag >> 1) ^ (tag >> 15);
        ((mixed >> 1) & (FAST_TABLE_SIZE as u32 - 1)) as usize
    }

    #[inline(always)]
    pub(super) fn set_index(pc: u32, is_thumb: bool) -> usize {
        // Mix higher PC bits into the 11-bit set index (2048 sets) so code regions
        // spaced by 4KB/16KB/32KB never alias onto the same set, and separate ARM from Thumb.
        let shifted = if is_thumb { pc >> 1 } else { pc >> 2 };
        let h = shifted ^ (shifted >> 11) ^ (shifted >> 22) ^ if is_thumb { 0x555 } else { 0 };
        (h as usize) & (CACHE_SETS - 1)
    }

    #[inline(always)]
    fn neg_index(pc: u32, is_thumb: bool) -> usize {
        let shifted = if is_thumb { pc >> 1 } else { pc >> 2 };
        let h = shifted ^ (shifted >> 14) ^ if is_thumb { 0x1555 } else { 0 };
        (h as usize) & (NEG_CACHE_SIZE - 1)
    }

    fn alloc_tables(&mut self) {
        self.tags = vec![EMPTY_TAG; CACHE_SLOTS];
        self.validated_epoch = vec![0; CACHE_SLOTS];
        self.next_victim = vec![0; CACHE_SETS];
        self.slots = (0..CACHE_SLOTS).map(|_| None).collect();
        self.fast_table = vec![FastLookupEntry::EMPTY; FAST_TABLE_SIZE];
        self.last_code_epoch = 0;
        self.negative_cache = vec![None; NEG_CACHE_SIZE];
        self.code_coverage.clear();
        self.smc_buckets = (0..SMC_BUCKET_COUNT).map(|_| Vec::new()).collect();
        self.false_smc_counts = [(0, 0); FALSE_SMC_TRACKER_SLOTS];
        self.hot_mixed_pages = [0; HOT_MIXED_PAGE_WORDS];
        self.hot_mixed_lines.clear();
        self.active_blocks = 0;
    }

    #[inline(always)]
    fn sync_code_epoch(&mut self, cur_epoch: u32) {
        if cur_epoch != self.last_code_epoch {
            self.fast_table.fill(FastLookupEntry::EMPTY);
            self.negative_cache.fill(None);
            self.last_code_epoch = cur_epoch;
        }
    }

    #[inline(always)]
    fn fast_code_ptr_for_slot(&self, slot: usize) -> u32 {
        #[cfg(test)]
        if self.test_oracle {
            return (slot as u32) + 1;
        }
        #[cfg(all(target_os = "vita", target_arch = "arm"))]
        if let Some(native) = &self.native {
            return native.slot_code_ptr(slot);
        }
        let _ = slot;
        0
    }

    #[inline(always)]
    fn register_fast_entry(&mut self, tag: u32, slot: usize) {
        let code_ptr = self.fast_code_ptr_for_slot(slot);
        if code_ptr != 0 {
            let idx = Self::fast_index(tag);
            self.fast_table[idx] = FastLookupEntry { tag, code_ptr };
        }
    }

    #[inline(always)]
    fn clear_fast_entry_if_tag(&mut self, tag: u32) {
        if tag != EMPTY_TAG && !self.fast_table.is_empty() {
            let idx = Self::fast_index(tag);
            if self.fast_table[idx].tag == tag {
                self.fast_table[idx] = FastLookupEntry::EMPTY;
            }
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) -> String {
        self.set_enabled_with_mem(enabled, None)
    }

    pub(crate) fn set_enabled_with_mem(&mut self, enabled: bool, scratch_mem: Option<&mut Memory>) -> String {
        #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
        let _ = scratch_mem;
        if !enabled {
            self.enabled = false;
            self.clear();
            #[cfg(all(target_os = "vita", target_arch = "arm"))]
            if let Some(native) = self.native.take() {
                if let Err(error) = native.release() { self.fail(error); }
            }
        } else if !self.enabled && self.error.is_none() {
            #[cfg(all(target_os = "vita", target_arch = "arm"))]
            match native::Native::allocate() {
                Ok(native) => { self.native = Some(native); self.enabled = true; }
                Err(error) => self.fail(error),
            }
            #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
            {
                #[cfg(test)]
                if TEST_NATIVE_LOCKSTEP.with(|c| c.get()) {
                    self.test_oracle = true;
                    self.enabled = true;
                    self.alloc_tables();
                    return self.report();
                }
                self.fail("native backend unavailable (requires ARM Vita)".into());
            }
            if self.enabled {
                self.alloc_tables();
                #[cfg(all(target_os = "vita", target_arch = "arm"))]
                {
                    #[cfg(not(test))]
                    let already_verified = SELFCHECK_PASSED.load(std::sync::atomic::Ordering::Acquire);
                    #[cfg(test)]
                    let already_verified = false;
                    if already_verified {
                        self.selfcheck = "cached-passed";
                    } else {
                        let stats = std::mem::take(&mut self.stats);
                        let result = self.native_selfcheck_in(scratch_mem);
                        self.clear();
                        self.stats = stats;
                        match result {
                            Ok(()) => {
                                #[cfg(not(test))]
                                SELFCHECK_PASSED.store(true, std::sync::atomic::Ordering::Release);
                                self.selfcheck = "passed";
                            }
                            Err(error) => { self.selfcheck = "FAILED"; self.fail(format!("native selfcheck: {error}")); }
                        }
                    }
                }
            }
        }
        self.report()
    }

    pub(crate) fn disable_on_error(&mut self, error: String) {
        self.fail(error);
    }

    fn fail(&mut self, error: String) {
        self.enabled = false;
        self.clear();
        self.error = Some(error);
        #[cfg(all(target_os = "vita", target_arch = "arm"))]
        if let Some(native) = self.native.take() {
            if let Err(cleanup) = native.release() {
                self.error.as_mut().unwrap().push_str(&format!("; {cleanup}"));
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.tags.fill(EMPTY_TAG);
        self.validated_epoch.fill(0);
        self.next_victim.fill(0);
        self.slots.iter_mut().for_each(|slot| *slot = None);
        self.fast_table.fill(FastLookupEntry::EMPTY);
        self.last_code_epoch = 0;
        self.negative_cache.fill(None);
        self.code_coverage.clear();
        for b in &mut self.smc_buckets {
            b.clear();
        }
        self.false_smc_counts = [(0, 0); FALSE_SMC_TRACKER_SLOTS];
        self.hot_mixed_pages = [0; HOT_MIXED_PAGE_WORDS];
        self.hot_mixed_lines.clear();
        self.active_blocks = 0;
    }

    #[inline(always)]
    fn pc_end_limit_for_compile(&self, pc: u32, max_bytes: u32) -> Option<u32> {
        if self.hot_mixed_lines.is_empty() {
            return Some(LINEAR_MEMORY_SIZE);
        }
        let start_page = (pc >> 12) as usize;
        let end_page = (pc.saturating_add(max_bytes).min(LINEAR_MEMORY_SIZE - 1) >> 12) as usize;
        let mut any_page = (self.hot_mixed_pages[start_page >> 6] & (1u64 << (start_page & 63))) != 0;
        if !any_page && end_page != start_page {
            any_page = (self.hot_mixed_pages[end_page >> 6] & (1u64 << (end_page & 63))) != 0;
        }
        if !any_page {
            return Some(LINEAR_MEMORY_SIZE);
        }
        let pc_line = pc >> 5;
        let mut limit = LINEAR_MEMORY_SIZE;
        for &mixed_line in &self.hot_mixed_lines {
            if mixed_line == pc_line {
                return None;
            }
            if mixed_line > pc_line {
                limit = limit.min(mixed_line << 5);
            }
        }
        Some(limit)
    }

    fn record_hot_mixed_line(&mut self, line: u32) {
        if self.hot_mixed_lines.contains(&line) || self.hot_mixed_lines.len() >= MAX_HOT_MIXED_LINES {
            return;
        }
        self.hot_mixed_lines.push(line);
        let page = (line >> 7) as usize;
        if (page >> 6) < HOT_MIXED_PAGE_WORDS {
            self.hot_mixed_pages[page >> 6] |= 1u64 << (page & 63);
        }
    }

    fn clear_hot_mixed_in_range(&mut self, start_address: u32, end_excl: u32) {
        if self.hot_mixed_lines.is_empty() || start_address >= end_excl {
            return;
        }
        let first_line = start_address >> 5;
        let last_line = (end_excl - 1) >> 5;
        let before = self.hot_mixed_lines.len();
        self.hot_mixed_lines
            .retain(|&line| line < first_line || line > last_line);
        if self.hot_mixed_lines.len() != before {
            self.hot_mixed_pages = [0; HOT_MIXED_PAGE_WORDS];
            for &line in &self.hot_mixed_lines {
                let page = (line >> 7) as usize;
                if (page >> 6) < HOT_MIXED_PAGE_WORDS {
                    self.hot_mixed_pages[page >> 6] |= 1u64 << (page & 63);
                }
            }
        }
    }

    fn index_slot_buckets(&mut self, slot: usize, start_pc: u32, byte_len: u32) {
        if byte_len == 0 || start_pc >= LINEAR_MEMORY_SIZE || self.smc_buckets.is_empty() {
            return;
        }
        let end_incl = start_pc.saturating_add(byte_len - 1).min(LINEAR_MEMORY_SIZE - 1);
        let first_line = (start_pc >> 5) as usize;
        let last_line = (end_incl >> 5) as usize;
        let slot_u16 = slot as u16;
        for line in first_line..=last_line {
            let bucket = &mut self.smc_buckets[line & (SMC_BUCKET_COUNT - 1)];
            if !bucket.contains(&slot_u16) {
                bucket.push(slot_u16);
            }
        }
    }

    fn remove_slot_buckets(&mut self, slot: usize, start_pc: u32, byte_len: u32) {
        if byte_len == 0 || start_pc >= LINEAR_MEMORY_SIZE || self.smc_buckets.is_empty() {
            return;
        }
        let end_incl = start_pc.saturating_add(byte_len - 1).min(LINEAR_MEMORY_SIZE - 1);
        let first_line = (start_pc >> 5) as usize;
        let last_line = (end_incl >> 5) as usize;
        let slot_u16 = slot as u16;
        for line in first_line..=last_line {
            let bucket = &mut self.smc_buckets[line & (SMC_BUCKET_COUNT - 1)];
            if let Some(pos) = bucket.iter().position(|&s| s == slot_u16) {
                bucket.swap_remove(pos);
            }
        }
    }

    fn rebuild_coverage_pages(&mut self, first_page: usize, last_page: usize, mut mem: Option<&mut Memory>) {
        self.code_coverage.clear_pages_range(first_page, last_page);
        if let Some(mem) = mem.as_deref_mut() {
            mem.clear_code_coverage_pages(first_page, last_page);
        }
        if self.active_blocks == 0 {
            return;
        }
        let range_start = (first_page as u32) << 12;
        let range_end = ((last_page as u32).saturating_add(1) << 12).min(LINEAR_MEMORY_SIZE);
        for block in self.slots.iter().flatten() {
            let bstart = block.guest_start_pc();
            let bend = block.guest_end_pc();
            if bstart < range_end && bend > range_start {
                let blen = block.guest_bytes().len() as u32;
                self.code_coverage.mark_range(bstart, blen);
                if let Some(mem) = mem.as_deref_mut() {
                    mem.mark_code_range(bstart, blen);
                }
            }
        }
    }

    /// Explicit cache flush (`mrc_clearCache`, `mr_testCom(9/800)`, `mr_testComC(800)`).
    /// Evicts blocks overlapping `[start_address, start_address + length)` and forces
    /// byte-verification (`validated_epoch = 0`) on all remaining slots so callers that
    /// pass a compressed/header length instead of the full decompressed `.ext` size can
    /// never execute stale native code while unchanged blocks stay compiled in VM memory.
    pub(crate) fn invalidate_range(&mut self, mut mem: Option<&mut Memory>, start_address: u32, length: usize) {
        if !self.enabled || self.slots.is_empty() {
            return;
        }
        if length == 0 {
            self.clear();
            if let Some(mem) = mem {
                mem.clear_code_pages();
            }
            return;
        }
        self.fast_table.fill(FastLookupEntry::EMPTY);
        self.negative_cache.fill(None);
        self.validated_epoch.fill(0);
        if start_address >= LINEAR_MEMORY_SIZE {
            return;
        }
        let size = length.min(u32::MAX as usize) as u32;
        let end = start_address.saturating_add(size).min(LINEAR_MEMORY_SIZE);
        self.clear_hot_mixed_in_range(start_address, end);
        let has_engine_code =
            self.active_blocks > 0 && self.code_coverage.has_code_in_range(start_address, size);
        if !has_engine_code {
            if let Some(mem) = mem.as_deref_mut() {
                if mem.has_code_in_range(start_address, size) {
                    let first_page = (start_address >> 12) as usize;
                    let last_page = ((end - 1) >> 12) as usize;
                    self.rebuild_coverage_pages(first_page, last_page, Some(mem));
                }
            }
            return;
        }
        let mut evicted = 0u32;
        let mut min_page = usize::MAX;
        let mut max_page = 0usize;
        for slot in 0..self.slots.len() {
            if self.tags[slot] != EMPTY_TAG {
                let evict_range = self.slots[slot].as_ref().and_then(|block| {
                    if block.guest_start_pc() < end && block.guest_end_pc() > start_address {
                        Some((block.guest_start_pc(), block.guest_bytes().len() as u32))
                    } else {
                        None
                    }
                });
                if let Some((bstart, blen)) = evict_range {
                    let bend = bstart.saturating_add(blen);
                    min_page = min_page.min((bstart >> 12) as usize);
                    max_page = max_page.max(((bend.saturating_sub(1)) >> 12) as usize);
                    self.remove_slot_buckets(slot, bstart, blen);
                    self.slots[slot] = None;
                    self.tags[slot] = EMPTY_TAG;
                    self.active_blocks = self.active_blocks.saturating_sub(1);
                    evicted += 1;
                }
            }
        }
        if evicted > 0 {
            let fp = min_page.min((start_address >> 12) as usize);
            let lp = max_page.max(((end - 1) >> 12) as usize);
            self.rebuild_coverage_pages(fp, lp, mem);
        }
    }

    /// Exact-range invalidation for host memory writes (`mr_memcpy`, `mr_memmove`, `mr_memset`,
    /// `mr_read`) and heap frees (`mr_free`). Uses the 32-byte line bitmap to skip non-code
    /// data writes in O(1) without flushing `fast_table` or scanning slots, and only evicts
    /// blocks whose exact guest byte range overlaps `[start_address, start_address + size)`.
    pub(crate) fn invalidate_written_range(
        &mut self,
        mut mem: Option<&mut Memory>,
        start_address: u32,
        size: u32,
    ) -> bool {
        if !self.enabled || size == 0 || start_address >= LINEAR_MEMORY_SIZE {
            return false;
        }
        let end = start_address.saturating_add(size).min(LINEAR_MEMORY_SIZE);
        self.clear_hot_mixed_in_range(start_address, end);
        let has_engine_code =
            self.active_blocks > 0 && self.code_coverage.has_code_in_range(start_address, size);
        if !has_engine_code {
            // If `mr_free` released pages whose `Memory::code_coverage` still holds stale marks
            // from previously victim-evicted blocks, scrub those pages so future data writes stop
            // bumping `code_epoch`.
            if let Some(mem) = mem.as_deref_mut() {
                if mem.has_code_in_range(start_address, size) {
                    let first_page = (start_address >> 12) as usize;
                    let last_page = ((end - 1) >> 12) as usize;
                    self.rebuild_coverage_pages(first_page, last_page, Some(mem));
                }
            }
            return false;
        }

        let mut evicted = 0u32;
        let mut min_page = usize::MAX;
        let mut max_page = 0usize;
        for slot in 0..self.slots.len() {
            if self.tags[slot] != EMPTY_TAG {
                let overlap_info = self.slots[slot].as_ref().and_then(|block| {
                    let bstart = block.guest_start_pc();
                    let bend = block.guest_end_pc();
                    if bstart < end && bend > start_address {
                        Some((
                            bstart,
                            block.guest_bytes().len() as u32,
                            (bstart >> 12) as usize,
                            (bend.saturating_sub(1) >> 12) as usize,
                        ))
                    } else {
                        None
                    }
                });
                if let Some((bstart, blen, b_first, b_last)) = overlap_info {
                    let old_tag = self.tags[slot];
                    self.clear_fast_entry_if_tag(old_tag);
                    self.remove_slot_buckets(slot, bstart, blen);
                    min_page = min_page.min(b_first);
                    max_page = max_page.max(b_last);
                    self.slots[slot] = None;
                    self.tags[slot] = EMPTY_TAG;
                    self.validated_epoch[slot] = 0;
                    self.active_blocks = self.active_blocks.saturating_sub(1);
                    evicted += 1;
                }
            }
        }
        if evicted > 0 {
            self.negative_cache.fill(None);
            let fp = min_page.min((start_address >> 12) as usize);
            let lp = max_page.max(((end - 1) >> 12) as usize);
            self.rebuild_coverage_pages(fp, lp, mem.as_deref_mut());
            if let Some(mem) = mem {
                mem.bump_code_epoch();
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn report(&self) -> String {
        let s = &self.stats;
        let backend = if cfg!(all(target_os = "vita", target_arch = "arm")) { "vita-native" } else { "unavailable" };
        #[cfg(test)]
        let backend = if self.test_oracle { "TEST-ONLY-interpreter-oracle-NOT-native" } else { backend };
        format!("jit enabled={} backend={backend} selfcheck={} blocks={} instructions={} hits={} bursts={} chained={} smc={} compile={} mismatch={} replace={} fallback_budget={} fallback_mode={} fallback_sampled={} fallback_short={} fallback_cutoff={} slots={CACHE_SLOTS} ways={CACHE_WAYS} min_block={MIN_BLOCK} max_block=64 compile_limit={MAX_COMPILATIONS} error={}",
            self.enabled, self.selfcheck, s.blocks, s.instructions, s.hits, s.bursts, s.chained_blocks, s.smc_exits, s.compiled, s.mismatch, s.replaced,
            s.fallback_budget, s.fallback_mode, s.fallback_sampled, s.fallback_short, s.fallback_cutoff,
            self.error.as_deref().unwrap_or("none"))
    }

    /// Caller copies back state and charges ticks ONLY on a nonzero result.
    /// Pending SVC and all non-ARM-User states are rejected before cache access.
    pub(crate) fn can_attempt(&mut self, cpsr: u32, pc: u32, budget: u64,
        pending_svc: bool, sampled: bool) -> bool {
        if !self.enabled { return false; }
        if sampled { self.stats.fallback_sampled += 1; return false; }
        // T/J and mode bits: no Thumb/Jazelle, privileged or invalid modes.
        if pending_svc || cpsr & 0x0100_003f != 0x10 || pc & 3 != 0 || pc > LINEAR_MEMORY_SIZE - 4 {
            self.stats.fallback_mode += 1; return false;
        }
        if budget < MIN_BLOCK as u64 { self.stats.fallback_budget += 1; return false; }
        true
    }

    /// Look up `(pc, is_thumb)` across the `CACHE_WAYS` ways of its set.
    /// Uses page-dirty `code_epoch` to skip byte-by-byte validation whenever no write
    /// has touched any compiled code page since this slot was last validated.
    /// Returns `(slot_index, is_hit)` — on miss, `slot_index` is the chosen empty/victim way.
    #[inline]
    fn probe_set(&mut self, mem: &Memory, pc: u32, is_thumb: bool) -> (usize, bool) {
        let cur_epoch = mem.code_epoch();
        self.sync_code_epoch(cur_epoch);
        let tag = Self::make_tag(pc, is_thumb);
        let set = Self::set_index(pc, is_thumb);
        let base = set * CACHE_WAYS;
        let mut first_empty: Option<usize> = None;

        for way in 0..CACHE_WAYS {
            let slot = base + way;
            let slot_tag = self.tags[slot];
            if slot_tag == tag {
                if self.validated_epoch[slot] == cur_epoch {
                    self.register_fast_entry(tag, slot);
                    self.stats.hits += 1;
                    return (slot, true);
                }
                if let Some(block) = &self.slots[slot] {
                    let guest_bytes = block.guest_bytes();
                    let len = guest_bytes.len();
                    let ptr = unsafe { mem.as_ptr().add(pc as usize) };
                    let mem_slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                    if mem_slice == guest_bytes {
                        self.validated_epoch[slot] = cur_epoch;
                        self.register_fast_entry(tag, slot);
                        self.stats.hits += 1;
                        return (slot, true);
                    }
                    // Self-modifying / overwritten code: invalidate this exact slot and reuse it.
                    let old_start = block.guest_start_pc();
                    let old_len = block.guest_bytes().len() as u32;
                    self.clear_fast_entry_if_tag(tag);
                    self.remove_slot_buckets(slot, old_start, old_len);
                    self.stats.mismatch += 1;
                    self.slots[slot] = None;
                    self.tags[slot] = EMPTY_TAG;
                    self.validated_epoch[slot] = 0;
                    self.active_blocks = self.active_blocks.saturating_sub(1);
                    return (slot, false);
                }
            } else if slot_tag == EMPTY_TAG && first_empty.is_none() {
                first_empty = Some(slot);
            }
        }

        if let Some(empty_slot) = first_empty {
            (empty_slot, false)
        } else {
            let victim = self.next_victim[set] as usize;
            self.next_victim[set] = ((victim + 1) % CACHE_WAYS) as u8;
            (base + victim, false)
        }
    }

    /// Fast pre-check: returns `Some((slot, instruction_count, guest_end_pc))` if ready to execute.
    /// Fast negative cache check avoids rescanning memory for unsupported instructions.
    pub(crate) fn prepare_execution(&mut self, mem: &mut Memory, pc: u32, budget: u64) -> Option<(usize, usize, u32)> {
        if pc & 3 != 0 || pc > LINEAR_MEMORY_SIZE - 4 {
            return None;
        }
        let cur_epoch = mem.code_epoch();
        self.sync_code_epoch(cur_epoch);
        let tag = Self::make_tag(pc, false);
        let neg_slot = Self::neg_index(pc, false);

        // Check negative cache first: fast 1-word memory check to confirm instruction hasn't changed.
        if let Some((neg_tag, first_word)) = self.negative_cache[neg_slot] {
            if neg_tag == tag {
                let current = unsafe { (mem.as_ptr().add(pc as usize) as *const u32).read_unaligned() };
                if current == first_word {
                    self.stats.fallback_short += 1;
                    return None;
                } else {
                    self.negative_cache[neg_slot] = None;
                }
            }
        }

        let (slot, hit) = self.probe_set(mem, pc, false);
        if !hit {
            if self.stats.compiled >= MAX_COMPILATIONS {
                self.stats.fallback_cutoff += 1;
                return None;
            }
            let Some(pc_limit) = self.pc_end_limit_for_compile(pc, 64 * 4) else {
                let first_word = unsafe { (mem.as_ptr().add(pc as usize) as *const u32).read_unaligned() };
                self.negative_cache[neg_slot] = Some((tag, first_word));
                self.stats.fallback_short += 1;
                return None;
            };
            let Some(block) = JitCompiler::compile_at_least_bounded(mem, pc, 64, MIN_BLOCK, pc_limit) else {
                let first_word = unsafe { (mem.as_ptr().add(pc as usize) as *const u32).read_unaligned() };
                self.negative_cache[neg_slot] = Some((tag, first_word));
                self.stats.fallback_short += 1;
                return None;
            };
            if block.instruction_count() as u64 > budget {
                self.stats.fallback_budget += 1;
                return None;
            }
            let old_tag = self.tags[slot];
            self.clear_fast_entry_if_tag(old_tag);
            if let Err(error) = self.install(slot, block.native_words()) {
                self.fail(error);
                return None;
            }
            if let Some(old) = &self.slots[slot] {
                let old_start = old.guest_start_pc();
                let old_len = old.guest_bytes().len() as u32;
                self.remove_slot_buckets(slot, old_start, old_len);
                self.stats.replaced += 1;
            } else {
                self.active_blocks += 1;
            }
            let byte_len = block.guest_bytes().len() as u32;
            mem.mark_code_range(pc, byte_len);
            self.code_coverage.mark_range(pc, byte_len);
            self.index_slot_buckets(slot, pc, byte_len);
            self.slots[slot] = Some(block);
            self.tags[slot] = tag;
            self.validated_epoch[slot] = mem.code_epoch();
            self.register_fast_entry(tag, slot);
            self.negative_cache[neg_slot] = None;
            self.stats.compiled += 1;
        }
        let block = self.slots[slot].as_ref().unwrap();
        let count = block.instruction_count();
        if count as u64 > budget {
            self.stats.fallback_budget += 1;
            return None;
        }
        Some((slot, count, block.guest_end_pc()))
    }

    pub(crate) fn can_attempt_thumb(&mut self, cpsr: u32, pc: u32, budget: u64, pending_svc: bool, sampled: bool) -> bool {
        if !self.enabled { return false; }
        if sampled { self.stats.fallback_sampled += 1; return false; }
        // Thumb User mode: CPSR mode User (0x10) + Thumb (0x20) = 0x30
        if pending_svc || cpsr & 0x0100_003f != 0x30 || pc & 1 != 0 || pc > LINEAR_MEMORY_SIZE - 2 {
            self.stats.fallback_mode += 1; return false;
        }
        if budget < MIN_THUMB_BLOCK as u64 { self.stats.fallback_budget += 1; return false; }
        true
    }

    pub(crate) fn prepare_thumb_execution(&mut self, mem: &mut Memory, pc: u32, budget: u64) -> Option<(usize, usize, u32)> {
        if pc & 1 != 0 || pc > LINEAR_MEMORY_SIZE - 2 {
            return None;
        }
        let cur_epoch = mem.code_epoch();
        self.sync_code_epoch(cur_epoch);
        let tag = Self::make_tag(pc, true);
        let neg_slot = Self::neg_index(pc, true);

        if let Some((neg_tag, first_word)) = self.negative_cache[neg_slot] {
            if neg_tag == tag {
                let current = unsafe { (mem.as_ptr().add(pc as usize) as *const u16).read_unaligned() as u32 };
                if current == first_word {
                    self.stats.fallback_short += 1;
                    return None;
                } else {
                    self.negative_cache[neg_slot] = None;
                }
            }
        }

        let (slot, hit) = self.probe_set(mem, pc, true);
        if !hit {
            if self.stats.compiled >= MAX_COMPILATIONS {
                self.stats.fallback_cutoff += 1;
                return None;
            }
            let Some(pc_limit) = self.pc_end_limit_for_compile(pc, 66 * 2) else {
                let first_word = unsafe { (mem.as_ptr().add(pc as usize) as *const u16).read_unaligned() as u32 };
                self.negative_cache[neg_slot] = Some((tag, first_word));
                self.stats.fallback_short += 1;
                return None;
            };
            let Some(block) = JitCompiler::compile_thumb_at_least_bounded(mem, pc, 64, MIN_THUMB_BLOCK, pc_limit) else {
                let first_word = unsafe { (mem.as_ptr().add(pc as usize) as *const u16).read_unaligned() as u32 };
                self.negative_cache[neg_slot] = Some((tag, first_word));
                self.stats.fallback_short += 1;
                return None;
            };
            if block.instruction_count() as u64 > budget {
                self.stats.fallback_budget += 1;
                return None;
            }
            let old_tag = self.tags[slot];
            self.clear_fast_entry_if_tag(old_tag);
            if let Err(error) = self.install(slot, block.native_words()) {
                self.fail(error);
                return None;
            }
            if let Some(old) = &self.slots[slot] {
                let old_start = old.guest_start_pc();
                let old_len = old.guest_bytes().len() as u32;
                self.remove_slot_buckets(slot, old_start, old_len);
                self.stats.replaced += 1;
            } else {
                self.active_blocks += 1;
            }
            let byte_len = block.guest_bytes().len() as u32;
            mem.mark_code_range(pc, byte_len);
            self.code_coverage.mark_range(pc, byte_len);
            self.index_slot_buckets(slot, pc, byte_len);
            self.slots[slot] = Some(block);
            self.tags[slot] = tag;
            self.validated_epoch[slot] = mem.code_epoch();
            self.register_fast_entry(tag, slot);
            self.negative_cache[neg_slot] = None;
            self.stats.compiled += 1;
        }

        let block = self.slots[slot].as_ref().unwrap();
        let count = block.instruction_count();
        if count as u64 > budget {
            self.stats.fallback_budget += 1;
            return None;
        }
        Some((slot, count, block.guest_end_pc()))
    }

    pub(crate) fn execute_slot(&mut self, slot: usize, ctx: &mut CpuContext) -> Result<(), String> {
        #[cfg(test)]
        {
            let mut output = *ctx;
            self.run_native(slot, &mut output)?;
            *ctx = output;
            return Ok(());
        }
        #[cfg(not(test))]
        self.run_native(slot, ctx)
    }

    /// Execute starting at `slot` and keep chaining across `fast_table` natively inside
    /// `skymrp_jit_execute_burst` (including cross-ISA Thumb <-> ARM transitions) while
    /// `ticks_remaining >= 64` and `svc_num == 0`.
    /// Returns `(ticks_used, blocks_executed)` on success.
    pub(crate) fn execute_burst_from_slot(
        &mut self,
        slot: usize,
        ctx: &mut CpuContext,
        is_thumb: bool,
    ) -> Result<(u64, u32), String> {
        let initial_ticks = ctx.ticks_remaining as u64;
        #[cfg(test)]
        if self.test_oracle {
            let mut cur_slot = slot;
            let mut cur_is_thumb = is_thumb;
            let mut blocks = 0u32;
            let mut total_ticks = 0u64;
            let lockstep = TEST_NATIVE_LOCKSTEP.with(|c| c.get());
            loop {
                let block = self.slots[cur_slot].as_ref().ok_or("missing oracle slot")?;
                let is_loop = block.is_loop();
                let count = block.instruction_count() as u64;
                let before_ticks = ctx.ticks_remaining as u64;
                let mut output = *ctx;
                let r12_ret = if lockstep {
                    match super::tests::lockstep_execute(&mut output, block) {
                        Ok(r12) => Some(r12),
                        Err(e) => panic!("{e}"),
                    }
                } else {
                    super::tests::oracle_execute(&mut output, block)?;
                    None
                };
                *ctx = output;
                let step_ticks = if lockstep || is_loop {
                    before_ticks.saturating_sub(ctx.ticks_remaining as u64)
                } else {
                    ctx.ticks_remaining = (before_ticks.saturating_sub(count)) as u32;
                    count
                };
                total_ticks += step_ticks;
                blocks += 1;
                let now_thumb = (ctx.cpsr & 0x20) != 0;
                if let Some(r12) = r12_ret {
                    if (r12 & 1) == 0 {
                        assert_eq!(now_thumb, cur_is_thumb, "native returned even r12={r12:#x} despite mode switch at pc={:#x}", ctx.regs[15]);
                        assert_eq!(r12, ctx.regs[15], "native returned r12={r12:#x} != ctx.regs[15]={:#x}", ctx.regs[15]);
                    }
                }
                cur_is_thumb = now_thumb;
                if (ctx.regs[15] & 1) != 0 || ctx.ticks_remaining < 64 || ctx.svc_num != 0 {
                    break;
                }
                let next_tag = Self::make_tag(ctx.regs[15], cur_is_thumb);
                let entry = self.fast_table[Self::fast_index(next_tag)];
                if entry.tag != next_tag || entry.code_ptr == 0 {
                    break;
                }
                cur_slot = (entry.code_ptr - 1) as usize;
            }
            self.stats.bursts += 1;
            self.stats.blocks += blocks as u64;
            self.stats.chained_blocks += blocks.saturating_sub(1) as u64;
            self.stats.hits += blocks.saturating_sub(1) as u64;
            self.stats.instructions += total_ticks;
            return Ok((total_ticks, blocks));
        }

        #[cfg(all(target_os = "vita", target_arch = "arm"))]
        {
            let fast_ptr = self.fast_table.as_ptr();
            let blocks = self
                .native
                .as_mut()
                .ok_or("missing VM owner")?
                .execute_burst(slot, ctx, fast_ptr, is_thumb)?;
            let ticks_used = initial_ticks.saturating_sub(ctx.ticks_remaining as u64);
            self.stats.bursts += 1;
            self.stats.blocks += blocks as u64;
            self.stats.chained_blocks += blocks.saturating_sub(1) as u64;
            self.stats.hits += blocks.saturating_sub(1) as u64;
            self.stats.instructions += ticks_used;
            return Ok((ticks_used, blocks));
        }

        #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
        {
            let _ = (slot, initial_ticks, is_thumb);
            Err("native backend unavailable".into())
        }
    }

    /// Surgically handle a JIT-compiled store that touched a marked 32-byte code line.
    /// When `smc_code` is in `1..=CODE_LINE_FLAGS_BYTES` (single-line store hit), checks only
    /// the ~1/128th of slots in that line's bucket (~1 us), scrubs stale orphan flags left by
    /// earlier set-associative replacements, and quarantines mixed code+data 32-byte lines after
    /// `FALSE_SMC_QUARANTINE_THRESHOLD` unchanged hits so hot global writes stop exiting bursts.
    pub(crate) fn handle_smc_exit(&mut self, mem: &mut Memory, smc_code: u32) {
        self.stats.smc_exits += 1;
        if !self.enabled || self.slots.is_empty() {
            return;
        }
        if self.active_blocks == 0 {
            if (1..=CODE_LINE_FLAGS_BYTES as u32).contains(&smc_code) {
                let line = (smc_code - 1) as usize;
                self.code_coverage.clear_line(line);
                mem.clear_code_line(line);
            }
            return;
        }
        let base_ptr = mem.as_ptr();
        let mut to_evict: Vec<(usize, u32, u32)> = Vec::new();
        let mut line_owners: Vec<(usize, u32, u32)> = Vec::new();
        let exact_line = if (1..=CODE_LINE_FLAGS_BYTES as u32).contains(&smc_code) {
            Some((smc_code - 1) as usize)
        } else {
            None
        };
        let mut check_slot = |slot: usize| {
            let tag = self.tags[slot];
            if tag == EMPTY_TAG {
                return;
            }
            if let Some(block) = &self.slots[slot] {
                let start = block.guest_start_pc();
                let gb = block.guest_bytes();
                let blen = gb.len() as u32;
                let live = unsafe { std::slice::from_raw_parts(base_ptr.add(start as usize), gb.len()) };
                if live != gb {
                    to_evict.push((slot, start, blen));
                } else if let Some(line) = exact_line {
                    let first_line = (start >> 5) as usize;
                    let last_line = (start.saturating_add(blen.saturating_sub(1)) >> 5) as usize;
                    if first_line <= line && line <= last_line {
                        line_owners.push((slot, start, blen));
                    }
                }
            }
        };
        if let Some(line) = exact_line {
            if !self.smc_buckets.is_empty() {
                let bucket_idx = line & (SMC_BUCKET_COUNT - 1);
                let len = self.smc_buckets[bucket_idx].len();
                for i in 0..len {
                    let slot = self.smc_buckets[bucket_idx][i] as usize;
                    check_slot(slot);
                }
            }
        } else {
            for slot in 0..self.slots.len() {
                check_slot(slot);
            }
        }
        if to_evict.is_empty() {
            if let Some(line) = exact_line {
                if line_owners.is_empty() {
                    // Orphan code_line_flag from an earlier set-associative victim replacement.
                    self.code_coverage.clear_line(line);
                    mem.clear_code_line(line);
                    return;
                }
                let tracker = &mut self.false_smc_counts[line & (FALSE_SMC_TRACKER_SLOTS - 1)];
                if tracker.0 == smc_code {
                    tracker.1 = tracker.1.saturating_add(1);
                } else {
                    *tracker = (smc_code, 1);
                }
                if tracker.1 < FALSE_SMC_QUARANTINE_THRESHOLD {
                    return;
                }
                *tracker = (0, 0);
                self.record_hot_mixed_line(line as u32);
                to_evict = line_owners;
            } else {
                return;
            }
        }
        let mut min_page = usize::MAX;
        let mut max_page = 0usize;
        for (slot, bstart, blen) in to_evict {
            let old_tag = self.tags[slot];
            if old_tag == EMPTY_TAG {
                continue;
            }
            let bend = bstart.saturating_add(blen);
            self.clear_fast_entry_if_tag(old_tag);
            self.remove_slot_buckets(slot, bstart, blen);
            min_page = min_page.min((bstart >> 12) as usize);
            max_page = max_page.max(((bend.saturating_sub(1)) >> 12) as usize);
            self.slots[slot] = None;
            self.tags[slot] = EMPTY_TAG;
            self.validated_epoch[slot] = 0;
            self.active_blocks = self.active_blocks.saturating_sub(1);
        }
        self.negative_cache.fill(None);
        if min_page <= max_page {
            self.rebuild_coverage_pages(min_page, max_page, Some(mem));
        }
    }

    pub(crate) fn record_success(&mut self, count: usize) {
        self.stats.instructions += count as u64;
        self.stats.blocks += 1;
    }

    pub(crate) fn is_loop_slot(&self, slot: usize) -> bool {
        self.slots[slot].as_ref().map_or(false, |b| b.is_loop())
    }

    pub(crate) fn writes_pc_slot(&self, slot: usize) -> bool {
        self.slots[slot].as_ref().map_or(false, |b| b.writes_pc())
    }

    pub(crate) fn execute(&mut self, mem: &mut Memory, ctx: &mut CpuContext,
        budget: u64, pending_svc: bool, sampled: bool) -> usize {
        if !self.can_attempt(ctx.cpsr, ctx.regs[15], budget, pending_svc, sampled) { return 0; }
        let pc = ctx.regs[15];
        if let Some((slot, count, end_pc)) = self.prepare_execution(mem, pc, budget) {
            let saved_ticks = ctx.ticks_remaining;
            let initial_ticks = budget.min(u32::MAX as u64);
            ctx.ticks_remaining = initial_ticks as u32;
            if let Err(error) = self.execute_slot(slot, ctx) {
                ctx.ticks_remaining = saved_ticks;
                self.fail(error);
                return 0;
            }
            if self.is_loop_slot(slot) {
                let ticks_used = initial_ticks.saturating_sub(ctx.ticks_remaining as u64) as usize;
                self.record_success(ticks_used);
                ticks_used
            } else {
                if !self.writes_pc_slot(slot) {
                    ctx.regs[15] = end_pc;
                }
                ctx.ticks_remaining = saved_ticks;
                self.record_success(count);
                count
            }
        } else {
            0
        }
    }

    /// Small integrated-slot check on explicit native opt-in. This is not the
    /// standalone differential suite and runs no guest application bytes.
    #[cfg(any(test, all(target_os = "vita", target_arch = "arm")))]
    #[allow(dead_code)]
    pub(super) fn native_selfcheck(&mut self) -> Result<(), String> {
        self.native_selfcheck_in(None)
    }

    #[cfg(any(test, all(target_os = "vita", target_arch = "arm")))]
    pub(super) fn native_selfcheck_in(&mut self, scratch_mem: Option<&mut Memory>) -> Result<(), String> {
        use crate::mem::MutPtr;
        #[cfg(not(test))]
        log!("jit native selfcheck BEGIN (synthetic code; game not entered)");
        let mut owned_mem = if scratch_mem.is_none() {
            Some(Memory::try_new_transient().ok_or_else(|| "selfcheck transient memory allocation failed".to_owned())?)
        } else {
            None
        };
        let is_borrowed = scratch_mem.is_some();
        let mem: &mut Memory = match scratch_mem {
            Some(m) => m,
            None => owned_mem.as_mut().unwrap(),
        };
        let first = 0x1000u32;
        let collision = first + CACHE_SLOTS as u32 * 4;
        let run_checks = |engine: &mut Self, mem: &mut Memory| -> Result<(), String> {
            for (pc, word) in [(first, 0xe280_0001u32), (collision, 0xe280_0002),
                (0x1804, 0xe280_0003), (0x1bfc, 0xe280_0004)] {
                for i in 0..4 { mem.write(MutPtr::from_bits(pc + i * 4), word); }
                mem.write(MutPtr::from_bits(pc + 16), 0xef00_0042u32);
            }
            #[cfg(test)]
            super::TEST_MEM_BASE.with(|c| c.set(mem.raw_data_ptr_mut()));
            let mut initial = CpuContext::default();
            initial.cpsr = 0xa800_00d0;
            initial.mem_base = mem.raw_data_ptr_mut() as u32;
            for i in 0..16 { initial.regs[i] = 0x100 + i as u32; }
            for (visit, pc, delta) in [(0, first, 4), (1, first, 4), (2, collision, 8),
                (6, 0x1804, 12), (7, 0x1bfc, 16), (3, first, 4), (8, 0x1804, 12),
                (9, 0x1bfc, 16), (4, first, 7), (5, first, 7)] {
                if visit == 4 { mem.write(MutPtr::from_bits(first + 8), 0xe280_0004u32); }
                if visit == 5 { engine.clear(); }
                let mut actual = initial; actual.regs[15] = pc;
                let mut expected = actual;
                expected.regs[0] += delta;
                expected.regs[15] += 16;
                if engine.execute(mem, &mut actual, 4, false, false) != 4 || actual != expected {
                    return Err(format!("slot/context mismatch visit={visit}; {}", engine.report()));
                }
            }
            let mut actual = initial; actual.regs[15] = first;
            let expected = actual;
            for budget in [0, 1, 3] {
                if engine.execute(mem, &mut actual, budget, false, false) != 0 || actual != expected {
                    return Err("small-budget mutation".into());
                }
            }
            // Explicit flags and condition failure: CMP sets Z/C; ADDNE is charged
            // but skipped; ADDEQ executes; MOVS clears Z while preserving C/Q.
            for (i, word) in [0xe350_0000u32, 0x1281_1001, 0x0281_1002, 0xe3b0_202a].into_iter().enumerate() {
                mem.write(MutPtr::from_bits(first + i as u32 * 4), word);
            }
            let mut actual = initial; actual.regs[0] = 0; actual.regs[15] = first;
            let mut expected = actual;
            expected.regs[1] += 2; expected.regs[2] = 42; expected.regs[15] += 16;
            expected.cpsr = 0x2800_00d0;
            if engine.execute(mem, &mut actual, 4, false, false) != 4 || actual != expected {
                return Err(format!("flags/condition mismatch; {}", engine.report()));
            }
            // Burst selfcheck: Thumb BL -> callee -> BX lr -> post-call block in ONE native burst!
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
            let (slot_a, _, _) = engine.prepare_thumb_execution(mem, 0x2000, 200).ok_or("burst prep A")?;
            let _ = engine.prepare_thumb_execution(mem, 0x2020, 200).ok_or("burst prep B")?;
            let _ = engine.prepare_thumb_execution(mem, 0x2008, 200).ok_or("burst prep C")?;
            let mut burst_ctx = CpuContext {
                cpsr: 0x0000_0030, // User + Thumb
                mem_base: mem.raw_data_ptr_mut() as u32,
                ticks_remaining: 200,
                ..Default::default()
            };
            burst_ctx.regs[15] = 0x2000;
            let (ticks_used, blocks) = engine.execute_burst_from_slot(slot_a, &mut burst_ctx, true)?;
            if blocks != 3 || ticks_used != 7 || burst_ctx.regs[0] != 313 || burst_ctx.regs[14] != 0x2009 || burst_ctx.regs[15] != 0x200c {
                return Err(format!(
                    "burst selfcheck mismatch blocks={blocks} ticks={ticks_used} r0={} lr={:#x} pc={:#x}",
                    burst_ctx.regs[0], burst_ctx.regs[14], burst_ctx.regs[15]
                ));
            }
            // Cross-ISA burst selfcheck: Thumb BLX r4 -> ARM stub -> BX lr -> Thumb post-call in ONE burst!
            // 0x2030 (Thumb): ADDS r0, #5; BLX r4 (47a0); 0x2034: ADDS r0, #25; ADDS r0, #25; SWI 0
            // 0x2040 (ARM):   ADD r0, r0, #20; BX lr
            for (addr, hw) in [
                (0x2030u32, 0x3005u16), (0x2032, 0x47a0),
                (0x2034, 0x3019), (0x2036, 0x3019), (0x2038, 0xdf00),
            ] {
                mem.write(MutPtr::from_bits(addr), hw);
            }
            mem.write(MutPtr::from_bits(0x2040), 0xe280_0014u32); // ADD r0, r0, #20
            mem.write(MutPtr::from_bits(0x2044), 0xe12f_ff1eu32); // BX lr
            let (slot_x, _, _) = engine.prepare_thumb_execution(mem, 0x2030, 200).ok_or("xburst prep A")?;
            let _ = engine.prepare_execution(mem, 0x2040, 200).ok_or("xburst prep ARM")?;
            let _ = engine.prepare_thumb_execution(mem, 0x2034, 200).ok_or("xburst prep C")?;
            let mut xctx = CpuContext {
                cpsr: 0x0000_0030, // User + Thumb
                mem_base: mem.raw_data_ptr_mut() as u32,
                ticks_remaining: 200,
                ..Default::default()
            };
            xctx.regs[4] = 0x2040; // even -> switch to ARM!
            xctx.regs[15] = 0x2030;
            let (xticks, xblocks) = engine.execute_burst_from_slot(slot_x, &mut xctx, true)?;
            if xblocks != 3 || xticks != 6 || xctx.regs[0] != 75 || xctx.regs[14] != 0x2035 || xctx.regs[15] != 0x2038 || (xctx.cpsr & 0x20) == 0 {
                return Err(format!(
                    "cross-isa burst mismatch blocks={xblocks} ticks={xticks} r0={} lr={:#x} pc={:#x} cpsr={:#x}",
                    xctx.regs[0], xctx.regs[14], xctx.regs[15], xctx.cpsr
                ));
            }
            Ok(())
        };
        let result = run_checks(self, mem);
        if is_borrowed {
            // Wipe every byte touched by the synthetic selfcheck and restore clean tracking.
            for (addr, len) in [
                (first, 20usize),
                (collision, 20),
                (0x1804, 20),
                (0x1bfc, 20),
                (0x2000, 72),
            ] {
                mem.bytes_at_mut(MutPtr::from_bits(addr), len as u32).fill(0);
            }
            mem.reset_code_tracking();
        }
        if result.is_ok() {
            #[cfg(not(test))]
            log!("jit native selfcheck PASSED (cold/hit/replace/rewrite/reset/budget/flags/burst-bl-bx)");
        }
        result
    }

    fn install(&mut self, _slot: usize, _words: &[u32]) -> Result<(), String> {
        #[cfg(test)]
        if self.test_oracle {
            return if self.test_fail_install { Err("TEST-ONLY injected install failure".into()) } else { Ok(()) };
        }
        #[cfg(all(target_os = "vita", target_arch = "arm"))]
        return self.native.as_mut().ok_or("missing VM owner")?.install(_slot, _words);
        #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
        Err("native backend unavailable".into())
    }

    fn run_native(&mut self, _slot: usize, _ctx: &mut CpuContext) -> Result<(), String> {
        #[cfg(test)]
        if self.test_oracle {
            return super::tests::oracle_execute(_ctx, self.slots[_slot].as_ref().unwrap());
        }
        #[cfg(all(target_os = "vita", target_arch = "arm"))]
        return self.native.as_mut().ok_or("missing VM owner")?.execute(_slot, _ctx);
        #[cfg(not(all(target_os = "vita", target_arch = "arm")))]
        Err("native backend unavailable".into())
    }

    #[cfg(test)]
    pub(crate) fn enable_test_oracle(&mut self) {
        self.test_oracle = true;
        self.enabled = true;
        self.alloc_tables();
    }
    #[cfg(test)]
    pub(crate) fn fail_test_install(&mut self) { self.test_fail_install = true; }
    #[cfg(test)]
    pub(crate) fn reach_test_cutoff(&mut self) { self.stats.compiled = MAX_COMPILATIONS; }
}

#[cfg(test)]
mod hash_tests {
    use super::*;

    #[test]
    fn fast_index_is_bijective_over_64kb_arm_and_32kb_thumb() {
        let mut arm_seen = vec![false; FAST_TABLE_SIZE];
        for w in 0..(FAST_TABLE_SIZE as u32) {
            let tag = Engine::make_tag(0x0020_0000 + w * 4, false);
            let idx = Engine::fast_index(tag);
            assert!(!arm_seen[idx], "ARM collision inside 64 KiB region at word {w} (idx={idx})");
            arm_seen[idx] = true;
        }

        let mut thumb_seen = vec![false; FAST_TABLE_SIZE];
        for h in 0..(FAST_TABLE_SIZE as u32) {
            let tag = Engine::make_tag(0x0020_0000 + h * 2, true);
            let idx = Engine::fast_index(tag);
            assert!(
                !thumb_seen[idx],
                "Thumb collision inside 32 KiB region at halfword {h} (idx={idx})"
            );
            thumb_seen[idx] = true;
        }
    }
}
