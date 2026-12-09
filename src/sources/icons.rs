//! Each source's site icon, for the source lists. Fetched once from the
//! site (its largest PNG icon, else `/favicon.ico`) and kept in the data
//! folder, so later starts show it at once without asking the site.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

use super::Source;
use crate::net::{self, Http};

/// Pixels a side: sharp at 16–20 points on high-DPI screens.
const SIZE: u32 = 64;
/// The most read of one icon file (real ones are a few kB).
const ICON_MAX_BYTES: u64 = 2 * 1024 * 1024;

enum Slot {
    Loading,
    Ready(TextureHandle),
    Missing,
}

fn slots() -> &'static Mutex<HashMap<&'static str, Slot>> {
    static SLOTS: OnceLock<Mutex<HashMap<&'static str, Slot>>> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}

fn cache_file(id: &str) -> PathBuf {
    crate::library::data_dir().join("source-icons").join(format!("{id}.png"))
}

/// The source's icon, once loaded (starts loading it the first time).
pub fn get(ctx: &egui::Context, source: &Arc<dyn Source>) -> Option<TextureHandle> {
    let id = source.id();
    let mut map = slots().lock().unwrap();
    match map.get(id) {
        Some(Slot::Ready(t)) => return Some(t.clone()),
        Some(_) => return None,
        None => {}
    }
    map.insert(id, Slot::Loading);
    drop(map);
    let (ctx, source) = (ctx.clone(), source.clone());
    std::thread::Builder::new()
        .name("source icon".into())
        .spawn(move || {
            net::background_thread();
            let image = load(&*source);
            let slot = match image {
                Some(img) => Slot::Ready(ctx.load_texture(format!("source icon {id}"), img, TextureOptions::LINEAR)),
                None => Slot::Missing,
            };
            slots().lock().unwrap().insert(id, slot);
            ctx.request_repaint();
        })
        .ok();
    None
}

fn load(source: &dyn Source) -> Option<ColorImage> {
    let file = cache_file(source.id());
    let rgba = match std::fs::read(&file).ok().and_then(|b| image::load_from_memory(&b).ok()) {
        Some(img) => img.to_rgba8(),
        None => {
            let img = fetch(source.site())?;
            let _ = std::fs::create_dir_all(file.parent()?);
            let _ = img.save_with_format(&file, image::ImageFormat::Png);
            img
        }
    };
    let (w, h) = rgba.dimensions();
    Some(ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw()))
}

/// The site's icon, square, `SIZE` pixels a side.
fn fetch(site: &str) -> Option<image::RgbaImage> {
    // One client for every source's icon (its connections are reused).
    static HTTP: OnceLock<Http> = OnceLock::new();
    let http = HTTP.get_or_init(|| Http::new(Duration::ZERO));
    let mut candidates = http.text(site, &[]).map(|html| icon_links(site, &html)).unwrap_or_default();
    candidates.push(net::absolute(site, "/favicon.ico"));
    candidates.into_iter().find_map(|url| {
        // An icon is small: a huge answer isn't one, so stop reading early.
        let bytes = http.bytes(&url, &[], Some(ICON_MAX_BYTES)).ok()?;
        let img = image::load_from_memory(&bytes).ok()?;
        Some(image::imageops::resize(&img.to_rgba8(), SIZE, SIZE, image::imageops::FilterType::Lanczos3))
    })
}

/// The page's icon links, best first: the largest declared size, PNGs before
/// other kinds, SVGs (which can't be decoded) left out.
pub fn icon_links(site: &str, html: &str) -> Vec<String> {
    let doc = scraper::Html::parse_document(html);
    let mut found: Vec<(u32, bool, String)> = doc
        .select(crate::css!("link[rel][href]"))
        .filter_map(|l| {
            let rel = l.attr("rel")?.to_ascii_lowercase();
            if !rel.split_whitespace().any(|r| r == "icon" || r == "apple-touch-icon") {
                return None;
            }
            let href = l.attr("href")?.trim();
            let kind = l.attr("type").unwrap_or("").to_ascii_lowercase();
            let file = href.split(['?', '#']).next().unwrap_or(href).to_ascii_lowercase();
            if href.is_empty() || href.starts_with("data:") || kind.contains("svg") || file.ends_with(".svg") {
                return None;
            }
            let size = l
                .attr("sizes")
                .and_then(|s| s.split(['x', 'X']).next()?.trim().parse().ok())
                .unwrap_or(if rel.contains("apple-touch-icon") { 180 } else { 0 });
            let png = kind.contains("png") || href.to_ascii_lowercase().contains(".png");
            Some((size, png, net::absolute(site, href)))
        })
        .collect();
    found.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    found.into_iter().map(|(_, _, url)| url).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_best_icon() {
        let html = r#"<head>
            <link rel="icon" href="/favicon-16.png" sizes="16x16" type="image/png">
            <link rel="icon" href="/logo.svg" type="image/svg+xml">
            <link rel="apple-touch-icon" href="/apple.png">
            <link rel="shortcut icon" href="https://cdn.example.com/fav.ico">
            <link rel="stylesheet" href="/style.css">
        </head>"#;
        assert_eq!(
            icon_links("https://example.com", html),
            ["https://example.com/apple.png", "https://example.com/favicon-16.png", "https://cdn.example.com/fav.ico"]
        );
    }
}
