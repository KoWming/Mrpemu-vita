/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

use std::sync::OnceLock;

static TRACE_GYMLS_ENABLED: OnceLock<bool> = OnceLock::new();

fn trace_gymls_enabled() -> bool {
    *TRACE_GYMLS_ENABLED.get_or_init(|| std::env::var_os("MRP_TRACE_GYMLS").is_some())
}

// Bounded diagnostics for the reported first gymls transition, not a game
// workaround. Gated on `MRP_TRACE_GYMLS` so production runs do not spam logs.
pub(crate) struct TransitionTrace {
    enabled: bool,
    package_logged: bool,
    key_events: u16,
    resource_reads: [u8; 8],
    errors: u8,
}

impl TransitionTrace {
    pub(crate) fn new(package: &str) -> Self {
        Self::new_with_flag(package, trace_gymls_enabled())
    }

    fn new_with_flag(package: &str, env_enabled: bool) -> Self {
        Self {
            enabled: env_enabled && basename(package).eq_ignore_ascii_case("gymls.mrp"),
            package_logged: false,
            key_events: 0,
            resource_reads: [0; 8],
            errors: 0,
        }
    }

    pub(crate) fn take_package_snapshot(&mut self, package: &str) -> bool {
        if !self.enabled || self.package_logged || !basename(package).eq_ignore_ascii_case("gymls.mrp") {
            return false;
        }
        self.package_logged = true;
        true
    }

    pub(crate) fn take_key_event(&mut self) -> Option<u16> {
        if !self.enabled || self.key_events >= 128 { return None; }
        self.key_events += 1;
        Some(self.key_events)
    }

    pub(crate) fn take_resource(&mut self, filename: &str) -> bool {
        if !self.enabled { return false; }
        const NAMES: [&str; 8] = [
            "m0_g1_0.txt", "map_mis0.tmp", "map0.bmp", "m1_s1.txt",
            "m1_g2_0.txt", "map_mis1.tmp", "map1.bmp", "m2_s1.txt",
        ];
        let Some(index) = NAMES.iter().position(|name| basename(filename).eq_ignore_ascii_case(name)) else {
            return false;
        };
        // A repeatedly requested old script must not exhaust the next map's
        // independent budget. Both existence probes and actual reads are visible.
        if self.resource_reads[index] >= 4 { return false; }
        self.resource_reads[index] += 1;
        true
    }

    pub(crate) fn take_error(&mut self) -> bool {
        if !self.enabled || self.errors >= 8 { return false; }
        self.errors += 1;
        true
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_games_produce_no_trace() {
        let mut trace = TransitionTrace::new_with_flag("2012末日之战.mrp", true);
        assert_eq!(trace.take_key_event(), None);
        assert!(!trace.take_resource("map1.bmp"));
        assert!(!trace.take_error());
        assert!(!trace.take_package_snapshot("gymls.mrp"));
    }

    #[test]
    fn disabled_env_gate_produces_no_trace_even_for_gymls() {
        let mut trace = TransitionTrace::new_with_flag("gymls.mrp", false);
        assert_eq!(trace.take_key_event(), None);
        assert!(!trace.take_resource("map1.bmp"));
        assert!(!trace.take_error());
        assert!(!trace.take_package_snapshot("gymls.mrp"));
    }

    #[test]
    fn package_snapshot_ignores_runtime_and_is_recorded_once() {
        let mut trace = TransitionTrace::new_with_flag("gymls.mrp", true);
        assert!(!trace.take_package_snapshot("system/dsm.mrp"));
        assert!(trace.take_package_snapshot("nested\\GYMLS.MRP"));
        assert!(!trace.take_package_snapshot("gymls.mrp"));
    }

    #[test]
    fn key_and_error_budgets_are_per_launch_and_bounded() {
        let mut trace = TransitionTrace::new_with_flag("nested/GYMLS.MRP", true);
        for seq in 1..=128 { assert_eq!(trace.take_key_event(), Some(seq)); }
        assert_eq!(trace.take_key_event(), None);
        for _ in 0..8 { assert!(trace.take_error()); }
        assert!(!trace.take_error());
        assert_eq!(TransitionTrace::new_with_flag("gymls.mrp", true).take_key_event(), Some(1));
    }

    #[test]
    fn repeated_old_script_does_not_hide_next_map() {
        let mut trace = TransitionTrace::new_with_flag("nested\\gymls.mrp", true);
        for _ in 0..4 { assert!(trace.take_resource("m1_s1.txt")); }
        assert!(!trace.take_resource("m1_s1.txt"));
        assert!(trace.take_resource("map_mis1.tmp"));
        assert!(trace.take_resource("folder/MAP1.BMP"));
        assert!(trace.take_resource("m2_s1.txt"));
        assert!(!trace.take_resource("unrelated.bmp"));
    }
}
