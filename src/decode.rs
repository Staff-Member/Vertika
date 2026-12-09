//! Background decoding. A small fixed pool of threads pulls page indices from
//! a priority list that the UI thread rewrites every frame, so pages that
//! scrolled out of interest are simply never picked up.
//!
//! Decoded pages are split into vertical tiles that fit the GPU's texture size
//! limit. Each tile carries one extra source row above and below it, and is
//! drawn with UVs that exclude that padding, so linear filtering at a tile
//! boundary samples the real neighbouring pixels instead of clamping.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use eframe::egui::{self, Color32, ColorImage};

use crate::open_log;
use crate::source::Chapter;

pub struct Tile {
    /// Source rows `y0..y1` of the page that this tile displays.
    pub y0: u32,
    pub y1: u32,
    /// Source row of the texture's first row (`y0 - 1`, or 0 at the top).
    pub tex_y0: u32,
    pub tex_h: u32,
    /// Decoded pixels, taken eagerly on upload when `cpu_budget_mb == 0`.
    pub image: Option<Arc<ColorImage>>,
}

impl Tile {
    pub fn tex_height(&self) -> u32 {
        self.tex_h
    }

    pub fn bytes(&self) -> usize {
        self.image.as_ref().map_or(0, |img| img.pixels.len() * 4)
    }
}

pub struct DecodedPage {
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
}

impl DecodedPage {
    pub fn bytes(&self) -> usize {
        self.tiles.iter().map(Tile::bytes).sum()
    }
}

pub struct Decoded {
    pub chapter: Arc<Chapter>,
    pub local: usize,
    pub result: Result<DecodedPage, String>,
    pub millis: f32,
}

/// The chapters on the strip, each with the strip index of its first page.
pub type Strip = Vec<(usize, Arc<Chapter>)>;

