//! Host-independent Vita font page planning and transactional resource creation.
//! Run directly with `rustc --edition=2021 --test font_paging.rs`.

/// Font coverage only; the portable image texture limit is unchanged.
pub const MAX_DIM: u32 = 2048;

#[derive(Clone, Copy, Debug)]
pub struct Page {
    pub first_gid: u32,
    pub glyph_count: u32,
    pub cols: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    glyph_count: u32,
    cell_w: u32,
    cell_h: u32,
    glyphs_per_page: u32,
    full_cols: u32,
    last_cols: u32,
}

impl Layout {
    pub fn new(glyph_count: u16, cell_w: u32, cell_h: u32) -> Option<Self> {
        if glyph_count == 0 || cell_w == 0 || cell_h == 0 || cell_w > MAX_DIM || cell_h > MAX_DIM {
            return None;
        }
        let glyphs_per_page = (MAX_DIM / cell_w) * (MAX_DIM / cell_h);
        let mut layout = Self {
            glyph_count: glyph_count as u32,
            cell_w,
            cell_h,
            glyphs_per_page,
            full_cols: 0,
            last_cols: 0,
        };
        layout.full_cols = layout.page(0)?.cols;
        layout.last_cols = layout.page(layout.page_count() - 1)?.cols;
        Some(layout)
    }

    pub fn page_count(self) -> u32 {
        self.glyph_count.div_ceil(self.glyphs_per_page)
    }

    pub fn page(self, index: u32) -> Option<Page> {
        if index >= self.page_count() {
            return None;
        }
        let first_gid = index * self.glyphs_per_page;
        let glyph_count = (self.glyph_count - first_gid).min(self.glyphs_per_page);
        // Pick the column count in 1..=max_cols that minimizes power-of-two
        // texture area (`width * height`), breaking ties toward squarer pages.
        // This halves CDRAM on rectangular tail pages and compact static-UI slots.
        let max_cols = (MAX_DIM / self.cell_w).min(glyph_count);
        let dimensions = |cols: u32| {
            (
                (cols * self.cell_w).next_power_of_two(),
                (glyph_count.div_ceil(cols) * self.cell_h).next_power_of_two(),
            )
        };
        let mut best: Option<(u64, u32, u32, u32, u32)> = None;
        for cols in 1..=max_cols {
            let (w, h) = dimensions(cols);
            if w > MAX_DIM || h > MAX_DIM {
                continue;
            }
            let area = u64::from(w) * u64::from(h);
            let aspect_diff = w.abs_diff(h);
            let better = match best {
                None => true,
                Some((best_area, best_diff, _, _, _)) => {
                    area < best_area || (area == best_area && aspect_diff < best_diff)
                }
            };
            if better {
                best = Some((area, aspect_diff, cols, w, h));
            }
        }
        let (_, _, cols, width, height) = best.unwrap_or_else(|| {
            let (w, h) = dimensions(max_cols);
            (u64::from(w) * u64::from(h), w.abs_diff(h), max_cols, w, h)
        });
        debug_assert!(width <= MAX_DIM && height <= MAX_DIM);
        Some(Page {
            first_gid,
            glyph_count,
            cols,
            width,
            height,
        })
    }

    /// O(1) page lookup; callers keep DrawList order rather than sorting by page.
    pub fn locate(self, gid: u32) -> Option<(usize, u32, u32)> {
        if gid >= self.glyph_count {
            return None;
        }
        let index = gid / self.glyphs_per_page;
        let cols = if index + 1 == self.page_count() {
            self.last_cols
        } else {
            self.full_cols
        };
        let local = gid % self.glyphs_per_page;
        Some((
            index as usize,
            (local % cols) * self.cell_w,
            (local / cols) * self.cell_h,
        ))
    }

