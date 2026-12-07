//! Merge physical and virtual held keys before emitting MRP edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEdge { pub key: u8, pub down: bool }
#[derive(Default)]
pub struct InputRouter { sources: Vec<(u32, u32)>, held: u32, blocked: bool }
impl InputRouter {
    pub fn update(&mut self, source: u32, keys: u32) -> Vec<KeyEdge> {
        if self.blocked { return Vec::new(); }
        if keys == 0 {
            if let Some(pos) = self.sources.iter().position(|(s, _)| *s == source) {
                self.sources.swap_remove(pos);
            }
        } else if let Some((_, slot)) = self.sources.iter_mut().find(|(s, _)| *s == source) {
            *slot = keys;
        } else {
            self.sources.push((source, keys));
        }
        self.reconcile()
    }
    pub fn cancel(&mut self, source: u32) -> Vec<KeyEdge> {
        if let Some(pos) = self.sources.iter().position(|(s, _)| *s == source) {
            self.sources.swap_remove(pos);
        }
        self.reconcile()
    }
    /// Switching to a menu releases every guest key. The caller must re-arm
    /// held physical buttons only after observing their release (no click-through).
    pub fn set_blocked(&mut self, blocked: bool) -> Vec<KeyEdge> {
        self.blocked = blocked;
        if blocked { self.sources.clear(); }
        self.reconcile()
    }
    /// Replace a complete frame of sources atomically. This avoids spurious
    /// up/down edges when a key transfers between physical and touch sources.
    pub fn replace_sources(&mut self, sources: impl IntoIterator<Item = (u32, u32)>) -> Vec<KeyEdge> {
        if self.blocked { return Vec::new(); }
        self.sources.clear();
        for (source, keys) in sources {
            if keys == 0 {
                continue;
            }
            if let Some((_, slot)) = self.sources.iter_mut().find(|(s, _)| *s == source) {
                *slot = keys;
            } else {
                self.sources.push((source, keys));
            }
        }
        self.reconcile()
    }
    pub fn held(&self) -> u32 { self.held }
    fn reconcile(&mut self) -> Vec<KeyEdge> {
        let next = self.sources.iter().fold(0u32, |a, &(_, b)| a | b);
        let changed = self.held ^ next;
        self.held = next;
        if changed == 0 {
            return Vec::new();
        }
        // Release old keys before pressing new ones during a control slide.
        let mut edges = Vec::with_capacity(changed.count_ones() as usize);
        let released = changed & !next;
        let pressed = changed & next;
        if released != 0 {
            for bit in 0..32u8 {
                if released & (1u32 << bit) != 0 {
                    edges.push(KeyEdge { key: bit, down: false });
                }
            }
        }
        if pressed != 0 {
            for bit in 0..32u8 {
                if pressed & (1u32 << bit) != 0 {
                    edges.push(KeyEdge { key: bit, down: true });
                }
            }
        }
        edges
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn overlapping_sources_do_not_release_each_other() {
        let mut r = InputRouter::default();
        assert_eq!(r.update(1, 1 << 5), vec![KeyEdge { key:5, down:true }]);
        assert!(r.update(2, 1 << 5).is_empty());
        assert!(r.cancel(1).is_empty());
        assert_eq!(r.cancel(2), vec![KeyEdge { key:5, down:false }]);
    }
    #[test] fn menu_releases_all_and_discards_touch() {
        let mut r = InputRouter::default();
        r.update(7, 3);
        assert_eq!(r.set_blocked(true).len(), 2);
        assert!(r.update(7, 3).is_empty());
        r.set_blocked(false);
        assert_eq!(r.held(), 0);
    }
}