#[derive(Default)]
struct Queue {
    strip: Strip,
    generation: u64,
    /// Pages wanted, most urgent first.
    wanted: Vec<usize>,
    in_flight: HashSet<(usize, usize)>,
    max_side: u32,
    shutdown: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

pub struct Decoder {
    shared: Arc<Shared>,
    results: Receiver<Decoded>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Decoder {
    pub fn new(workers: usize, ctx: egui::Context) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
        });
        let (tx, results) = channel();
        let threads = (0..workers.max(1))
            .map(|i| {
                let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
                thread::Builder::new()
                    .name(format!("decode-{i}"))
                    .spawn(move || worker(&shared, &tx, &ctx))
                    .expect("spawn decode worker")
            })
            .collect();
        Self {
            shared,
            results,
            threads,
        }
    }

    /// Sets the chapters on the strip. A new `generation` means page indices
    /// changed, so queued and in-flight work is dropped; with the same
    /// generation (chapters appended at the end) it carries on.
    pub fn set_strip(&self, strip: Strip, generation: u64) {
        let mut q = self.shared.queue.lock().unwrap();
        q.strip = strip;
        if q.generation != generation {
            q.generation = generation;
            q.wanted.clear();
        }
    }

    /// Replaces the wanted list (most urgent first).
    pub fn set_wanted(&self, wanted: &[usize], max_side: u32) {
        let mut q = self.shared.queue.lock().unwrap();
        q.max_side = max_side;
        if q.wanted != wanted {
            q.wanted.clear();
            q.wanted.extend_from_slice(wanted);
            self.shared.wake.notify_all();
        }
    }

    pub fn pending(&self) -> (usize, usize) {
        let q = self.shared.queue.lock().unwrap();
        let unstarted = q
            .wanted
            .iter()
            .filter(|&&page| {
                let Some((start, chapter)) = q.strip.iter().rev().find(|(s, _)| *s <= page) else { return false };
                let local = page - start;
                if local >= chapter.pages.len() {
                    return false;
                }
                !q.in_flight.contains(&(Arc::as_ptr(chapter) as usize, local))
            })
            .count();
        (unstarted, q.in_flight.len())
    }

    pub fn try_recv(&self) -> Option<Decoded> {
        self.results.try_recv().ok()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
        // Idle workers stop at once; one still waiting on a slow download
        // (up to a minute) is left to end with the process rather than
        // holding up quitting.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && self.threads.iter().any(|t| !t.is_finished()) {
            thread::sleep(std::time::Duration::from_millis(10));
        }
        for t in self.threads.drain(..) {
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

fn worker(shared: &Shared, tx: &Sender<Decoded>, ctx: &egui::Context) {
    loop {
        let (chapter, generation, page, local, max_side, key) = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if q.shutdown {
                    return;
                }
                let next = q.wanted.iter().copied().find_map(|page| {
                    let (start, chapter) = q.strip
                        .iter()
                        .rev()
                        .find(|(start, _)| *start <= page)?;
                    let local = page - start;
                    if local >= chapter.pages.len() {
                        return None;
                    }
                    let key = (Arc::as_ptr(chapter) as usize, local);
                    if q.in_flight.contains(&key) {
                        return None;
                    }
                    Some((page, local, chapter.clone(), key))
                });
                if let Some((page, local, chapter, key)) = next {
                    q.in_flight.insert(key);
                    break (chapter, q.generation, page, local, q.max_side, key);
                }
                if let Some(page) = q.wanted.iter().copied().find(|p| {
                    !q.strip.iter().any(|(start, c)| *start <= *p && *p - *start < c.pages.len())
                }) {
                    // Not an image page (a chapter divider): never decode it.
                    q.wanted.retain(|&p| p != page);
                    continue;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        // While the chapter is still opening, its log gets this page's times.
        let _in = chapter.log.as_ref().filter(|l| l.live()).map(|l| l.enter());
        let start = Instant::now();
        let bytes = chapter.read_page(local).map_err(|e| e.to_string());
        open_log::took(start, || match &bytes {
            Ok(b) => format!("page {local}: got {}", open_log::size(b.len())),
            Err(e) => format!("page {local}: couldn't get it: {e}"),
        });
        let decoding = Instant::now();
        let got = bytes.is_ok();
        let result = bytes.and_then(|bytes| {
            let fix = |img| chapter.fix_page(local, img);
            decode(&bytes, max_side, chapter.is_scrambled(local).then_some(&fix as &dyn Fn(_) -> _))
        });
        if got {
            if result.is_err() {
                chapter.evict_cached_page(local);
            }
            open_log::took(decoding, || match &result {
                Ok(p) => format!("page {local}: decoded {}×{} into {} tiles", p.width, p.height, p.tiles.len()),
                Err(e) => format!("page {local}: decoding failed: {e}"),
            });
        }
        let millis = start.elapsed().as_secs_f32() * 1000.0;
        {
            let mut q = shared.queue.lock().unwrap();
            q.in_flight.remove(&key);
            if q.generation == generation {
                q.wanted.retain(|&p| p != page);
            }
        }
        if tx
            .send(Decoded {
                chapter,
                local,
                result,
                millis,
            })
            .is_err()
        {
            return;
        }
        ctx.request_repaint();
    }
}

/// Decodes into RGBA tiles no taller than `max_side` (including padding).
/// `unscramble` gets the full image first, for sites that scramble pages.
///
/// Opaque pages (every JPEG) stay RGB until each tile is built: converting
/// the whole page to RGBA first, then to `Color32`, took two extra passes
/// over tens of MB, about as long as the JPEG decode itself.
pub fn decode(
    bytes: &[u8],
    max_side: u32,
    unscramble: Option<&dyn Fn(image::RgbaImage) -> image::RgbaImage>,
) -> Result<DecodedPage, String> {
    use image::DynamicImage;
    let max_side = max_side.max(64);
    let mut img = crate::codecs::load(bytes)?;
    if let Some(fix) = unscramble {
        img = DynamicImage::ImageRgba8(fix(img.into_rgba8()));
    }
    if img.width() > max_side {
        // Wider than the GPU can hold in one texture: the only case where the
        // pixels are resampled. Real webtoon pages are far narrower than this.
        let h = (img.height() as u64 * max_side as u64 / img.width() as u64).max(1) as u32;
        img = img.resize_exact(max_side, h, image::imageops::FilterType::Lanczos3);
    }
    let img = match img {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => img,
        other if !other.color().has_alpha() => DynamicImage::ImageRgb8(other.into_rgb8()),
        other => DynamicImage::ImageRgba8(other.into_rgba8()),
    };
    let (width, height) = (img.width(), img.height());
    if width == 0 || height == 0 {
        return Err("empty image".into());
    }
    let make_tile = |(y0, y1): (u32, u32)| {
        let tex_y0 = y0.saturating_sub(1);
        let tex_y1 = (y1 + 1).min(height);
        let rows = tex_y0 as usize * width as usize..tex_y1 as usize * width as usize;
        let pixels: Vec<Color32> = match &img {
            DynamicImage::ImageRgb8(b) => b.as_raw()[rows.start * 3..rows.end * 3]
                .chunks_exact(3)
                .map(|p| Color32::from_rgb(p[0], p[1], p[2]))
                .collect(),
            DynamicImage::ImageRgba8(b) => b.as_raw()[rows.start * 4..rows.end * 4]
                .chunks_exact(4)
                .map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]))
                .collect(),
            _ => unreachable!("converted above"),
        };
        let size = [width as usize, (tex_y1 - tex_y0) as usize];
        Tile {
            y0,
            y1,
            tex_y0,
            tex_h: tex_y1 - tex_y0,
            image: Some(Arc::new(ColorImage::new(size, pixels))),
        }
    };
    let rows = split_rows(height, max_side);
    // A tall page's tiles are built on several threads at once (each is
    // independent): a 16-megapixel strip took 70 ms on one. They run on the
    // shared rayon pool rather than threads started for every page.
    let tiles: Vec<Tile> = if rows.len() >= 8 {
        use rayon::prelude::*;
        rows.into_par_iter().map(make_tile).collect()
    } else {
        rows.into_iter().map(make_tile).collect()
    };
    Ok(DecodedPage {
        width,
        height,
        tiles,
    })
}

