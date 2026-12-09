//! Image formats the `image` crate cannot read: AVIF (AV1 through rav1d)
//! and JPEG XL (jxl-oxide). And the two page formats sites use, through
//! faster decoders than `image`'s own: WebP through zenwebp (two to three
//! times as fast on the sites' pages), JPEG through zenjpeg, which decodes
//! a tall strip on several threads (a 16-megapixel strip: 185 ms -> 72).
//! All pure Rust, so the build stays free of C libraries. Everything else,
//! and anything those two can't read, still goes through `image`.

use std::mem::MaybeUninit;
use std::ptr::NonNull;

use image::{DynamicImage, RgbaImage};

/// Decodes any page or cover format Vertika reads.
pub fn load(bytes: &[u8]) -> Result<DynamicImage, String> {
    if is_jxl(bytes) {
        return jxl(bytes);
    }
    if is_avif(bytes) {
        return avif(bytes);
    }
    if is_webp(bytes)
        && let Some(img) = webp(bytes)
    {
        return Ok(img);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && let Some(img) = jpeg(bytes)
    {
        return Ok(img);
    }
    image::load_from_memory(bytes).map_err(|e| e.to_string())
}

/// A JPEG through zenjpeg, as RGB, on several threads when it's big enough
/// (and has the restart markers that allow it). `None` hands it to `image`.
///
/// Its default 100-megapixel cap would send the tallest strips to the slow
/// decoder, so it's off; the memory cap (512 MB) still stops absurd files.
/// Chroma upsampling stays the smooth default: the nearest-neighbour one is
/// no faster on the sites' pages (Thunder's keep full-resolution colour).
fn jpeg(bytes: &[u8]) -> Option<DynamicImage> {
    let decoded = zenjpeg::decoder::Decoder::new()
        .output_format(zenjpeg::decoder::PixelFormat::Rgb)
        .max_pixels(0)
        .decode(bytes, enough::Unstoppable)
        .ok()?;
    let (w, h) = decoded.dimensions();
    image::RgbImage::from_raw(w, h, decoded.into_pixels_u8()?).map(DynamicImage::ImageRgb8)
}

fn is_webp(b: &[u8]) -> bool {
    b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP"
}

/// A still WebP through zenwebp, RGB unless it has alpha. `None` hands it to
/// `image` instead (an animated one, which shows its first frame there, or
/// one zenwebp can't read).
fn webp(bytes: &[u8]) -> Option<DynamicImage> {
    let info = zenwebp::decoder::ImageInfo::from_webp(bytes).ok()?;
    if info.has_animation {
        return None;
    }
    if info.has_alpha {
        let (px, w, h) = zenwebp::oneshot::decode_rgba(bytes).ok()?;
        RgbaImage::from_raw(w, h, px).map(DynamicImage::ImageRgba8)
    } else {
        let (px, w, h) = zenwebp::oneshot::decode_rgb(bytes).ok()?;
        image::RgbImage::from_raw(w, h, px).map(DynamicImage::ImageRgb8)
    }
}

/// A bare JPEG XL codestream or one in its ISOBMFF container.
pub(crate) fn is_jxl(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0x0A]) || b.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A])
}

/// An ISOBMFF file whose brands include AVIF.
pub(crate) fn is_avif(b: &[u8]) -> bool {
    if b.len() < 16 || &b[4..8] != b"ftyp" {
        return false;
    }
    let len = (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize).clamp(16, b.len());
    // Major brand at 8, minor version at 12, compatible brands from 16.
    std::iter::once(&b[8..12]).chain(b[16..len].chunks_exact(4)).any(|brand| brand == b"avif")
}

fn jxl(bytes: &[u8]) -> Result<DynamicImage, String> {
    use jxl_oxide::{EnumColourEncoding, JxlImage, PixelFormat, RenderingIntent};
    let mut img = JxlImage::builder().read(bytes).map_err(|e| format!("JPEG XL: {e}"))?;
    if img.pixel_format() == PixelFormat::Cmyk || img.pixel_format() == PixelFormat::Cmyka {
        return Err("JPEG XL: CMYK images are not supported".into());
    }
    img.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let render = img.render_frame(0).map_err(|e| format!("JPEG XL: {e}"))?;
    let fb = render.image_all_channels();
    let (w, h, ch) = (fb.width(), fb.height(), fb.channels());
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let bad = || "JPEG XL: bad image size".to_owned();
    // Opaque images stay three channels: a quarter less memory, and nothing
    // to premultiply later.
    if ch == 1 || ch == 3 {
        let mut out = Vec::with_capacity(w * h * 3);
        for px in fb.buf().chunks_exact(ch) {
            match ch {
                1 => out.extend_from_slice(&[to8(px[0]); 3]),
                _ => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2])]),
            }
        }
        return image::RgbImage::from_raw(w as u32, h as u32, out).map(DynamicImage::ImageRgb8).ok_or_else(bad);
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for px in fb.buf().chunks_exact(ch) {
        match ch {
            2 => out.extend_from_slice(&[to8(px[0]), to8(px[0]), to8(px[0]), to8(px[1])]),
            _ => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2]), to8(px[3])]),
        }
    }
    RgbaImage::from_raw(w as u32, h as u32, out).map(DynamicImage::ImageRgba8).ok_or_else(bad)
}