    /// Upload into a separate collection. The caller only replaces the resident
    /// font on success; on failure every completed new page is retired through
    /// the backend's normal GPU-safe recycling path, never directly freed.
    pub fn upload<T>(
        self,
        mut upload: impl FnMut(Page) -> Option<T>,
        mut recycle: impl FnMut(T),
    ) -> Option<Vec<T>> {
        let mut pages = Vec::with_capacity(self.page_count() as usize);
        for index in 0..self.page_count() {
            let page = self.page(index).unwrap();
            let Some(texture) = upload(page) else {
                for texture in pages {
                    recycle(texture);
                }
                return None;
            };
            pages.push(texture);
        }
        Some(pages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_layout(count: u16, w: u32, h: u32) {
        let layout = Layout::new(count, w, h).unwrap();
        let mut expected_first = 0;
        for index in 0..layout.page_count() {
            let page = layout.page(index).unwrap();
            assert_eq!(page.first_gid, expected_first);
            assert!(page.width.is_power_of_two() && page.height.is_power_of_two());
            assert!(page.width <= MAX_DIM && page.height <= MAX_DIM);
            for gid in page.first_gid..page.first_gid + page.glyph_count {
                let (actual_index, x, y) = layout.locate(gid).unwrap();
                assert_eq!(actual_index, index as usize);
                assert!(x + w <= page.width && y + h <= page.height);
                assert_eq!(x / w + (y / h) * page.cols, gid - page.first_gid);
            }
            expected_first += page.glyph_count;
        }
        assert_eq!(expected_first, count as u32);
        assert!(layout.locate(count as u32).is_none());
        assert!(layout.locate(u32::MAX).is_none());
        assert!(layout.page(layout.page_count()).is_none());
    }

    #[test]
    fn ascii_layout_minimizes_cdram_area() {
        let layout = Layout::new(96, 72, 72).unwrap();
        let page = layout.page(0).unwrap();
        assert_eq!(layout.page_count(), 1);
        // 7 cols * 72 = 504 <= 512, 14 rows * 72 = 1008 <= 1024 -> half the area of 1024x1024.
        assert_eq!(page.width * page.height, 512 * 1024);
        check_layout(96, 72, 72);
    }

    #[test]
    fn gb2312_density_two_and_maximum_gid_fit() {
        for (w, h) in [
            (24, 24),
            (32, 32),
            (36, 36),
            (48, 48),
            (72, 72),
            (24, 48),
            (128, 8),
            (8, 128),
            (2048, 2048),
        ] {
            check_layout(7500, w, h);
            check_layout(u16::MAX, w, h);
        }
    }

    #[test]
    fn boundary_and_small_final_page() {
        let capacity = (MAX_DIM / 32).pow(2);
        for count in [capacity - 1, capacity, capacity + 1, capacity * 2] {
            check_layout(count as u16, 32, 32);
        }
        let layout = Layout::new((capacity + 1) as u16, 32, 32).unwrap();
        let tail = layout.page(1).unwrap();
        assert_eq!((tail.glyph_count, tail.width, tail.height), (1, 32, 32));
        assert_eq!(layout.locate(capacity), Some((1, 0, 0)));
    }

    #[test]
    fn alternating_pages_preserve_draw_order() {
        let layout = Layout::new(7500, 32, 32).unwrap();
        let gids = [4096, 0, 7499, 4095, 4097, 1];
        let locations: Vec<_> = gids
            .into_iter()
            .map(|gid| layout.locate(gid).unwrap().0)
            .collect();
        assert_eq!(locations, [1, 0, 1, 0, 1, 0]);
    }

    #[test]
    fn invalid_cells_and_empty_atlas_are_rejected() {
        for (count, w, h) in [
            (0, 32, 32),
            (1, 0, 32),
            (1, 32, 0),
            (1, 2049, 1),
            (1, 1, 2049),
            (1, u32::MAX, u32::MAX),
        ] {
            assert!(Layout::new(count, w, h).is_none());
        }
    }

    #[test]
    fn partial_upload_recycles_new_pages_without_touching_resident() {
        let layout = Layout::new(7500, 72, 72).unwrap();
        for fail_at in 0..layout.page_count() {
            let mut resident = vec![90000, 90001];
            let mut recycled = Vec::new();
            let mut attempted = 0;
            let result = layout.upload(
                |page| {
                    attempted += 1;
                    (attempted - 1 != fail_at).then_some(page.first_gid)
                },
                |texture| recycled.push(texture),
            );
            if let Some(pages) = result {
                resident = pages;
            }
            assert_eq!(resident, [90000, 90001]);
            assert_eq!(attempted, fail_at + 1);
            assert_eq!(
                recycled,
                (0..fail_at)
                    .map(|i| layout.page(i).unwrap().first_gid)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn successful_upload_keeps_all_pages_and_recycles_nothing() {
        let layout = Layout::new(7500, 48, 48).unwrap();
        let pages = layout
            .upload(
                |page| Some(page.first_gid),
                |_| panic!("success must not retire new pages"),
            )
            .unwrap();
        assert_eq!(pages.len(), layout.page_count() as usize);
        assert_eq!(
            pages,
            (0..layout.page_count())
                .map(|i| layout.page(i).unwrap().first_gid)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn mrp_density_two_coverage_memory_budget() {
        // Actual 7400-glyph DroidSansFallbackFull atlas cells. CDRAM uses
        // 8-pixel row alignment and 256 KiB allocation granularity.
        // Min-area tail packing saves 2 MiB on (46,40) (16 MiB -> 14 MiB).
        for (w, h, page_count, mib) in [(34, 30, 2, 8), (46, 40, 4, 14), (44, 36, 3, 12)] {
            check_layout(7400, w, h);
            let layout = Layout::new(7400, w, h).unwrap();
            assert_eq!(layout.page_count(), page_count);
            let bytes: u32 = (0..layout.page_count())
                .map(|index| {
                    let page = layout.page(index).unwrap();
                    let bytes = page.width.div_ceil(8) * 8 * page.height;
                    bytes.div_ceil(256 * 1024) * (256 * 1024)
                })
                .sum();
            assert_eq!(bytes, mib * 1024 * 1024);
        }
    }
}
