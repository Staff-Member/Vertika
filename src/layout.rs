//! Strip layout in physical (device) pixels.
//!
//! Every page edge is rounded to a whole device pixel once, here, and adjacent
//! pages share the same edge value. Drawing therefore never leaves a gap or an
//! overlap between pages, whatever the scale, and the scroll offset used for
//! drawing is also a whole number of device pixels.

pub struct Layout {
    /// Width every page is drawn at, in device pixels.
    pub width: u32,
    /// `edges[i]..edges[i + 1]` is page i's vertical span; `edges.len() == n + 1`.
    edges: Vec<i64>,
}

impl Layout {
    pub fn new(sizes: impl Iterator<Item = (u32, u32)>, width: u32) -> Self {
        let mut edges = vec![0i64];
        let mut exact = 0.0f64;
        for (w, h) in sizes {
            exact += width as f64 * h as f64 / w.max(1) as f64;
            edges.push(exact.round() as i64);
        }
        Self { width, edges }
    }

    pub fn len(&self) -> usize {
        self.edges.len() - 1
    }

    pub fn total(&self) -> i64 {
        *self.edges.last().unwrap()
    }

    pub fn top(&self, page: usize) -> i64 {
        self.edges[page]
    }

    pub fn bottom(&self, page: usize) -> i64 {
        self.edges[page + 1]
    }

    /// The page containing device-pixel row `y` (clamped to the strip).
    pub fn page_at(&self, y: i64) -> usize {
        let n = self.len();
        if n == 0 {
            return 0;
        }
        self.edges
            .partition_point(|&e| e <= y)
            .saturating_sub(1)
            .min(n - 1)
    }

    /// Row `src_y` of a page whose source height is `src_h`, mapped to a strip
    /// row. Used for tile boundaries inside a page, so neighbouring tiles agree.
    pub fn row_in_page(&self, page: usize, src_y: u32, src_h: u32) -> i64 {
        let (top, bottom) = (self.top(page), self.bottom(page));
        top + ((bottom - top) as f64 * src_y as f64 / src_h.max(1) as f64).round() as i64
    }

    /// A position as (page, offset normalized by strip width), for keeping the
    /// reader's place when the layout changes or page sizes are discovered.
    pub fn anchor(&self, y: f64) -> (usize, f64) {
        let page = self.page_at(y.floor() as i64);
        let top = self.top(page) as f64;
        let dy = (y - top).max(0.0);
        (page, dy / self.width.max(1) as f64)
    }

    pub fn resolve(&self, (page, dy_norm): (usize, f64)) -> f64 {
        if self.len() == 0 {
            return 0.0;
        }
        let page = page.min(self.len() - 1);
        let (top, bottom) = (self.top(page) as f64, self.bottom(page) as f64);
        let dy = dy_norm * self.width as f64;
        top + dy.min((bottom - top).max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_are_contiguous_and_rounded() {
        let l = Layout::new([(800, 1280), (800, 1281), (690, 2000)].into_iter(), 1001);
        assert_eq!(l.top(0), 0);
        for i in 0..l.len() - 1 {
            assert_eq!(l.bottom(i), l.top(i + 1));
        }
        assert_eq!(l.bottom(0), 1602); // 1001 * 1280 / 800 = 1601.6
        // Rounding is done on the running total, so error never accumulates.
        let exact = 1001.0 * (1280.0 / 800.0 + 1281.0 / 800.0 + 2000.0 / 690.0);
        assert!((l.total() as f64 - exact).abs() <= 0.5);
    }

    #[test]
    fn page_lookup() {
        let l = Layout::new([(100, 100), (100, 50), (100, 200)].into_iter(), 100);
        assert_eq!(l.page_at(-5), 0);
        assert_eq!(l.page_at(0), 0);
        assert_eq!(l.page_at(99), 0);
        assert_eq!(l.page_at(100), 1);
        assert_eq!(l.page_at(150), 2);
        assert_eq!(l.page_at(10_000), 2);
    }

    #[test]
    fn anchor_round_trip_across_widths() {
        let sizes = [(800, 12000), (800, 9000), (720, 3000)];
        let a = Layout::new(sizes.into_iter(), 800);
        let b = Layout::new(sizes.into_iter(), 1200);
        let anchor = a.anchor(15_000.0);
        assert_eq!(anchor.0, 1);
        let y = b.resolve(anchor);
        assert!((y - 15_000.0 * 1.5).abs() < 1.0);
    }

    #[test]
    fn anchor_stays_fixed_when_page_height_expands() {
        // Page 0 is known (1000px high). Page 1 is an unprobed placeholder (1200px high).
        let a = Layout::new([(800, 1000), (800, 1200)].into_iter(), 800);
        // User is scrolled 400px into Page 1 (at y = 1400.0).
        let anchor = a.anchor(1400.0);
        assert_eq!(anchor.0, 1);

        // Page 1 probe/decode finishes: it's a 15,000px webtoon image!
        let b = Layout::new([(800, 1000), (800, 15000)].into_iter(), 800);
        let y = b.resolve(anchor);
        // Position must STILL be 1400.0 (400px into Page 1), NOT catapulted forward.
        assert_eq!(y, 1400.0);
    }

    #[test]
    fn anchor_shifts_when_preceding_page_height_expands() {
        // Page 0 was 1000px, expands to 5000px.
        let a = Layout::new([(800, 1000), (800, 1200)].into_iter(), 800);
        let anchor = a.anchor(1400.0); // 400px into Page 1

        let b = Layout::new([(800, 5000), (800, 15000)].into_iter(), 800);
        let y = b.resolve(anchor);
        // Page 1 now starts at 5000, and user is 400px into Page 1 => y = 5400.0!
        assert_eq!(y, 5400.0);
    }

    #[test]
    fn tile_rows_hit_page_edges() {
        let l = Layout::new([(800, 5000)].into_iter(), 640);
        assert_eq!(l.row_in_page(0, 0, 5000), 0);
        assert_eq!(l.row_in_page(0, 5000, 5000), l.bottom(0));
    }
}