fn avif(bytes: &[u8]) -> Result<DynamicImage, String> {
    let data = avif_parse::read_avif(&mut &bytes[..]).map_err(|e| format!("AVIF: {e}"))?;
    let color = Av1Picture::decode(&data.primary_item)?;
    let Some(alpha) = &data.alpha_item else {
        let (w, h) = color.size();
        let px = color.to_pixels(3)?;
        return image::RgbImage::from_raw(w as u32, h as u32, px)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "AVIF: bad image size".into());
    };
    let (w, h) = color.size();
    let mut rgba = RgbaImage::from_raw(w as u32, h as u32, color.to_pixels(4)?).ok_or("AVIF: bad image size")?;
    let alpha = Av1Picture::decode(alpha)?;
    alpha.fill_alpha(&mut rgba, data.premultiplied_alpha)?;
    Ok(DynamicImage::ImageRgba8(rgba))
}

/// One row of an AV1 plane, read in place.
enum Samples<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}

impl Samples<'_> {
    fn get(&self, i: usize) -> u16 {
        match self {
            Samples::U8(s) => u16::from(s[i]),
            Samples::U16(s) => s[i],
        }
    }
}

/// One decoded AV1 frame, owned until dropped.
struct Av1Picture(rav1d::include::dav1d::picture::Dav1dPicture);

impl Drop for Av1Picture {
    fn drop(&mut self) {
        // SAFETY: the picture came from `dav1d_get_picture` and is released once.
        unsafe { rav1d::src::lib::dav1d_picture_unref(Some(NonNull::from(&mut self.0))) };
    }
}

impl Av1Picture {
    fn decode(obu: &[u8]) -> Result<Self, String> {
        use rav1d::include::dav1d::data::Dav1dData;
        use rav1d::src::lib::*;
        let fail = |what: &str, code: i32| format!("AVIF: {what} failed ({code})");
        // SAFETY: plain use of the dav1d C API: every out-pointer is valid
        // for writes, the context is closed on every path, and the input
        // buffer is one dav1d allocated and owns.
        unsafe {
            let mut settings = MaybeUninit::uninit();
            dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
            let mut settings = settings.assume_init();
            settings.n_threads = 1;
            settings.max_frame_delay = 1;
            let mut ctx = None;
            let r = dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(&mut settings)));
            if r.0 != 0 || ctx.is_none() {
                return Err(fail("decoder start", r.0));
            }
            let close = |ctx: &mut Option<_>| dav1d_close(Some(NonNull::from(ctx)));

            let mut data: Dav1dData = MaybeUninit::zeroed().assume_init();
            let buf = dav1d_data_create(Some(NonNull::from(&mut data)), obu.len());
            if buf.is_null() {
                close(&mut ctx);
                return Err("AVIF: out of memory".into());
            }
            std::ptr::copy_nonoverlapping(obu.as_ptr(), buf, obu.len());

