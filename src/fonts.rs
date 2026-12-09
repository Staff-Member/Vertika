//! The UI font: the system's own (Segoe UI on Windows) instead of egui's
//! thin built-in Ubuntu Light, which stays as a fallback for any glyph the
//! system font lacks. Titles use a semibold weight (`semibold`).

use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontId};

const SEMIBOLD: &str = "semibold";

/// (regular, semibold) font files to try, in order.
fn candidates() -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    let mut list = Vec::new();
    if let Some(windir) = std::env::var_os("WINDIR") {
        let fonts = std::path::Path::new(&windir).join("Fonts");
        list.push((fonts.join("segoeui.ttf"), fonts.join("seguisb.ttf")));
    }
    let dejavu = std::path::Path::new("/usr/share/fonts/truetype/dejavu");
    list.push((dejavu.join("DejaVuSans.ttf"), dejavu.join("DejaVuSans-Bold.ttf")));
    list
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let builtin = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let found = candidates().into_iter().find_map(|(regular, semibold)| {
        let regular = std::fs::read(regular).ok()?;
        Some((regular, std::fs::read(semibold).ok()))
    });
    let mut semibold_family = builtin.clone();
    if let Some((regular, semibold)) = found {
        fonts.font_data.insert("system".into(), Arc::new(FontData::from_owned(regular)));
        let mut family = vec!["system".to_owned()];
        family.extend(builtin.iter().cloned());
        semibold_family = family.clone();
        fonts.families.insert(FontFamily::Proportional, family);
        if let Some(bytes) = semibold {
            fonts.font_data.insert("system-semibold".into(), Arc::new(FontData::from_owned(bytes)));
            semibold_family.insert(0, "system-semibold".to_owned());
        }
    }
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semibold_family);
    ctx.set_fonts(fonts);
}

/// The semibold title font.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}
