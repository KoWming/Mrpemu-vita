//! Opt-in sampling of where guest execution spends its time.
//!
//! This is a counting scheme, not a timer: every executed instruction bumps one
//! histogram bucket and one mode counter. When disabled the only cost is a
//! predictable branch on a flag, so normal gameplay is unaffected. It answers
//! "which guest addresses and which instruction set dominate" — not "how many
//! cycles does each instruction take".
use std::fmt::Write as _;

/// 8192 buckets at 1 KiB granularity cover the whole 8 MiB guest image without
/// aliasing. Instruction-exact counts would need 2M buckets (8 MiB), so this
/// deliberately reports 1 KiB regions: enough to identify hot functions and
/// loops, far too coarse to claim per-instruction cost.
pub const BUCKETS: usize = 8192;
pub const GRANULE_SHIFT: u32 = 10;

pub struct PcSampler {
    pub enabled: bool,
    buckets: Box<[u32]>,
    pub arm: u64,
    pub thumb: u64,
}

impl Default for PcSampler {
    fn default() -> Self {
        Self { enabled: false, buckets: vec![0; BUCKETS].into_boxed_slice(), arm: 0, thumb: 0 }
    }
}

impl PcSampler {
    /// Called once per executed instruction; must stay branch-cheap when off.
    #[inline]
    pub fn record(&mut self, pc: u32, thumb: bool) {
        if !self.enabled {
            return;
        }
        if thumb {
            self.thumb += 1;
        } else {
            self.arm += 1;
        }
        // Guest code lives inside the 8 MiB linear image, so the low bits
        // identify the region without collisions.
        let slot = (pc as usize >> GRANULE_SHIFT) & (BUCKETS - 1);
        self.buckets[slot] = self.buckets[slot].saturating_add(1);
    }

    /// Highest-count regions as `(region base, count)`, most frequent first.
    /// The reported address is the 1 KiB region containing the hottest PCs.
    pub fn hottest(&self, limit: usize) -> Vec<(u32, u32)> {
        let mut top: Vec<(u32, u32)> = self
            .buckets
            .iter()
            .enumerate()
            .filter(|(_, count)| **count != 0)
            .map(|(slot, count)| ((slot as u32) << GRANULE_SHIFT, *count))
            .collect();
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        top.truncate(limit);
        top
    }

    pub fn total(&self) -> u64 {
        self.arm + self.thumb
    }

    /// One diagnostic line; empty when nothing was sampled.
    pub fn report(&self, limit: usize) -> String {
        let total = self.total();
        if total == 0 {
            return String::new();
        }
        let arm_pct = self.arm as f64 / total as f64 * 100.0;
        let mut line = format!(
            "perf hotspots sampled={total} arm={} ({arm_pct:.1}%) thumb={} top=",
            self.arm, self.thumb
        );
        for (index, (pc, count)) in self.hottest(limit).iter().enumerate() {
            if index != 0 {
                line.push(',');
            }
            let pct = *count as f64 / total as f64 * 100.0;
            let _ = write!(line, "{pc:#010x}:{pct:.2}%");
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_sampler_records_nothing() {
        let mut sampler = PcSampler::default();
        for _ in 0..1000 {
            sampler.record(0x1000, false);
        }
        assert_eq!(sampler.total(), 0);
        assert!(sampler.report(4).is_empty());
        assert!(sampler.hottest(4).is_empty());
    }

    #[test]
    fn enabled_sampler_separates_modes_and_ranks_hot_addresses() {
        let mut sampler = PcSampler { enabled: true, ..Default::default() };
        for _ in 0..60 {
            sampler.record(0x2000, false);
        }
        for _ in 0..30 {
            sampler.record(0x1000, true);
        }
        for _ in 0..10 {
            sampler.record(0x1000, false);
        }
        assert_eq!((sampler.arm, sampler.thumb, sampler.total()), (70, 30, 100));
        assert_eq!(sampler.hottest(2), vec![(0x2000, 60), (0x1000, 40)]);
        let report = sampler.report(2);
        assert!(report.contains("sampled=100"), "{report}");
        assert!(report.contains("arm=70 (70.0%)"), "{report}");
        assert!(report.contains("0x00002000:60.00%"), "{report}");
    }

    #[test]
    fn regions_across_the_whole_guest_image_stay_distinct() {
        let mut sampler = PcSampler { enabled: true, ..Default::default() };
        // The top of the 8 MiB image must not alias the bottom.
        sampler.record(0x0000_0400, false);
        sampler.record(0x007f_fc00, false);
        let mut addresses: Vec<u32> = sampler.hottest(2).into_iter().map(|(pc, _)| pc).collect();
        addresses.sort_unstable();
        // Equal counts make the ordering unspecified; only distinctness matters.
        assert_eq!(addresses, vec![0x0000_0400, 0x007f_fc00], "regions collided");
    }

    #[test]
    fn adjacent_instructions_share_a_region_by_design() {
        let mut sampler = PcSampler { enabled: true, ..Default::default() };
        sampler.record(0x0000_1000, false);
        sampler.record(0x0000_1004, false);
        assert_eq!(sampler.hottest(2), vec![(0x0000_1000, 2)]);
    }
}

/// Per-SVC-call histogram. Ids follow the order host functions are registered
/// in `FUNCTION_TABLE`, so an id maps deterministically to a guest API.
pub struct SvcSampler {
    pub enabled: bool,
    counts: Box<[u32]>,
}

impl Default for SvcSampler {
    fn default() -> Self {
        Self { enabled: false, counts: vec![0; SVC_SLOTS].into_boxed_slice() }
    }
}

/// Generous upper bound over the registered host function count.
pub const SVC_SLOTS: usize = 4096;

impl SvcSampler {
    #[inline]
    pub fn record(&mut self, svc: u32) {
        if !self.enabled {
            return;
        }
        if let Some(slot) = self.counts.get_mut(svc as usize) {
            *slot = slot.saturating_add(1);
        }
    }

    pub fn total(&self) -> u64 {
        self.counts.iter().map(|count| u64::from(*count)).sum()
    }

    /// `(svc id, count)` for the most frequently called APIs.
    pub fn hottest(&self, limit: usize) -> Vec<(u32, u32)> {
        let mut top: Vec<(u32, u32)> = self
            .counts
            .iter()
            .enumerate()
            .filter(|(_, count)| **count != 0)
            .map(|(id, count)| (id as u32, *count))
            .collect();
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        top.truncate(limit);
        top
    }

    pub fn report(&self, limit: usize) -> String {
        let total = self.total();
        if total == 0 {
            return String::new();
        }
        let mut line = format!("perf svc_calls total={total} top=");
        for (index, (id, count)) in self.hottest(limit).iter().enumerate() {
            if index != 0 {
                line.push(',');
            }
            let pct = f64::from(*count) / total as f64 * 100.0;
            let _ = write!(line, "svc{id}:{pct:.2}%");
        }
        line
    }
}

#[cfg(test)]
mod svc_tests {
    use super::*;

    #[test]
    fn svc_sampler_counts_only_when_enabled() {
        let mut sampler = SvcSampler::default();
        sampler.record(5);
        assert_eq!(sampler.total(), 0);
        assert!(sampler.report(4).is_empty());

        sampler.enabled = true;
        for _ in 0..3 {
            sampler.record(5);
        }
        sampler.record(7);
        sampler.record(usize::MAX as u32); // out of range must be ignored, not panic
        assert_eq!(sampler.total(), 4);
        assert_eq!(sampler.hottest(2), vec![(5, 3), (7, 1)]);
        assert!(sampler.report(2).contains("svc5:75.00%"));
    }
}