/// Splits `0..height` into row ranges whose padded size fits `max_side`.
/// Tiles are capped at 512 rows so uploads stay small enough to spread over
/// frames and eviction stays fine-grained.
pub fn split_rows(height: u32, max_side: u32) -> Vec<(u32, u32)> {
    let step = (max_side.saturating_sub(2)).clamp(1, 512);
    (0..height.div_ceil(step))
        .map(|i| (i * step, ((i + 1) * step).min(height)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_cover_page_exactly() {
        for (h, max) in [
            (1, 8192),
            (2046, 2048),
            (2047, 2048),
            (30_000, 16384),
            (5000, 100),
        ] {
            let rows = split_rows(h, max);
            assert_eq!(rows.first().unwrap().0, 0);
            assert_eq!(rows.last().unwrap().1, h);
            for w in rows.windows(2) {
                assert_eq!(w[0].1, w[1].0);
            }
            assert!(rows.iter().all(|(a, b)| b - a + 2 <= max.max(3)));
        }
    }

    #[test]
    fn tiles_carry_neighbour_rows() {
        // 3 x 5000 image where every row has a distinct gray value.
        let mut img = image::RgbaImage::new(3, 5000);
        for (_, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(y % 251) as u8, 0, 0, 255]);
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let page = decode(&png, 2048, None).unwrap();
        assert_eq!((page.width, page.height), (3, 5000));
        assert!(page.tiles.len() >= 3);
        for t in &page.tiles {
            assert_eq!(t.tex_y0, t.y0.saturating_sub(1));
            let first = t.image.as_ref().unwrap().pixels[0].r() as u32;
            assert_eq!(first, t.tex_y0 % 251);
            assert!(t.tex_height() <= 2048);
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// Real pages from each source, timed stage by stage:
    /// `cargo test --release bench_real_pages -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_real_pages() {
        for s in crate::sources::all() {
            let Ok(list) = s.popular(1) else { continue };
            let Some(first) = list.series.first() else { continue };
            let Ok(d) = s.series(&first.key) else { continue };
            let Some(ch) = d.chapters.first() else { continue };
            let Ok(pages) = s.pages(&ch.key) else { continue };
            for p in pages.iter().skip(1).take(2) {
                let Ok(bytes) = s.image(&p.url, None) else { continue };
                let kind = match &bytes[..4.min(bytes.len())] {
                    [0xFF, 0xD8, ..] => "jpeg",
                    [0x89, b'P', ..] => "png",
                    [b'R', b'I', ..] => "webp",
                    _ => "other",
                };
                let t = Instant::now();
                let img = crate::codecs::load(&bytes).unwrap();
                let load = t.elapsed();
                let (w, h) = (img.width(), img.height());
                let t = Instant::now();
                let page = decode(&bytes, 16384, None).unwrap();
                let total = t.elapsed();
                println!(
                    "{:<12} {kind:<5} {:>6} kB {w}x{h} ({:.1} MP): load {:>4} ms, load+tiles {:>4} ms, {} tiles",
                    s.id(),
                    bytes.len() / 1024,
                    (w * h) as f64 / 1e6,
                    load.as_millis(),
                    total.as_millis(),
                    page.tiles.len()
                );
            }
        }
    }
}