            let mut pic = MaybeUninit::zeroed().assume_init();
            let mut result = Err(fail("decode", -1));
            // dav1d's "try again" is the platform's own -EAGAIN.
            const EAGAIN: i32 = -libc::EAGAIN;
            for _ in 0..64 {
                if data.sz > 0 {
                    let r = dav1d_send_data(ctx, Some(NonNull::from(&mut data)));
                    if r.0 != 0 && r.0 != EAGAIN {
                        result = Err(fail("decode", r.0));
                        break;
                    }
                }
                let r = dav1d_get_picture(ctx, Some(NonNull::from(&mut pic)));
                if r.0 == 0 {
                    result = Ok(Self(pic));
                    break;
                }
                if r.0 != EAGAIN || data.sz == 0 {
                    result = Err(fail("decode", r.0));
                    break;
                }
            }
            if data.sz > 0 {
                dav1d_data_unref(Some(NonNull::from(&mut data)));
            }
            close(&mut ctx);
            result
        }
    }

    fn size(&self) -> (usize, usize) {
        (self.0.p.w.max(0) as usize, self.0.p.h.max(0) as usize)
    }

    /// Row `y` of plane `plane`, `len` samples, borrowed from the picture
    /// (`None` when the decoder gave no such plane).
    fn row(&self, plane: usize, y: usize, len: usize) -> Option<Samples<'_>> {
        let base = self.0.data[plane]?;
        let stride = self.0.stride[(plane > 0) as usize];
        // SAFETY: rav1d planes hold `h` rows of at least `w` samples each
        // (halved for subsampled chroma), `stride` bytes apart, alive as
        // long as `self`.
        unsafe {
            let p = (base.as_ptr() as *const u8).offset(stride * y as isize);
            Some(if self.0.p.bpc > 8 {
                Samples::U16(std::slice::from_raw_parts(p as *const u16, len))
            } else {
                Samples::U8(std::slice::from_raw_parts(p, len))
            })
        }
    }

    /// The picture as 8-bit RGB (`channels` 3) or RGBA with opaque alpha (4).
    fn to_pixels(&self, channels: usize) -> Result<Vec<u8>, String> {
        use rav1d::include::dav1d::headers::*;
        let (w, h) = self.size();
        let seq = self.0.seq_hdr.ok_or("AVIF: missing sequence header")?;
        // SAFETY: the header lives as long as the picture.
        let seq = unsafe { seq.as_ref() };
        let layout = self.0.p.layout;
        let (sx, sy) = match layout {
            DAV1D_PIXEL_LAYOUT_I420 => (1, 1),
            DAV1D_PIXEL_LAYOUT_I422 => (1, 0),
            _ => (0, 0),
        };
        let gray = layout == DAV1D_PIXEL_LAYOUT_I400;
        let max = ((1u32 << self.0.p.bpc) - 1) as f32;
        let full = seq.color_range != 0;
        let scale = (1u32 << (self.0.p.bpc - 8)) as f32;
        let (y_off, y_range, c_range) =
            if full { (0.0, max, max) } else { (16.0 * scale, 219.0 * scale, 224.0 * scale) };
        let mid = (1u32 << (self.0.p.bpc - 1)) as f32;
        // Luma weights for the matrix (BT.601 when unspecified).
        let (kr, kb) = match seq.mtrx {
            DAV1D_MC_BT709 => (0.2126, 0.0722),
            DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => (0.2627, 0.0593),
            DAV1D_MC_SMPTE240 => (0.212, 0.087),
            DAV1D_MC_FCC => (0.30, 0.11),
            _ => (0.299, 0.114),
        };
        let identity = seq.mtrx == DAV1D_MC_IDENTITY;
        let kg = 1.0 - kr - kb;
        let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let missing = || "AVIF: the decoder returned no image plane".to_owned();
        let push = |out: &mut Vec<u8>, px: [u8; 3]| {
            out.extend_from_slice(&px);
            if channels == 4 {
                out.push(255);
            }
        };

        let cw = (w + sx) >> sx;
        let mut out = Vec::with_capacity(w * h * channels);
        for y in 0..h {
            let yr = self.row(0, y, w).ok_or_else(missing)?;
            let chroma = if gray {
                None
            } else {
                Some((self.row(1, y >> sy, cw).ok_or_else(missing)?, self.row(2, y >> sy, cw).ok_or_else(missing)?))
            };
            for x in 0..w {
                let luma = (yr.get(x) as f32 - y_off) / y_range;
                let Some((ur, vr)) = &chroma else {
                    let g = to8(luma);
                    push(&mut out, [g, g, g]);
                    continue;
                };
                let (u, v) = (ur.get(x >> sx) as f32, vr.get(x >> sx) as f32);
                if identity {
                    // GBR stored as Y=G, U=B, V=R, all three over the same
                    // range as the G (luma) plane.
                    let n = |c: f32| (c - y_off) / y_range;
                    push(&mut out, [to8(n(v)), to8(luma), to8(n(u))]);
                    continue;
                }
                let cb = (u - mid) / c_range;
                let cr = (v - mid) / c_range;
                let r = luma + 2.0 * (1.0 - kr) * cr;
                let b = luma + 2.0 * (1.0 - kb) * cb;
                let g = (luma - kr * r - kb * b) / kg;
                push(&mut out, [to8(r), to8(g), to8(b)]);
            }
        }
        Ok(out)
    }

    /// Writes this (luma-only) picture into `rgba`'s alpha channel.
    fn fill_alpha(&self, rgba: &mut RgbaImage, premultiplied: bool) -> Result<(), String> {
        let (w, h) = self.size();
        if (w as u32, h as u32) != rgba.dimensions() {
            return Ok(());
        }
        let max = ((1u32 << self.0.p.bpc) - 1) as f32;
        for y in 0..h {
            let row = self.row(0, y, w).ok_or("AVIF: the decoder returned no alpha plane")?;
            for x in 0..w {
                let a = row.get(x) as f32 / max;
                let px = rgba.get_pixel_mut(x as u32, y as u32);
                if premultiplied && a > 0.0 {
                    for c in &mut px.0[..3] {
                        *c = ((*c as f32 / a).min(255.0) + 0.5) as u8;
                    }
                }
                px.0[3] = (a * 255.0 + 0.5) as u8;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_through_zenjpeg() {
        let rgb = image::RgbImage::from_fn(96, 64, |x, y| image::Rgb([(x * 2) as u8, (y * 3) as u8, 120]));
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95).encode_image(&rgb).unwrap();
        let ours = jpeg(&bytes).expect("zenjpeg reads it");
        assert!(matches!(load(&bytes).unwrap(), DynamicImage::ImageRgb8(_)));
        // Lossy: close to the original, and to `image`'s own decoding.
        let theirs = image::load_from_memory(&bytes).unwrap().to_rgb8();
        let ours = ours.to_rgb8();
        assert_eq!(ours.dimensions(), (96, 64));
        let worst = ours.as_raw().iter().zip(theirs.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 8, "differs from image's decoding by up to {worst}");
        // Grayscale JPEGs come out as RGB too.
        let gray = image::GrayImage::from_fn(16, 16, |x, _| image::Luma([x as u8 * 16]));
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode_image(&gray).unwrap();
        assert_eq!(jpeg(&bytes).unwrap().to_rgb8().dimensions(), (16, 16));
    }

    #[test]
    fn webp_through_zenwebp() {
        let encode = |img: &DynamicImage| {
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::WebP).unwrap();
            out
        };
        // Opaque: RGB, pixel for pixel (lossless).
        let rgb = image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 * 4, y as u8 * 5, 200]));
        let bytes = encode(&DynamicImage::ImageRgb8(rgb.clone()));
        assert!(is_webp(&bytes));
        let got = webp(&bytes).expect("zenwebp reads it");
        assert_eq!(got.to_rgb8(), rgb);
        assert!(matches!(load(&bytes).unwrap(), DynamicImage::ImageRgb8(_)));
        // With alpha: RGBA, alpha kept.
        let rgba = image::RgbaImage::from_fn(32, 32, |x, y| image::Rgba([x as u8, y as u8, 9, (x * 8) as u8]));
        let got = load(&encode(&DynamicImage::ImageRgba8(rgba.clone()))).unwrap();
        assert_eq!(got.to_rgba8(), rgba);
    }

    #[test]
    fn sniffs_formats() {
        assert!(is_jxl(&[0xFF, 0x0A, 1, 2]));
        let mut avif = vec![0, 0, 0, 0x1C];
        avif.extend_from_slice(b"ftypmif1\0\0\0\0mif1avifmiaf");
        assert!(is_avif(&avif));
        assert!(!is_avif(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"));
    }

    /// Decodes sample files from `VERTIKA_CODEC_SAMPLES` (a folder of .avif
    /// and .jxl files with a .png reference beside each) when it is set.
    #[test]
    fn decodes_samples() {
        let Ok(dir) = std::env::var("VERTIKA_CODEC_SAMPLES") else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext != "avif" && ext != "jxl" {
                continue;
            }
            let t = std::time::Instant::now();
            let got = load(&std::fs::read(&p).unwrap()).unwrap().into_rgba8();
            let ms = t.elapsed().as_millis();
            let want = image::open(p.with_extension("png")).unwrap().into_rgba8();
            assert_eq!(got.dimensions(), want.dimensions(), "{}", p.display());
            let diff: u64 = got.as_raw().iter().zip(want.as_raw()).map(|(a, b)| a.abs_diff(*b) as u64).sum();
            let mean = diff as f64 / got.as_raw().len() as f64;
            eprintln!("{}: {}x{} in {ms} ms, mean diff {mean:.2}", p.display(), got.width(), got.height());
            assert!(mean < 4.0, "{}: mean diff {mean}", p.display());
        }
    }
}
