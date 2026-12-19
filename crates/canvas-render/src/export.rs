//! Headless exports: ~10 ms PNG screenshots of artboards (whole or cropped to an element) and
//! native multi-page vector PDFs with real, selectable text via Skia's PDF backend.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyrender_skia::SkiaSceneCache;
use canvas_html::ArtboardDoc;
use canvas_model::Rect;
use skia_safe::{
    AlphaType, ColorType, Image, ImageInfo, Picture, Rect as SkRect, image::CachingHint, pdf,
};

pub use crate::pdf_optimize::PdfCompression;

use crate::artboard::{
    ARTBOARD_BACKDROP, RenderError, paint_doc_direct, raster_surface, record_doc_picture,
    record_doc_picture_batched,
};

/// Smallest screenshot scale (device px per CSS px).
pub const MIN_SHOT_SCALE: f32 = 0.1;
/// Largest screenshot scale.
pub const MAX_SHOT_SCALE: f32 = 4.0;

/// PDF points per CSS pixel: a 1920×1080 artboard becomes a 960×540 pt page, the standard
/// 13.33×7.5 in widescreen presentation slide.
pub const PDF_POINTS_PER_CSS_PX: f32 = 0.5;

/// DPI Skia uses for the few effects PDF cannot express natively (blurred shadows, filters).
/// At 0.5 pt/CSS px, 150 DPI renders a 1920×1080 (13.33×7.5 in) slide at 2000×1125 px —
/// above 1:1 CSS px for soft blur masks/filters while using 4× fewer pixels than 300 DPI.
/// Text, paths, borders, and vector SVGs remain infinite-resolution vectors.
const PDF_RASTER_DPI: f32 = 150.0;

/// JPEG quality for opaque rasterized images in PDF (matches Chromium's Skia PDF encoder;
/// Skia's default `101` forces lossless Flate even for photographic and blurred layers).
const PDF_ENCODING_QUALITY: i32 = 90;

/// Skia sentinel requesting lossless `FlateDecode` for embedded images so
/// [`PdfCompression::Share`] can run a single Lanczos3 + baseline JPEG pass on photos without
/// double lossy encoding, while keeping QR codes, line art, and small assets lossless.
const PDF_ENCODING_QUALITY_LOSSLESS: i32 = 101;

/// Maximum pixel scratch buffer capacity kept alive per thread (64 MiB). Larger one-off shots
/// release the buffer afterwards so peak memory is not retained permanently.
const MAX_SCRATCH_PIXEL_BYTES: usize = 64 * 1024 * 1024;

/// Maximum width/height of the per-thread reusable raster screenshot surface.
const MAX_SCRATCH_SURFACE_EDGE: i32 = 4096;

/// An encoded screenshot.
#[derive(Debug, Clone)]
pub struct ShotResult {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

thread_local! {
    /// Font/typeface/image cache reused by headless exports on this thread (creating a
    /// `SkiaSceneCache` builds a system `FontMgr`, which is too slow to do per screenshot).
    static SCENE_CACHE: RefCell<SkiaSceneCache> = RefCell::new(SkiaSceneCache::new());
    /// Scratch pixel buffer reused across PNG encodes to avoid per-shot multi-MB allocations.
    static PIXEL_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// Reusable raster surface for repeated screenshots at matching dimensions (up to 4096²).
    static SURFACE_SCRATCH: RefCell<Option<(i32, i32, skia_safe::Surface)>> =
        const { RefCell::new(None) };
}

fn with_scene_cache<R>(f: impl FnOnce(&mut SkiaSceneCache) -> R) -> R {
    SCENE_CACHE.with(|cache| f(&mut cache.borrow_mut()))
}

/// Records `doc` into a CSS-pixel picture (`0..viewport[0] × 0..viewport[1]`) using this
/// thread's shared scene cache. Prefer [`crate::artboard::ArtboardCache::get_or_render`] when a
/// cache is at hand.
pub fn record_artboard_picture(doc: &mut ArtboardDoc) -> Result<Picture, RenderError> {
    with_scene_cache(|cache| record_doc_picture(cache, doc))
}

fn sanitize_shot_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_SHOT_SCALE, MAX_SHOT_SCALE)
    } else {
        1.0
    }
}

/// The part of a `viewport`-sized artboard a screenshot covers, in CSS px.
fn shot_region(viewport: [u32; 2], crop: Option<Rect>) -> Result<SkRect, RenderError> {
    let [vw, vh] = viewport;
    let full = SkRect::from_wh(vw as f32, vh as f32);
    let Some(crop) = crop else {
        return Ok(full);
    };
    let invalid = || RenderError::InvalidCrop {
        x: crop.x,
        y: crop.y,
        w: crop.w,
        h: crop.h,
        viewport_w: vw,
        viewport_h: vh,
    };
    let finite = [crop.x, crop.y, crop.w, crop.h]
        .iter()
        .all(|v| v.is_finite());
    if !finite || crop.w <= 0.0 || crop.h <= 0.0 {
        return Err(invalid());
    }
    let mut region = SkRect::from_xywh(crop.x as f32, crop.y as f32, crop.w as f32, crop.h as f32);
    if !region.intersect(full) || region.width() < 0.5 || region.height() < 0.5 {
        return Err(invalid());
    }
    Ok(region)
}

fn output_size(region: &SkRect, scale: f32) -> (i32, i32) {
    (
        (region.width() * scale).round().max(1.0) as i32,
        (region.height() * scale).round().max(1.0) as i32,
    )
}

/// Encodes a raster image as PNG: `fdeflate` fast compression with the Paeth filter, as RGB
/// when every pixel is opaque (screenshots) and RGBA otherwise. On 1920×1080 slides this takes
/// ~5 ms versus ~9–11 ms for libpng at zlib level 1 and ~60 ms at libpng's defaults, with
/// files within ~20% of level 1's size.
pub fn encode_png(image: &Image) -> Result<Vec<u8>, RenderError> {
    encode_png_inner(image, false)
}

fn encode_png_inner(image: &Image, guaranteed_opaque: bool) -> Result<Vec<u8>, RenderError> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};

    let encode_err = || RenderError::Encode { format: "PNG" };
    let (width, height) = (image.width(), image.height());
    if width <= 0 || height <= 0 {
        return Err(encode_err());
    }
    let info = ImageInfo::new(
        (width, height),
        ColorType::RGBA8888,
        AlphaType::Unpremul,
        None,
    );
    let row_bytes = (width as usize).checked_mul(4).ok_or_else(encode_err)?;
    let needed = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(encode_err)?;

    PIXEL_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        let result = (|| -> Result<Vec<u8>, RenderError> {
            if buf.len() < needed {
                buf.resize(needed, 0);
            }
            let pixels = &mut buf[..needed];
            if !image.read_pixels(&info, pixels, row_bytes, (0, 0), CachingHint::Allow) {
                return Err(encode_err());
            }
            let is_opaque = guaranteed_opaque || pixels.chunks_exact(4).all(|p| p[3] == u8::MAX);
            let (data_len, color) = if is_opaque {
                // Drop the constant alpha channel in place: 25% less data to filter and deflate.
                let mut write = 0;
                for read in (0..needed).step_by(4) {
                    pixels[write] = pixels[read];
                    pixels[write + 1] = pixels[read + 1];
                    pixels[write + 2] = pixels[read + 2];
                    write += 3;
                }
                (write, image::ExtendedColorType::Rgb8)
            } else {
                (needed, image::ExtendedColorType::Rgba8)
            };
            let mut png = Vec::with_capacity(data_len / 6);
            PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Paeth)
                .write_image(&pixels[..data_len], width as u32, height as u32, color)
                .map_err(|_| encode_err())?;
            Ok(png)
        })();
        if buf.capacity() > MAX_SCRATCH_PIXEL_BYTES {
            *buf = Vec::new();
        }
        result
    })
}

/// Runs `draw` onto a `width × height` raster surface cleared with [`ARTBOARD_BACKDROP`],
/// reusing a thread-local scratch surface for dimensions up to 4096×4096, and encodes the
/// result as an opaque PNG.
fn render_surface_png(
    width: i32,
    height: i32,
    draw: impl FnOnce(&skia_safe::Canvas) -> Result<(), RenderError>,
) -> Result<Vec<u8>, RenderError> {
    let run = |surface: &mut skia_safe::Surface| -> Result<Vec<u8>, RenderError> {
        let canvas = surface.canvas();
        let save_count = canvas.save();
        canvas.clear(ARTBOARD_BACKDROP);
        let drawn = draw(canvas);
        surface.canvas().restore_to_count(save_count);
        drawn?;
        let snapshot = surface.image_snapshot();
        encode_png_inner(&snapshot, true)
    };
    if width <= MAX_SCRATCH_SURFACE_EDGE && height <= MAX_SCRATCH_SURFACE_EDGE {
        SURFACE_SCRATCH.with(|cell| {
            let mut slot = cell.borrow_mut();
            let matches = matches!(
                slot.as_ref(),
                Some((w, h, _)) if *w == width && *h == height
            );
            if !matches {
                *slot = None;
                let surface = raster_surface(width, height)?;
                *slot = Some((width, height, surface));
            }
            let (_, _, surface) = slot.as_mut().expect("scratch surface populated");
            run(surface)
        })
    } else {
        let mut surface = raster_surface(width, height)?;
        run(&mut surface)
    }
}

/// Screenshots an already recorded CSS-pixel artboard `picture` (e.g. from
/// [`crate::artboard::ArtboardCache::get_or_render`]): only rasterisation and PNG encoding run.
pub fn render_picture_png(
    picture: &Picture,
    viewport: [u32; 2],
    scale: f32,
    crop: Option<Rect>,
) -> Result<ShotResult, RenderError> {
    let [vw, vh] = viewport;
    if vw == 0 || vh == 0 {
        return Err(RenderError::EmptyViewport {
            width: vw,
            height: vh,
        });
    }
    let scale = sanitize_shot_scale(scale);
    let region = shot_region(viewport, crop)?;
    let (width, height) = output_size(&region, scale);
    let png = render_surface_png(width, height, |canvas| {
        canvas.scale((scale, scale));
        canvas.translate((-region.left, -region.top));
        canvas.clip_rect(SkRect::from_wh(vw as f32, vh as f32), None, true);
        canvas.draw_picture(picture, None, None);
        Ok(())
    })?;
    Ok(ShotResult {
        png,
        width: width as u32,
        height: height as u32,
    })
}

/// Renders `doc` to PNG at `scale` device px per CSS px (clamped to `0.1..=4`), optionally
/// cropped to `crop` (CSS px, clipped to the artboard). Transparent roots show
/// [`ARTBOARD_BACKDROP`] white, as in a browser. Uses Chromium's text contrast/gamma.
pub fn render_artboard_png(
    doc: &mut ArtboardDoc,
    scale: f32,
    crop: Option<Rect>,
) -> Result<ShotResult, RenderError> {
    let scale = sanitize_shot_scale(scale);
    // Fast path: a full-frame shot at the document's own scale paints straight into the
    // surface, skipping the picture round-trip.
    if crop.is_none() && f64::from(scale - doc.scale).abs() < 1e-6 {
        let [width, height] = doc.physical_size();
        let (w, h) = (width as i32, height as i32);
        let png = render_surface_png(w, h, |canvas| {
            with_scene_cache(|cache| paint_doc_direct(cache, canvas, doc))
        })?;
        return Ok(ShotResult { png, width, height });
    }
    let picture = record_artboard_picture(doc)?;
    render_picture_png(&picture, doc.viewport, scale, crop)
}

pub(crate) fn write_pdf_raw(
    pages: &[(Picture, [u32; 2])],
    title: &str,
    encoding_quality: i32,
) -> Vec<u8> {
    let metadata = pdf::Metadata {
        title: title.to_owned(),
        creator: "napkin-canvas".to_owned(),
        raster_dpi: Some(PDF_RASTER_DPI),
        encoding_quality: Some(encoding_quality),
        ..Default::default()
    };
    let mut out = Vec::new();
    {
        let mut document = pdf::new_document(&mut out, Some(&metadata));
        for (picture, [vw, vh]) in pages {
            let size = (
                *vw as f32 * PDF_POINTS_PER_CSS_PX,
                *vh as f32 * PDF_POINTS_PER_CSS_PX,
            );
            let mut on_page = document.begin_page(size, None);
            let canvas = on_page.canvas();
            // The CSS-px picture is replayed under a 0.5 scale: glyphs stay glyphs (embedded,
            // subsetted fonts with ToUnicode maps, so text is selectable and searchable) and
            // paths stay vector paths.
            canvas.scale((PDF_POINTS_PER_CSS_PX, PDF_POINTS_PER_CSS_PX));
            canvas.clip_rect(SkRect::from_wh(*vw as f32, *vh as f32), None, true);
            canvas.draw_picture(picture, None, None);
            document = on_page.end_page();
        }
        document.close();
    }
    crate::pdf_compat::restore_offsets(out)
}

fn write_pdf(pages: &[(Picture, [u32; 2])], title: String, compression: PdfCompression) -> Vec<u8> {
    let encoding_quality = match compression {
        PdfCompression::Original | PdfCompression::Lossless => PDF_ENCODING_QUALITY,
        PdfCompression::Share => PDF_ENCODING_QUALITY_LOSSLESS,
    };
    let normalized = postprocess_pdf(crate::pdf_compat::repair(write_pdf_raw(
        pages,
        &title,
        encoding_quality,
    )));
    let (out, stats) = crate::pdf_optimize::optimize_pdf_with_stats(
        normalized,
        compression,
        compression == PdfCompression::Share,
    );
    // Because Share runs Skia at lossless encoding_quality=101 to avoid double-encoding photos and
    // to keep QR/line art sharp, a deck dominated by small noisy RGB thumbnails (skipped by Share)
    // could occasionally exceed a lossless-compacted q90 original. Guard against that whenever
    // untouched Flate RGB bytes are non-trivial relative to downscaled photo area.
    if compression == PdfCompression::Share
        && stats.kept_skia_flate_rgb_bytes >= 4096
        && stats.kept_skia_flate_rgb_bytes.saturating_mul(16) > stats.resized_photo_pixels
    {
        let baseline = postprocess_pdf(crate::pdf_compat::repair(write_pdf_raw(
            pages,
            &title,
            PDF_ENCODING_QUALITY,
        )));
        let (baseline_opt, _) =
            crate::pdf_optimize::optimize_pdf_with_stats(baseline, PdfCompression::Lossless, false);
        if baseline_opt.len() < out.len() {
            return baseline_opt;
        }
    }
    out
}

/// Minimum stream payload size (bytes) eligible for lossless PDF stream deduplication.
const MIN_DEDUP_STREAM_BYTES: usize = 128;

/// Maximum xref table size accepted by [`postprocess_pdf`] before bailing out untouched.
pub(crate) const MAX_DEDUP_PDF_OBJECTS: usize = 1_000_000;

/// Maximum decompressed `/SMask` Form XObject stream size (bytes) normalized in memory.
const MAX_SMASK_FORM_STREAM_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

pub(crate) fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

pub(crate) fn is_pdf_boundary(b: u8) -> bool {
    is_pdf_ws(b) || is_pdf_delim(b)
}

pub(crate) fn skip_pdf_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_pdf_ws(bytes[i]) {
        i += 1;
    }
    i
}

/// Skips a PDF comment (`%...`), literal string (`(...)` with nested parens and escapes),
/// hex string (`<...>`), or `/Name` starting at `i`. Returns the index immediately after the
/// token, or `None` if `bytes[i]` does not start one (note `<<` returns `None`).
pub(crate) fn skip_pdf_opaque(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes.get(i).copied()? {
        b'%' => {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'\n' && bytes[j] != b'\r' {
                j += 1;
            }
            Some(j)
        }
        b'(' => {
            let mut j = i + 1;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'\\' => j = (j + 2).min(bytes.len()),
                    b'(' => {
                        depth += 1;
                        j += 1;
                    }
                    b')' => {
                        depth -= 1;
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            Some(j)
        }
        b'<' if bytes.get(i + 1) != Some(&b'<') => {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'>' {
                    return Some(j + 1);
                }
                j += 1;
            }
            Some(j)
        }
        b'/' => {
            let mut j = i + 1;
            while j < bytes.len() && !is_pdf_boundary(bytes[j]) {
                j += 1;
            }
            Some(j)
        }
        _ => None,
    }
}

/// Reads an unsigned ASCII integer starting at `i`, returning `(value, next_index)`.
pub(crate) fn parse_ascii_usize(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    let val = std::str::from_utf8(&bytes[i..j]).ok()?.parse().ok()?;
    Some((val, j))
}

/// Parses a direct `/Length <N>` entry at dictionary nesting depth 1, returning the parsed length
/// and the exact byte range of the `<N>` digits within `dict_region`.
/// Returns `None` if `/Length` is absent or is an indirect reference (`<N> <G> R`).
fn find_direct_stream_length(dict_region: &[u8]) -> Option<(usize, usize, usize)> {
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut found = None;
    while i < dict_region.len() {
        if let Some(next) = skip_pdf_opaque(dict_region, i) {
            if depth == 1 && &dict_region[i..next] == b"/Length" {
                let v_start = skip_pdf_ws(dict_region, next);
                let (len, v_end) = parse_ascii_usize(dict_region, v_start)?;
                if v_end < dict_region.len() && !is_pdf_boundary(dict_region[v_end]) {
                    return None;
                }
                // Reject indirect `/Length <id> <gen> R`.
                if parse_indirect_ref(dict_region, v_start).is_some() {
                    return None;
                }
                found = Some((len, v_start, v_end));
                i = v_end;
                continue;
            }
            i = next;
            continue;
        }
        if dict_region[i..].starts_with(b"<<") {
            depth += 1;
            i += 2;
        } else if dict_region[i..].starts_with(b">>") {
            depth = depth.checked_sub(1)?;
            i += 2;
        } else {
            i += 1;
        }
    }
    found
}

/// Parses a single direct integer `/Length <N>` entry at dictionary nesting depth 1.
/// Returns `None` if `/Length` is absent or is an indirect reference (`<N> <G> R`).
fn parse_direct_stream_length(dict_region: &[u8]) -> Option<usize> {
    find_direct_stream_length(dict_region).map(|(len, _, _)| len)
}

/// Parses an indirect object reference `<id> 0 R` starting at `i`, returning `(id, next_index)`.
pub(crate) fn parse_indirect_ref(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let (id, id_end) = parse_ascii_usize(bytes, i)?;
    if id_end >= bytes.len() || !is_pdf_ws(bytes[id_end]) {
        return None;
    }
    let g_start = skip_pdf_ws(bytes, id_end);
    if bytes.get(g_start) != Some(&b'0') || !bytes.get(g_start + 1).is_some_and(|&b| is_pdf_ws(b)) {
        return None;
    }
    let r_start = skip_pdf_ws(bytes, g_start + 1);
    if bytes.get(r_start) == Some(&b'R')
        && bytes.get(r_start + 1).is_none_or(|&b| is_pdf_boundary(b))
    {
        Some((id, r_start + 1))
    } else {
        None
    }
}

/// Parses a PDF numeric token (integer or fixed-point real, rejecting exponent notation and
/// `NaN`/`inf`) starting at `i`, returning `(value, next_index)`.
fn parse_pdf_f64(bytes: &[u8], i: usize) -> Option<(f64, usize)> {
    let mut j = i;
    let mut digits = 0usize;
    let mut dots = 0usize;
    while j < bytes.len() {
        match bytes[j] {
            b'+' | b'-' if j == i => j += 1,
            b'0'..=b'9' => {
                digits += 1;
                j += 1;
            }
            b'.' if dots == 0 => {
                dots += 1;
                j += 1;
            }
            _ => break,
        }
    }
    if digits == 0 || (j < bytes.len() && !is_pdf_boundary(bytes[j])) {
        return None;
    }
    let val: f64 = std::str::from_utf8(&bytes[i..j]).ok()?.parse().ok()?;
    val.is_finite().then_some((val, j))
}

/// Formats a finite `f64` as a PDF 32000-1 §7.3.3 real/integer (never scientific notation).
fn format_pdf_f64(v: f64) -> String {
    let s = format!("{v:.15}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// Splits a live indirect object body (starting after `<id> 0 obj`) to locate an optional
/// `(dict_slice, stream_start, stream_end)` where offsets are relative to the full object slice.
/// Returns `Err(())` if a malformed or indirect-length stream is seen.
pub(crate) fn locate_object_stream(
    raw: &[u8],
    body_start: usize,
) -> Result<Option<(&[u8], usize, usize)>, ()> {
    let mut i = body_start;
    let mut depth = 0usize;
    while i < raw.len() {
        if let Some(next) = skip_pdf_opaque(raw, i) {
            i = next;
            continue;
        }
        if raw[i..].starts_with(b"<<") {
            depth += 1;
            i += 2;
            continue;
        }
        if raw[i..].starts_with(b">>") {
            depth = depth.checked_sub(1).ok_or(())?;
            i += 2;
            continue;
        }
        if depth == 0
            && raw[i..].starts_with(b"stream")
            && (i == body_start || is_pdf_boundary(raw[i - 1]))
        {
            let after_kw = i + 6;
            let data_start = if raw[after_kw..].starts_with(b"\r\n") {
                after_kw + 2
            } else if raw[after_kw..].starts_with(b"\n") {
                after_kw + 1
            } else {
                i += 1;
                continue;
            };
            let dict_region = &raw[body_start..i];
            let len = parse_direct_stream_length(dict_region).ok_or(())?;
            let data_end = data_start.checked_add(len).ok_or(())?;
            if data_end > raw.len() {
                return Err(());
            }
            let mut end_kw = data_end;
            if raw[end_kw..].starts_with(b"\r\n") {
                end_kw += 2;
            } else if raw[end_kw..].starts_with(b"\n") || raw[end_kw..].starts_with(b"\r") {
                end_kw += 1;
            }
            if !raw[end_kw..].starts_with(b"endstream")
                || raw.get(end_kw + 9).is_some_and(|&b| !is_pdf_boundary(b))
            {
                return Err(());
            }
            return Ok(Some((dict_region.trim_ascii(), data_start, data_end)));
        }
        i += 1;
    }
    Ok(None)
}

/// Scans `dict_bytes` (an object dictionary region, never a stream payload) for every
/// `ExtGState`-style `/SMask << ... /G <id> 0 R ... >>` dictionary (indirect or inline) and
/// records the referenced transparency-group Form XObject object IDs in `out`.
/// Image-level `/SMask <img_id> 0 R` references and `/SMask /None` are ignored.
pub(crate) fn collect_smask_form_ids(dict_bytes: &[u8], out: &mut HashSet<usize>) {
    let mut i = 0usize;
    while i < dict_bytes.len() {
        if let Some(next) = skip_pdf_opaque(dict_bytes, i) {
            if &dict_bytes[i..next] == b"/SMask" {
                let v = skip_pdf_ws(dict_bytes, next);
                if dict_bytes[v..].starts_with(b"<<") {
                    let mut j = v + 2;
                    let mut sub_depth = 1usize;
                    while j < dict_bytes.len() && sub_depth > 0 {
                        if let Some(jn) = skip_pdf_opaque(dict_bytes, j) {
                            if sub_depth == 1 && &dict_bytes[j..jn] == b"/G" {
                                let g_val = skip_pdf_ws(dict_bytes, jn);
                                if let Some((id, _)) = parse_indirect_ref(dict_bytes, g_val) {
                                    out.insert(id);
                                }
                            }
                            j = jn;
                        } else if dict_bytes[j..].starts_with(b"<<") {
                            sub_depth += 1;
                            j += 2;
                        } else if dict_bytes[j..].starts_with(b">>") {
                            sub_depth -= 1;
                            j += 2;
                        } else {
                            j += 1;
                        }
                    }
                }
            }
            i = next;
        } else if dict_bytes[i..].starts_with(b"<<") || dict_bytes[i..].starts_with(b">>") {
            i += 2;
        } else {
            i += 1;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormFilter {
    None,
    Flate,
    Unsupported,
}

struct SmaskFormDictInfo {
    is_form: bool,
    has_matrix: bool,
    has_decode_parms: bool,
    /// True if `/Resources` is indirect or declares a `/Pattern` subdictionary.
    /// Patterns inside a Form XObject resolve against the Form's initial coordinate space
    /// (PDF 32000-1 §8.7.2), so prepending a compensating `cm` would skew them.
    has_pattern_or_indirect_resources: bool,
    filter: FormFilter,
    bbox: Option<([f64; 4], usize, usize)>,
    length_span: Option<(usize, usize)>,
}

fn inspect_smask_form_dict(dict: &[u8]) -> Option<SmaskFormDictInfo> {
    let mut info = SmaskFormDictInfo {
        is_form: false,
        has_matrix: false,
        has_decode_parms: false,
        has_pattern_or_indirect_resources: false,
        filter: FormFilter::None,
        bbox: None,
        length_span: None,
    };
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut in_resources = false;
    while i < dict.len() {
        if let Some(next) = skip_pdf_opaque(dict, i) {
            let name = &dict[i..next];
            if depth == 1 {
                let v = skip_pdf_ws(dict, next);
                match name {
                    b"/Subtype" => {
                        if let Some(vn) = skip_pdf_opaque(dict, v) {
                            info.is_form = &dict[v..vn] == b"/Form";
                            i = vn;
                            continue;
                        }
                    }
                    b"/Matrix" => info.has_matrix = true,
                    b"/DecodeParms" => info.has_decode_parms = true,
                    b"/Resources" if !dict[v..].starts_with(b"<<") => {
                        info.has_pattern_or_indirect_resources = true;
                    }
                    b"/Resources" => {
                        in_resources = true;
                        depth += 1;
                        i = v + 2;
                        continue;
                    }
                    b"/Filter" => {
                        info.filter = if let Some(vn) = skip_pdf_opaque(dict, v) {
                            if &dict[v..vn] == b"/FlateDecode" {
                                FormFilter::Flate
                            } else {
                                FormFilter::Unsupported
                            }
                        } else if dict.get(v) == Some(&b'[') {
                            let f0 = skip_pdf_ws(dict, v + 1);
                            if let Some(f1) = skip_pdf_opaque(dict, f0) {
                                let close = skip_pdf_ws(dict, f1);
                                if &dict[f0..f1] == b"/FlateDecode"
                                    && dict.get(close) == Some(&b']')
                                {
                                    FormFilter::Flate
                                } else {
                                    FormFilter::Unsupported
                                }
                            } else {
                                FormFilter::Unsupported
                            }
                        } else {
                            FormFilter::Unsupported
                        };
                    }
                    b"/BBox" if dict.get(v) == Some(&b'[') => {
                        let mut p = skip_pdf_ws(dict, v + 1);
                        let mut coords = [0.0f64; 4];
                        let mut ok = true;
                        for slot in &mut coords {
                            if let Some((num, np)) = parse_pdf_f64(dict, p) {
                                *slot = num;
                                p = skip_pdf_ws(dict, np);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok && dict.get(p) == Some(&b']') {
                            info.bbox = Some((coords, i, p + 1));
                            i = p + 1;
                            continue;
                        }
                    }
                    b"/Length" => {
                        let (_, v_end) = parse_ascii_usize(dict, v)?;
                        if v_end < dict.len() && !is_pdf_boundary(dict[v_end]) {
                            return None;
                        }
                        if parse_indirect_ref(dict, v).is_some() {
                            return None;
                        }
                        info.length_span = Some((v, v_end));
                        i = v_end;
                        continue;
                    }
                    _ => {}
                }
            } else if in_resources && depth == 2 && name == b"/Pattern" {
                info.has_pattern_or_indirect_resources = true;
            }
            i = next;
        } else if dict[i..].starts_with(b"<<") {
            depth += 1;
            i += 2;
        } else if dict[i..].starts_with(b">>") {
            depth = depth.checked_sub(1)?;
            if depth == 1 {
                in_resources = false;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    Some(info)
}

/// Fast path for Skia's single-image `box-shadow` `/SMask` Form stream:
/// `q <w> 0 0 <-h> <x0> <y1> cm [color/gstate ops] /X<n> Do Q` (also accepts positive `h` with `y0`
/// and optional `q`/`Q`). When matched, returns `(matrix_bytes, stripped_stream)` where `cm` has
/// been lifted verbatim into the Form's `/Matrix` with zero rounding error.
fn try_lift_unit_image_cm(stream: &[u8], bbox: [f64; 4]) -> Option<(Vec<u8>, Vec<u8>)> {
    let [x0, y0, x1, y1] = bbox;
    let (w, h) = (x1 - x0, y1 - y0);

    let mut toks: Vec<(usize, usize)> = Vec::with_capacity(24);
    let mut i = 0usize;
    while i < stream.len() {
        i = skip_pdf_ws(stream, i);
        if i >= stream.len() {
            break;
        }
        if let Some(next) = skip_pdf_opaque(stream, i) {
            toks.push((i, next));
            i = next;
            continue;
        }
        if is_pdf_delim(stream[i]) {
            return None;
        }
        let start = i;
        while i < stream.len() && !is_pdf_boundary(stream[i]) {
            i += 1;
        }
        toks.push((start, i));
    }

    let tok = |idx: usize| toks.get(idx).map(|&(s, e)| &stream[s..e]);
    let mut t = 0usize;
    let has_q = tok(t) == Some(b"q");
    if has_q {
        t += 1;
    }

    // Expect `a b c d e f cm`.
    if toks.len() < t + 7 || tok(t + 6) != Some(b"cm") {
        return None;
    }
    let mut nums = [0.0f64; 6];
    let mut raw_nums: [&[u8]; 6] = [b""; 6];
    for k in 0..6 {
        let slice = tok(t + k)?;
        let (v, end) = parse_pdf_f64(slice, 0)?;
        if end != slice.len() {
            return None;
        }
        nums[k] = v;
        raw_nums[k] = slice;
    }
    let [a, b, c, d, e, f] = nums;
    let flipped_y = (d + h).abs() <= 1e-3 && (f - y1).abs() <= 1e-3;
    let upright_y = (d - h).abs() <= 1e-3 && (f - y0).abs() <= 1e-3;
    if b != 0.0
        || c != 0.0
        || (a - w).abs() > 1e-3
        || (e - x0).abs() > 1e-3
        || !(flipped_y || upright_y)
    {
        return None;
    }

    let cm_start = toks[t].0;
    let cm_end = skip_pdf_ws(stream, toks[t + 6].1);
    t += 7;

    // Allow only non-coordinate graphics-state / color ops before a single `/Name Do`.
    let mut saw_do = false;
    let mut num_run = 0usize;
    let mut last_was_name = false;
    while t < toks.len() {
        let slice = tok(t)?;
        if saw_do {
            if has_q && slice == b"Q" && t + 1 == toks.len() {
                t += 1;
                break;
            }
            return None;
        }
        if slice.starts_with(b"/") && num_run == 0 && !last_was_name {
            last_was_name = true;
        } else if !last_was_name && parse_pdf_f64(slice, 0).is_some_and(|(_, e)| e == slice.len()) {
            num_run += 1;
        } else if last_was_name && slice == b"gs" {
            last_was_name = false;
        } else if last_was_name && slice == b"Do" {
            last_was_name = false;
            saw_do = true;
        } else if num_run == 3 && (slice == b"RG" || slice == b"rg") {
            num_run = 0;
        } else if num_run == 1 && (slice == b"G" || slice == b"g") {
            num_run = 0;
        } else {
            return None;
        }
        t += 1;
    }
    if !saw_do || (has_q && tok(toks.len() - 1) != Some(b"Q")) || t != toks.len() {
        return None;
    }

    let mut matrix = Vec::with_capacity(48);
    let _ = write!(
        matrix,
        "/BBox [0 0 1 1]\n/Matrix [{} 0 0 {} {} {}]",
        std::str::from_utf8(raw_nums[0]).ok()?,
        std::str::from_utf8(raw_nums[3]).ok()?,
        std::str::from_utf8(raw_nums[4]).ok()?,
        std::str::from_utf8(raw_nums[5]).ok()?,
    );
    let mut stripped = Vec::with_capacity(stream.len());
    stripped.extend_from_slice(&stream[..cm_start]);
    stripped.extend_from_slice(&stream[cm_end..]);
    Some((matrix, stripped))
}

/// Normalizes a Skia-emitted `ExtGState /SMask` Form XObject so its `/BBox` lies inside
/// `[0, 1] × [0, 1]`, compensating via `/Matrix` (and either lifting the image `cm` verbatim or
/// prepending an exact power-of-two inverse `cm` in the stream).
///
/// Workaround for a macOS Quartz (`CGPDFDocument` / `PDFKit`) bug where an `ExtGState /SMask`
/// Form's untransformed `/BBox` is clipped against the page's 72-dpi `/MediaBox` instead of the
/// transformed device bounds. At `PDF_RASTER_DPI > 72` (e.g. 150 DPI, or Chromium's 300 DPI),
/// Skia emits `/BBox` in high-DPI raster space (`0..2000 × 0..1125` on a `960×540` pt slide),
/// shearing shadows mid-card or collapsing off-range masks to solid axis-aligned rectangles.
/// Because the transform is mathematically an identity (PDF 32000-1 §8.10.1), compliant viewers
/// (Ghostscript, MuPDF, PDFium) render the output bit-identically.
fn normalize_smask_form_object(
    raw: &[u8],
    stream_start: usize,
    stream_end: usize,
) -> Option<(Vec<u8>, usize, usize)> {
    let dict = &raw[..stream_start];
    let info = inspect_smask_form_dict(dict)?;
    if !info.is_form || info.has_matrix || info.has_decode_parms {
        return None;
    }
    let was_flate = match info.filter {
        FormFilter::None => false,
        FormFilter::Flate => true,
        FormFilter::Unsupported => return None,
    };
    let (bbox, bbox_start, bbox_end) = info.bbox?;
    let (len_start, len_end) = info.length_span?;
    let [x0, y0, x1, y1] = bbox;
    let (w, h) = (x1 - x0, y1 - y0);
    if !w.is_finite() || !h.is_finite() || w < 1e-3 || h < 1e-3 || w.max(h) > 1_048_576.0 {
        return None;
    }
    if x0 >= 0.0 && y0 >= 0.0 && x1 <= 1.0 && y1 <= 1.0 {
        return None;
    }

    let payload = &raw[stream_start..stream_end];
    let decoded_buf;
    let stream_bytes: &[u8] = if was_flate {
        let mut out = Vec::new();
        let mut decoder =
            flate2::read::ZlibDecoder::new(payload).take(MAX_SMASK_FORM_STREAM_BYTES + 1);
        decoder.read_to_end(&mut out).ok()?;
        if out.len() as u64 > MAX_SMASK_FORM_STREAM_BYTES {
            return None;
        }
        decoded_buf = out;
        &decoded_buf
    } else {
        payload
    };

    let (bbox_replacement, new_stream) =
        if let Some(fast) = try_lift_unit_image_cm(stream_bytes, bbox) {
            fast
        } else if !info.has_pattern_or_indirect_resources {
            // Uniform power-of-two scale keeps aspect ratio, angles, and stroke widths intact and
            // makes `inv = 1 / m` exact in binary floating point.
            let span = w.max(h);
            let m = if span <= 1.0 {
                1.0
            } else {
                2.0_f64.powi(span.log2().ceil() as i32)
            };
            let inv = 1.0 / m;
            let bw = (w * inv).min(1.0);
            let bh = (h * inv).min(1.0);
            let tx = -x0 * inv;
            let ty = -y0 * inv;
            let m_s = format_pdf_f64(m);
            let inv_s = format_pdf_f64(inv);
            let mut repl = Vec::with_capacity(96);
            let _ = write!(
                repl,
                "/BBox [0 0 {} {}]\n/Matrix [{m_s} 0 0 {m_s} {} {}]",
                format_pdf_f64(bw),
                format_pdf_f64(bh),
                format_pdf_f64(x0),
                format_pdf_f64(y0),
            );
            let mut wrapped = Vec::with_capacity(stream_bytes.len() + 64);
            let _ = writeln!(
                wrapped,
                "q\n{inv_s} 0 0 {inv_s} {} {} cm",
                format_pdf_f64(tx),
                format_pdf_f64(ty),
            );
            wrapped.extend_from_slice(stream_bytes);
            if !wrapped.ends_with(b"\n") {
                wrapped.push(b'\n');
            }
            wrapped.extend_from_slice(b"Q\n");
            (repl, wrapped)
        } else {
            return None;
        };

    let encoded_payload = if was_flate {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&new_stream).ok()?;
        enc.finish().ok()?
    } else {
        new_stream
    };
    let len_replacement = encoded_payload.len().to_string().into_bytes();

    // Splice `/BBox` and `/Length` in ascending byte order (independent of dict key order).
    let mut out = Vec::with_capacity(raw.len() + 64);
    let (first, second) = if bbox_start < len_start {
        (
            (bbox_start, bbox_end, bbox_replacement.as_slice()),
            (len_start, len_end, len_replacement.as_slice()),
        )
    } else {
        (
            (len_start, len_end, len_replacement.as_slice()),
            (bbox_start, bbox_end, bbox_replacement.as_slice()),
        )
    };
    out.extend_from_slice(&raw[..first.0]);
    out.extend_from_slice(first.2);
    out.extend_from_slice(&raw[first.1..second.0]);
    out.extend_from_slice(second.2);
    out.extend_from_slice(&raw[second.1..stream_start]);
    let new_stream_start = out.len();
    out.extend_from_slice(&encoded_payload);
    let new_stream_end = out.len();
    out.extend_from_slice(&raw[stream_end..]);
    Some((out, new_stream_start, new_stream_end))
}

/// Copies `bytes` into `out`, rewriting `<old> 0 R` indirect references to `<new> 0 R` when
/// `old` is in `remap`, while leaving comments, literal strings, hex strings, and `/Name`
/// tokens untouched.
pub(crate) fn rewrite_pdf_refs(bytes: &[u8], remap: &HashMap<usize, usize>, out: &mut Vec<u8>) {
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<<") || bytes[i..].starts_with(b">>") {
            i += 2;
            continue;
        }
        if let Some(next) = skip_pdf_opaque(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_boundary(bytes[i - 1])) {
            let (id, id_end) = match parse_ascii_usize(bytes, i) {
                Some(pair) => pair,
                None => {
                    i += 1;
                    continue;
                }
            };
            if id_end < bytes.len()
                && is_pdf_ws(bytes[id_end])
                && let Some(&canon) = remap.get(&id)
            {
                let g_start = skip_pdf_ws(bytes, id_end);
                if bytes.get(g_start) == Some(&b'0')
                    && bytes.get(g_start + 1).is_some_and(|&b| is_pdf_ws(b))
                {
                    let r_start = skip_pdf_ws(bytes, g_start + 1);
                    if bytes.get(r_start) == Some(&b'R')
                        && bytes.get(r_start + 1).is_none_or(|&b| is_pdf_boundary(b))
                    {
                        out.extend_from_slice(&bytes[copy_from..i]);
                        let _ = write!(out, "{canon} 0 R");
                        i = r_start + 1;
                        copy_from = i;
                        continue;
                    }
                }
            }
            i = id_end;
            continue;
        }
        i += 1;
    }
    out.extend_from_slice(&bytes[copy_from..]);
}

/// Post-processes a Skia-generated classic-xref PDF in a single lossless pass:
/// 1. Normalizes `ExtGState /SMask` Form XObject `/BBox` rectangles into `[0, 1] × [0, 1]` with a
///    compensating `/Matrix` so macOS Quartz (`CGPDFDocument` / `PDFKit`) does not clip high-DPI
///    shadow and mask groups against the 72-dpi `/MediaBox`.
/// 2. Collapses byte-identical indirect stream objects (such as per-page `@font-face` `/FontFile2`
///    blobs emitted by Blitz or repeated `/Image` / `/Form` XObjects across slides).
///
/// Strictly lossless: falls back to returning `pdf` unchanged if any syntax outside a classic
/// single-section uncompressed PDF xref table is encountered.
fn postprocess_pdf(pdf: Vec<u8>) -> Vec<u8> {
    try_postprocess_pdf(&pdf).unwrap_or(pdf)
}

#[cfg(test)]
fn dedup_pdf_streams(pdf: Vec<u8>) -> Vec<u8> {
    postprocess_pdf(pdf)
}

/// A PDF with one classic cross-reference table, cut into its parts.
pub(crate) struct PdfParts<'a> {
    /// Everything before the first object.
    pub header: &'a [u8],
    /// Each live object in file order: its number, and its bytes from `<id> 0 obj` up to the
    /// next object.
    pub objects: Vec<(usize, &'a [u8])>,
    /// From `trailer` up to `startxref`.
    pub trailer: &'a [u8],
    /// The size of the cross-reference table (one more than the highest object number).
    pub count: usize,
}

/// Cuts `pdf` into its objects. `None` for anything but the plain layout Skia writes.
pub(crate) fn split_pdf(pdf: &[u8]) -> Option<PdfParts<'_>> {
    // 1. Locate `startxref <offset> %%EOF`.
    let trimmed = pdf.trim_ascii_end();
    let before_eof = trimmed.strip_suffix(b"%%EOF")?.trim_ascii_end();
    let mut num_start = before_eof.len();
    while num_start > 0 && before_eof[num_start - 1].is_ascii_digit() {
        num_start -= 1;
    }
    let xref_offset: usize = std::str::from_utf8(&before_eof[num_start..])
        .ok()?
        .parse()
        .ok()?;
    let before_num = before_eof[..num_start].trim_ascii_end();
    let before_kw = before_num.strip_suffix(b"startxref")?;
    let startxref_pos = before_kw.len();
    if xref_offset >= startxref_pos || !pdf[xref_offset..].starts_with(b"xref") {
        return None;
    }

    // 2. Parse the single `0 <count>` classic xref section.
    let mut pos = xref_offset + 4;
    if !pdf.get(pos).is_some_and(|&b| is_pdf_ws(b)) {
        return None;
    }
    pos = skip_pdf_ws(pdf, pos);
    let (first_id, after_first) = parse_ascii_usize(pdf, pos)?;
    if first_id != 0 {
        return None;
    }
    pos = skip_pdf_ws(pdf, after_first);
    let (count, after_count) = parse_ascii_usize(pdf, pos)?;
    if !(2..=MAX_DEDUP_PDF_OBJECTS).contains(&count) {
        return None;
    }
    pos = skip_pdf_ws(pdf, after_count);

    let mut live: Vec<(usize, usize)> = Vec::with_capacity(count);
    for id in 0..count {
        let (off, a) = parse_ascii_usize(pdf, pos)?;
        let g_start = skip_pdf_ws(pdf, a);
        let (generation, b) = parse_ascii_usize(pdf, g_start)?;
        let f_start = skip_pdf_ws(pdf, b);
        let flag = *pdf.get(f_start)?;
        pos = skip_pdf_ws(pdf, f_start + 1);
        match flag {
            b'n' => {
                if id == 0 || generation != 0 || off >= xref_offset {
                    return None;
                }
                live.push((id, off));
            }
            b'f' => {}
            _ => return None,
        }
    }
    if live.is_empty() || !pdf[pos..].starts_with(b"trailer") || pos >= startxref_pos {
        return None;
    }
    let trailer = &pdf[pos..startxref_pos];

    // 3. Slice each live object by ascending offset and locate any direct-length stream.
    live.sort_unstable_by_key(|&(_, off)| off);
    if live.windows(2).any(|w| w[0].1 >= w[1].1) {
        return None;
    }
    let header = &pdf[..live[0].1];
    let mut objects = Vec::with_capacity(live.len());
    for (idx, &(id, off)) in live.iter().enumerate() {
        let end = live.get(idx + 1).map_or(xref_offset, |&(_, next)| next);
        objects.push((id, &pdf[off..end]));
    }
    Some(PdfParts {
        header,
        objects,
        trailer,
        count,
    })
}

/// Writes the cross-reference table, trailer and `startxref` after the objects in `out`.
/// `offsets[id]` is where object `id` starts, or `None` when there is no such object.
pub(crate) fn finish_pdf(out: &mut Vec<u8>, offsets: &[Option<usize>], trailer: &[u8]) {
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let count = offsets.len();
    let xref_offset = out.len();
    // PDF 32000-1 §7.5.4: free entries form a singly linked list starting at object 0.
    let free_ids: Vec<usize> = (0..count).filter(|&i| offsets[i].is_none()).collect();
    let mut next_free = vec![0usize; count];
    for pair in free_ids.windows(2) {
        next_free[pair[0]] = pair[1];
    }
    let _ = writeln!(out, "xref");
    let _ = writeln!(out, "0 {count}");
    for id in 0..count {
        match offsets[id] {
            Some(off) => {
                let _ = write!(out, "{off:010} 00000 n \n");
            }
            None => {
                let _ = write!(out, "{:010} 65535 f \n", next_free[id]);
            }
        }
    }
    out.extend_from_slice(trailer);
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let _ = write!(out, "startxref\n{xref_offset}\n%%EOF\n");
}

fn try_postprocess_pdf(pdf: &[u8]) -> Option<Vec<u8>> {
    // 1-3. Cut the file into its objects.
    let PdfParts {
        header,
        objects: live,
        trailer,
        count,
    } = split_pdf(pdf)?;

    struct Obj<'a> {
        id: usize,
        raw: &'a [u8],
        stream_range: Option<(usize, usize)>,
        dedup_key: Option<(&'a [u8], &'a [u8])>,
    }

    let mut objs = Vec::with_capacity(live.len());
    for &(id, raw) in &live {
        let (hdr_id, a) = parse_ascii_usize(raw, 0)?;
        let b = skip_pdf_ws(raw, a);
        let (hdr_gen, c) = parse_ascii_usize(raw, b)?;
        let d = skip_pdf_ws(raw, c);
        if hdr_id != id || hdr_gen != 0 || !raw[d..].starts_with(b"obj") {
            return None;
        }
        let body_start = d + 3;
        if raw.get(body_start).is_some_and(|&b| !is_pdf_boundary(b)) {
            return None;
        }
        let (stream_range, dedup_key) = match locate_object_stream(raw, body_start).ok()? {
            Some((dict, s, e)) => {
                let payload = &raw[s..e];
                let key = (payload.len() >= MIN_DEDUP_STREAM_BYTES).then_some((dict, payload));
                (Some((s, e)), key)
            }
            None => (None, None),
        };
        objs.push(Obj {
            id,
            raw,
            stream_range,
            dedup_key,
        });
    }

    // 4a. Normalize ExtGState `/SMask` Form XObjects for macOS Quartz compatibility.
    let mut smask_forms: HashSet<usize> = HashSet::new();
    for obj in &objs {
        let dict_region = match obj.stream_range {
            Some((s, _)) => &obj.raw[..s],
            None => obj.raw,
        };
        collect_smask_form_ids(dict_region, &mut smask_forms);
    }
    let mut rewritten: HashMap<usize, (Vec<u8>, usize, usize)> = HashMap::new();
    for obj in &objs {
        if smask_forms.contains(&obj.id)
            && let Some((s, e)) = obj.stream_range
            && let Some(entry) = normalize_smask_form_object(obj.raw, s, e)
        {
            rewritten.insert(obj.id, entry);
        }
    }

    // 4b. Map duplicate stream objects to their lowest-numbered identical counterpart.
    let mut order_by_id: Vec<usize> = (0..objs.len()).collect();
    order_by_id.sort_unstable_by_key(|&i| objs[i].id);
    let mut seen: HashMap<(&[u8], &[u8]), usize> = HashMap::new();
    let mut remap: HashMap<usize, usize> = HashMap::new();
    for &i in &order_by_id {
        let obj = &objs[i];
        if rewritten.contains_key(&obj.id) {
            continue;
        }
        if let Some(key) = obj.dedup_key {
            match seen.entry(key) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(obj.id);
                }
                std::collections::hash_map::Entry::Occupied(o) => {
                    remap.insert(obj.id, *o.get());
                }
            }
        }
    }
    if remap.is_empty() && rewritten.is_empty() {
        return None;
    }

    // 5. Re-emit kept objects in original file order and rewrite a valid 20-byte xref table.
    let mut out = Vec::with_capacity(pdf.len());
    out.extend_from_slice(header);
    let mut new_offsets: Vec<Option<usize>> = vec![None; count];
    for obj in &objs {
        if remap.contains_key(&obj.id) {
            continue;
        }
        new_offsets[obj.id] = Some(out.len());
        if let Some((new_raw, s, e)) = rewritten.get(&obj.id) {
            rewrite_pdf_refs(&new_raw[..*s], &remap, &mut out);
            out.extend_from_slice(&new_raw[*s..*e]);
            rewrite_pdf_refs(&new_raw[*e..], &remap, &mut out);
        } else if let Some((s, e)) = obj.stream_range {
            rewrite_pdf_refs(&obj.raw[..s], &remap, &mut out);
            out.extend_from_slice(&obj.raw[s..e]);
            rewrite_pdf_refs(&obj.raw[e..], &remap, &mut out);
        } else {
            rewrite_pdf_refs(obj.raw, &remap, &mut out);
        }
    }
    // The trailer's references may point at objects that were merged away.
    let mut new_trailer = Vec::with_capacity(trailer.len());
    rewrite_pdf_refs(trailer, &remap, &mut new_trailer);
    finish_pdf(&mut out, &new_offsets, &new_trailer);
    Some(out)
}

/// Exports `docs` as a multi-page vector PDF in memory (one 0.5 pt/px page per artboard) using
/// [`PdfCompression::Original`].
pub fn export_deck_pdf_bytes(docs: &mut [&mut ArtboardDoc]) -> Result<Vec<u8>, RenderError> {
    export_deck_pdf_bytes_with(docs, PdfCompression::Original)
}

/// Exports `docs` as a multi-page vector PDF in memory using `compression`.
pub fn export_deck_pdf_bytes_with(
    docs: &mut [&mut ArtboardDoc],
    compression: PdfCompression,
) -> Result<Vec<u8>, RenderError> {
    if docs.is_empty() {
        return Err(RenderError::EmptyDeck);
    }
    // Record every page before opening the document, so a failing artboard leaves no partial
    // PDF behind. Keep `SCENE_CACHE` on one generation across the batch so fonts shared by
    // non-adjacent pages keep the same `SkTypeface` unique ID and are embedded once.
    let pages = with_scene_cache(|cache| {
        let recorded = docs
            .iter_mut()
            .map(|doc| Ok((record_doc_picture_batched(cache, doc)?, doc.viewport)))
            .collect::<Result<Vec<_>, RenderError>>();
        cache.next_gen();
        recorded
    })?;
    let title = docs[0].title().unwrap_or_default();
    Ok(write_pdf(&pages, title, compression))
}

/// Exports `docs` as a multi-page vector PDF written atomically to `out_path` (temp file in the
/// same directory + rename; parent directories are created) using [`PdfCompression::Original`].
/// Returns the page count.
pub fn export_deck_pdf(
    docs: &mut [&mut ArtboardDoc],
    out_path: &Path,
) -> Result<usize, RenderError> {
    export_deck_pdf_with(docs, out_path, PdfCompression::Original)
}

/// Exports `docs` as a multi-page vector PDF written atomically to `out_path` using `compression`.
/// Returns the page count.
pub fn export_deck_pdf_with(
    docs: &mut [&mut ArtboardDoc],
    out_path: &Path,
    compression: PdfCompression,
) -> Result<usize, RenderError> {
    let bytes = export_deck_pdf_bytes_with(docs, compression)?;
    write_bytes_atomic(out_path, &bytes)?;
    Ok(docs.len())
}

/// Exports pre-recorded CSS-pixel `(picture, viewport)` pages as a multi-page vector PDF
/// written atomically to `out_path` (matching [`export_deck_pdf`]) using
/// [`PdfCompression::Original`].
pub fn export_pictures_pdf(
    pages: &[(Picture, [u32; 2])],
    out_path: &Path,
    title: &str,
) -> Result<(), RenderError> {
    export_pictures_pdf_with(pages, out_path, title, PdfCompression::Original)
}

/// Exports pre-recorded CSS-pixel `(picture, viewport)` pages as a multi-page vector PDF
/// written atomically to `out_path` using `compression`.
pub fn export_pictures_pdf_with(
    pages: &[(Picture, [u32; 2])],
    out_path: &Path,
    title: &str,
    compression: PdfCompression,
) -> Result<(), RenderError> {
    if pages.is_empty() {
        return Err(RenderError::EmptyDeck);
    }
    for &(_, [width, height]) in pages {
        if width == 0 || height == 0 {
            return Err(RenderError::EmptyViewport { width, height });
        }
    }
    let bytes = write_pdf(pages, title.to_owned(), compression);
    write_bytes_atomic(out_path, &bytes)
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `path` via a synced temp file in the same directory and an atomic rename.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), RenderError> {
    let file_name = path
        .file_name()
        .ok_or_else(|| {
            RenderError::io(
                path,
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file path"),
            )
        })?
        .to_string_lossy()
        .into_owned();
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| RenderError::io(dir, e))?;
    let tmp = dir.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        RenderError::io(path, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artboard::tests::{deck_doc, px};
    use std::time::Instant;

    const SLIDES: [&str; 4] = [
        "01-cover.html",
        "02-overview.html",
        "03-agents.html",
        "04-features.html",
    ];

    fn decode(shot: &ShotResult) -> (Vec<u8>, usize, usize) {
        assert!(shot.png.starts_with(b"\x89PNG\r\n\x1a\n"), "PNG signature");
        let img = image::load_from_memory_with_format(&shot.png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(img.dimensions(), (shot.width, shot.height));
        let (w, h) = img.dimensions();
        (img.into_raw(), w as usize, h as usize)
    }

    fn luma(p: &[u8]) -> f64 {
        0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
    }

    /// (distinct quantised colours, luma standard deviation)
    fn richness(buf: &(Vec<u8>, usize, usize)) -> (usize, f64) {
        let mut seen = std::collections::HashSet::new();
        let mut sum = 0.0;
        let mut sq = 0.0;
        let n = (buf.1 * buf.2) as f64;
        for p in buf.0.chunks(4) {
            seen.insert([p[0] >> 2, p[1] >> 2, p[2] >> 2]);
            let l = luma(p);
            sum += l;
            sq += l * l;
        }
        let mean = sum / n;
        (seen.len(), (sq / n - mean * mean).max(0.0).sqrt())
    }

    #[test]
    fn deck_slides_render_to_rich_pngs() {
        // Warm fonts/caches once so the timing below reflects steady state.
        render_artboard_png(&mut deck_doc(SLIDES[0], 1.0), 1.0, None).unwrap();
        for name in SLIDES {
            let mut doc = deck_doc(name, 1.0);
            let started = Instant::now();
            let shot = render_artboard_png(&mut doc, 1.0, None).unwrap();
            let elapsed = started.elapsed();
            let buf = decode(&shot);
            assert_eq!((shot.width, shot.height), (1920, 1080), "{name}");
            let (colours, spread) = richness(&buf);
            eprintln!(
                "{name}: {elapsed:?}, {} KiB, {colours} colours, luma σ {spread:.1}",
                shot.png.len() / 1024
            );
            assert!(colours > 150, "{name}: only {colours} colours");
            assert!(spread > 8.0, "{name}: flat image (σ {spread})");
            assert!(elapsed.as_millis() < 2000, "{name}: {elapsed:?}");
            // Every pixel is opaque (white backdrop under transparent roots).
            assert!(
                buf.0.chunks(4).all(|p| p[3] == 255),
                "{name}: transparent pixels"
            );
        }

        // Cover: dark gradient, white headline; overview: light `--bg: #f6f6f4` page.
        let cover = decode(&render_artboard_png(&mut deck_doc(SLIDES[0], 1.0), 1.0, None).unwrap());
        let c = px(&cover, 6, 6);
        assert!(luma(&c) < 40.0, "cover corner {c:?}");
        let overview =
            decode(&render_artboard_png(&mut deck_doc(SLIDES[1], 1.0), 1.0, None).unwrap());
        let o = px(&overview, 6, 6);
        assert!(
            o[0].abs_diff(0xf6) <= 2 && o[2].abs_diff(0xf4) <= 2,
            "overview corner {o:?}"
        );
        // Dark ink text exists on the light slide (real contrast, not a wash).
        assert!(overview.0.chunks(4).any(|p| luma(p) < 60.0));
    }

    #[test]
    fn scaled_and_hidpi_shots() {
        let mut doc = deck_doc(SLIDES[1], 1.0);
        let half = render_artboard_png(&mut doc, 0.5, None).unwrap();
        assert_eq!((half.width, half.height), (960, 540));
        let double = render_artboard_png(&mut doc, 2.0, None).unwrap();
        assert_eq!((double.width, double.height), (3840, 2160));
        let clamped = render_artboard_png(&mut doc, 0.01, None).unwrap();
        assert_eq!(
            (clamped.width, clamped.height),
            (192, 108),
            "clamped to 0.1"
        );
        let nan = render_artboard_png(&mut doc, f32::NAN, None).unwrap();
        assert_eq!((nan.width, nan.height), (1920, 1080));

        // A HiDPI document shot at its own scale takes the direct path.
        let mut retina = deck_doc(SLIDES[1], 2.0);
        let started = Instant::now();
        let shot = render_artboard_png(&mut retina, 2.0, None).unwrap();
        eprintln!("2x direct shot {:?}", started.elapsed());
        assert_eq!((shot.width, shot.height), (3840, 2160));
        let (colours, _) = richness(&decode(&shot));
        assert!(colours > 150);
    }

    #[test]
    fn cropped_element_shots() {
        let mut doc = deck_doc(SLIDES[0], 1.0);
        let title = canvas_html::find_element_by_selector(&doc, ".hero-title")
            .expect(".hero-title on the cover");
        assert!(
            title.rect.w > 200.0 && title.rect.h > 80.0,
            "{:?}",
            title.rect
        );

        let shot = render_artboard_png(&mut doc, 2.0, Some(title.rect)).unwrap();
        assert_eq!(shot.width, (title.rect.w * 2.0).round() as u32);
        assert_eq!(shot.height, (title.rect.h * 2.0).round() as u32);
        let buf = decode(&shot);
        // White 86px Cyrillic headline on the dark gradient: both extremes are present.
        let white = buf.0.chunks(4).filter(|p| luma(p) > 230.0).count();
        let dark = buf.0.chunks(4).filter(|p| luma(p) < 50.0).count();
        let total = buf.1 * buf.2;
        assert!(white > total / 20, "white text pixels {white}/{total}");
        assert!(dark > total / 4, "dark background pixels {dark}/{total}");

        // Crops are clipped to the artboard.
        let edge = render_artboard_png(&mut doc, 1.0, Some(Rect::new(1820.0, 980.0, 400.0, 400.0)))
            .unwrap();
        assert_eq!((edge.width, edge.height), (100, 100));
        for bad in [
            Rect::new(5000.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, 0.0, 10.0),
            Rect::new(f64::NAN, 0.0, 10.0, 10.0),
        ] {
            assert!(matches!(
                render_artboard_png(&mut doc, 1.0, Some(bad)),
                Err(RenderError::InvalidCrop { .. })
            ));
        }

        // Cached-picture screenshots match direct ones.
        let picture = record_artboard_picture(&mut doc).unwrap();
        let started = Instant::now();
        let from_picture =
            render_picture_png(&picture, doc.viewport, 2.0, Some(title.rect)).unwrap();
        eprintln!("cached-picture crop shot {:?}", started.elapsed());
        assert_eq!(decode(&from_picture).0, buf.0);
    }

    #[test]
    fn png_encoding_drops_alpha_only_when_opaque() {
        let mut surface = crate::artboard::raster_surface(6, 4).unwrap();
        surface
            .canvas()
            .clear(skia_safe::Color::from_rgb(10, 120, 250));
        let opaque = encode_png(&surface.image_snapshot()).unwrap();
        let decoded = image::load_from_memory(&opaque).unwrap();
        assert_eq!(decoded.color(), image::ColorType::Rgb8);
        assert_eq!(decoded.to_rgb8().get_pixel(5, 3).0, [10, 120, 250]);

        surface
            .canvas()
            .clear(skia_safe::Color::from_argb(128, 255, 0, 0));
        let translucent = encode_png(&surface.image_snapshot()).unwrap();
        let decoded = image::load_from_memory(&translucent).unwrap();
        assert_eq!(decoded.color(), image::ColorType::Rgba8);
        let [r, g, b, a] = decoded.to_rgba8().get_pixel(0, 0).0;
        assert!(
            r >= 254 && g == 0 && b == 0 && a == 128,
            "{:?}",
            [r, g, b, a]
        );
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .filter(|w| *w == needle)
            .count()
    }

    #[test]
    fn deck_exports_to_vector_pdf() {
        let mut docs: Vec<ArtboardDoc> = SLIDES.iter().map(|s| deck_doc(s, 1.0)).collect();
        let mut refs: Vec<&mut ArtboardDoc> = docs.iter_mut().collect();
        let started = Instant::now();
        let pdf = export_deck_pdf_bytes(&mut refs).unwrap();
        eprintln!(
            "4-page PDF: {:?}, {} KiB",
            started.elapsed(),
            pdf.len() / 1024
        );

        assert!(pdf.starts_with(b"%PDF-"), "PDF header");
        let tail = String::from_utf8_lossy(&pdf[pdf.len().saturating_sub(32)..]).into_owned();
        assert!(tail.trim_end().ends_with("%%EOF"), "{tail:?}");
        assert_eq!(count(&pdf, b"/Type /Page\n"), 4, "four page objects");
        assert_eq!(count(&pdf, b"/Count 4"), 1, "page tree counts four pages");
        assert_eq!(
            count(&pdf, b"/MediaBox [0 0 960 540]"),
            4,
            "16:9 960x540 pt pages"
        );
        // Vector text: embedded fonts with ToUnicode maps (selectable), not rasterised slides.
        assert!(count(&pdf, b"/Type /Font") >= 2, "embedded fonts");
        assert!(count(&pdf, b"/ToUnicode") >= 1, "selectable text");
        assert!(count(&pdf, b"/FontFile") >= 1, "font programs embedded");
        assert_eq!(
            count(&pdf, b"/Length1 "),
            1,
            "shared TrueType font embedded once across all 4 pages"
        );
        assert!(count(&pdf, b"/Title") >= 1, "title metadata");
        assert!(count(&pdf, b"napkin-canvas") >= 1, "creator metadata");

        // Atomic write to disk returns the page count and leaves no temp files.
        let dir = std::env::temp_dir().join(format!("canvas-render-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("nested/deck.pdf");
        let pages = export_deck_pdf(&mut refs, &out).unwrap();
        assert_eq!(pages, 4);
        let written = std::fs::read(&out).unwrap();
        assert!(written.starts_with(b"%PDF-"));
        assert_eq!(count(&written, b"/Type /Page\n"), 4);
        let leftovers: Vec<_> = std::fs::read_dir(out.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);

        assert!(matches!(
            export_deck_pdf_bytes(&mut []),
            Err(RenderError::EmptyDeck)
        ));
    }

    #[test]
    fn scratch_surface_and_buffer_reuse_has_no_state_bleed() {
        let mut cover = deck_doc(SLIDES[0], 1.0);
        let mut overview = deck_doc(SLIDES[1], 1.0);
        let cover_pic = record_artboard_picture(&mut cover).unwrap();
        let overview_pic = record_artboard_picture(&mut overview).unwrap();

        let crop_a = Rect::new(100.0, 80.0, 480.0, 270.0);
        let crop_b = Rect::new(600.0, 300.0, 480.0, 270.0);

        // Baseline shots (same size, different sizes, and crops).
        let cover_full_1 = render_artboard_png(&mut cover, 1.0, None).unwrap();
        let overview_full_1 = render_artboard_png(&mut overview, 1.0, None).unwrap();
        let cover_half_1 = render_picture_png(&cover_pic, cover.viewport, 0.5, None).unwrap();
        let crop_a_1 = render_picture_png(&cover_pic, cover.viewport, 1.0, Some(crop_a)).unwrap();
        let crop_b_1 =
            render_picture_png(&overview_pic, overview.viewport, 1.0, Some(crop_b)).unwrap();

        // Interleave different sizes, crops, and slides, then repeat the exact same calls.
        let _ = render_picture_png(&overview_pic, overview.viewport, 0.25, None).unwrap();
        let _ = render_artboard_png(&mut cover, 0.5, Some(crop_b)).unwrap();

        let cover_full_2 = render_artboard_png(&mut cover, 1.0, None).unwrap();
        let overview_full_2 = render_artboard_png(&mut overview, 1.0, None).unwrap();
        let cover_half_2 = render_picture_png(&cover_pic, cover.viewport, 0.5, None).unwrap();
        let crop_a_2 = render_picture_png(&cover_pic, cover.viewport, 1.0, Some(crop_a)).unwrap();
        let crop_b_2 =
            render_picture_png(&overview_pic, overview.viewport, 1.0, Some(crop_b)).unwrap();

        assert_eq!(cover_full_1.png, cover_full_2.png);
        assert_eq!(overview_full_1.png, overview_full_2.png);
        assert_eq!(cover_half_1.png, cover_half_2.png);
        assert_eq!(crop_a_1.png, crop_a_2.png);
        assert_eq!(crop_b_1.png, crop_b_2.png);

        // Also ensure every repeated shot decodes cleanly as opaque RGB8 PNG.
        for shot in [
            &cover_full_2,
            &overview_full_2,
            &cover_half_2,
            &crop_a_2,
            &crop_b_2,
        ] {
            let decoded = image::load_from_memory(&shot.png).unwrap();
            assert_eq!(decoded.color(), image::ColorType::Rgb8);
            assert_eq!(
                (decoded.width(), decoded.height()),
                (shot.width, shot.height)
            );
        }
    }

    /// Without the subsetter Skia embeds the whole font file: 430 KB for one line of Arial,
    /// 28 MB when a wide space falls back to a CJK font.
    #[test]
    fn an_embedded_font_holds_only_the_glyphs_the_page_uses() {
        let html = "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{margin:0;\
                    width:1920px;height:1080px}</style></head><body><p style=\"font:40px Arial,\
                    'Liberation Sans','DejaVu Sans',sans-serif\">Home Plans Contact</p></body></html>";
        let mut doc = ArtboardDoc::from_html(html.to_owned(), None, [1920, 1080], 1.0).unwrap();
        let pdf = export_deck_pdf_bytes(&mut [&mut doc]).unwrap();
        assert!(
            pdf.len() < 150_000,
            "one line of text made a {} byte PDF: is the font embedded whole?",
            pdf.len()
        );
    }

    #[test]
    fn export_pictures_pdf_writes_multipage_pdf_and_rejects_empty() {
        let dir =
            std::env::temp_dir().join(format!("canvas-render-pic-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("nested/pictures.pdf");

        assert!(matches!(
            export_pictures_pdf(&[], &out, "Empty"),
            Err(RenderError::EmptyDeck)
        ));
        assert!(!out.exists());

        let pages: Vec<(Picture, [u32; 2])> = SLIDES
            .iter()
            .take(3)
            .map(|name| {
                let mut doc = deck_doc(name, 1.0);
                let pic = record_artboard_picture(&mut doc).unwrap();
                (pic, doc.viewport)
            })
            .collect();

        export_pictures_pdf(&pages, &out, "Cached Deck").unwrap();
        let written = std::fs::read(&out).unwrap();
        assert!(written.starts_with(b"%PDF-"));
        let tail =
            String::from_utf8_lossy(&written[written.len().saturating_sub(32)..]).into_owned();
        assert!(tail.trim_end().ends_with("%%EOF"), "{tail:?}");
        assert_eq!(count(&written, b"/Type /Page\n"), 3);
        assert_eq!(count(&written, b"/Count 3"), 1);
        assert_eq!(count(&written, b"/MediaBox [0 0 960 540]"), 3);
        assert!(count(&written, b"Cached Deck") >= 1);
        let leftovers: Vec<_> = std::fs::read_dir(out.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedup_pdf_streams_collapses_identical_streams_and_preserves_strings() {
        let payload = "FONTBYTES_".repeat(32); // 320 bytes >= MIN_DEDUP_STREAM_BYTES
        let mut raw = Vec::new();
        raw.extend_from_slice(b"%PDF-1.4\n");
        let o1 = raw.len();
        raw.extend_from_slice(
            b"1 0 obj\n<</Type /Catalog /Fonts [2 0 R 3 0 R] /Note (keep 3 0 R literal \\) 3 0 R) /Hex <3 0 R>>>\nendobj\n",
        );
        let o2 = raw.len();
        write!(
            raw,
            "2 0 obj\n<</Length1 999 /Length {}>>\nstream\n{payload}\nendstream\nendobj\n",
            payload.len()
        )
        .unwrap();
        let o3 = raw.len();
        write!(
            raw,
            "3 0 obj\n<</Length1 999 /Length {}>>\nstream\n{payload}\nendstream\nendobj\n",
            payload.len()
        )
        .unwrap();
        let xref = raw.len();
        write!(
            raw,
            "xref\n0 4\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \ntrailer\n<</Size 4 /Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n"
        )
        .unwrap();

        let deduped = dedup_pdf_streams(raw.clone());
        assert!(deduped.len() < raw.len() - 250, "dropped duplicate stream");
        let text = String::from_utf8_lossy(&deduped);
        assert!(
            text.contains("/Fonts [2 0 R 2 0 R]"),
            "remapped reference: {text}"
        );
        assert!(
            text.contains("/Note (keep 3 0 R literal \\) 3 0 R)"),
            "literal string untouched: {text}"
        );
        assert_eq!(count(&deduped, payload.as_bytes()), 1, "one stream kept");
        assert!(
            text.contains("0000000003 65535 f \n"),
            "free list head -> 3"
        );
        assert!(
            text.contains("0000000000 65535 f \n"),
            "free list tail -> 0"
        );

        // Running again is a no-op.
        assert_eq!(dedup_pdf_streams(deduped.clone()), deduped);

        // Indirect /Length bails out and returns untouched bytes.
        let indirect = raw.iter().copied().collect::<Vec<u8>>();
        let indirect = String::from_utf8(indirect)
            .unwrap()
            .replace("/Length 320", "/Length 9 0 R")
            .into_bytes();
        assert_eq!(dedup_pdf_streams(indirect.clone()), indirect);
    }

    #[test]
    fn smask_forms_are_normalized_to_unit_bbox_and_idempotent() {
        // Covers both fast-path single-image shadows (rotated, multi-layer, negative-origin,
        // and past the 72-dpi MediaBox) and the general FlateDecode vector mask-image path,
        // plus an alpha gradient using a `/Pattern` luminosity mask (must not be rewritten).
        let html = r#"<!doctype html><html><head><meta charset="utf-8">
        <meta name="canvas-viewport" content="1920x1080">
        <style>
          * { box-sizing: border-box; margin: 0; }
          html, body { width: 1920px; height: 1080px; background: #f4f3ef; position: relative; }
          .edge { position: absolute; left: -20px; top: -20px; width: 200px; height: 140px;
            background: #fde047; transform: rotate(-10deg);
            box-shadow: 0 20px 40px rgba(0,0,0,0.45); }
          .right { position: absolute; left: 1300px; top: 680px; width: 280px; height: 180px;
            background: #4f46e5; border-radius: 16px; transform: rotate(8deg);
            box-shadow: 0 8px 16px rgba(0,0,0,0.3), 0 24px 48px rgba(79,70,229,0.5); }
          .masked { position: absolute; left: 600px; top: 300px; width: 1100px; height: 620px;
            background: #10b981; border-radius: 20px;
            -webkit-mask-image: linear-gradient(to right, rgba(0,0,0,0.9), rgba(0,0,0,0));
            mask-image: linear-gradient(to right, rgba(0,0,0,0.9), rgba(0,0,0,0)); }
        </style></head><body>
          <div class="edge"></div><div class="right"></div><div class="masked"></div>
        </body></html>"#;
        let mut doc = ArtboardDoc::from_html(html.to_owned(), None, [1920, 1080], 1.0).unwrap();
        let pdf = export_deck_pdf_bytes(&mut [&mut doc]).unwrap();

        // Parse xref strictly: every 20-byte entry must point to `<id> 0 obj` (or form a valid
        // free list) and every non-Pattern `/SMask` Form XObject must have `/BBox` inside [0, 1]².
        let xref_pos = pdf
            .windows(6)
            .rposition(|w| w == b"\nxref\n")
            .expect("xref table")
            + 1;
        assert!(
            pdf[xref_pos..]
                .windows(10 + xref_pos.to_string().len())
                .any(|w| w == format!("startxref\n{xref_pos}").as_bytes()),
            "startxref must match xref offset {xref_pos}"
        );
        let after_xref = &pdf[xref_pos..];
        let mut lines = after_xref.split(|&b| b == b'\n');
        assert_eq!(lines.next().unwrap(), b"xref");
        let hdr = std::str::from_utf8(lines.next().unwrap()).unwrap();
        let count: usize = hdr.strip_prefix("0 ").unwrap().parse().unwrap();
        let mut live: Vec<(usize, usize)> = Vec::new();
        for id in 0..count {
            let line = lines.next().unwrap();
            assert_eq!(line.len(), 19, "20-byte xref entry incl. LF: {id}");
            let off: usize = std::str::from_utf8(&line[0..10]).unwrap().parse().unwrap();
            if line[17] == b'n' {
                assert!(pdf[off..].starts_with(format!("{id} 0 obj").as_bytes()));
                live.push((id, off));
            }
        }
        live.sort_unstable_by_key(|&(_, o)| o);
        let mut smask_forms = HashSet::new();
        let mut slices: HashMap<usize, &[u8]> = HashMap::new();
        for (i, &(id, off)) in live.iter().enumerate() {
            let end = live.get(i + 1).map_or(xref_pos, |&(_, n)| n);
            let raw = &pdf[off..end];
            slices.insert(id, raw);
            let body = raw
                .windows(3)
                .position(|w| w == b"obj")
                .map(|p| p + 3)
                .unwrap();
            let dict = match locate_object_stream(raw, body).unwrap() {
                Some((_, s, _)) => &raw[..s],
                None => raw,
            };
            collect_smask_form_ids(dict, &mut smask_forms);
        }
        assert!(
            smask_forms.len() >= 3,
            "expected SMask forms: {smask_forms:?}"
        );

        let mut normalized_count = 0usize;
        for id in smask_forms {
            let raw = slices[&id];
            let body = raw.windows(3).position(|w| w == b"obj").unwrap() + 3;
            let (_, s, _) = locate_object_stream(raw, body).unwrap().unwrap();
            let info = inspect_smask_form_dict(&raw[..s]).unwrap();
            if info.has_pattern_or_indirect_resources {
                continue;
            }
            let ([x0, y0, x1, y1], _, _) = info.bbox.expect("Form /BBox");
            assert!(
                x0 >= 0.0 && y0 >= 0.0 && x1 <= 1.0 && y1 <= 1.0,
                "SMask form {id} BBox outside [0, 1]²: [{x0} {y0} {x1} {y1}]"
            );
            assert!(
                info.has_matrix,
                "SMask form {id} missing compensating /Matrix"
            );
            normalized_count += 1;
        }
        assert!(
            normalized_count >= 3,
            "expected at least 3 normalized SMask forms, got {normalized_count}"
        );

        // Idempotent: re-running must not modify a single byte.
        assert_eq!(postprocess_pdf(pdf.clone()), pdf);
        // Must never emit scientific notation in PDF numbers.
        assert_eq!(format_pdf_f64(1.0 / 2048.0), "0.00048828125");
        assert_eq!(format_pdf_f64(-0.0), "0");
    }

    #[test]
    fn pdf_compression_modes_target_size_classifier_links_and_bookmarks() {
        use crate::pdf_optimize::{is_non_photo_rgb, optimize_pdf, share_target_size};

        // Mode parsing & metadata.
        assert_eq!(
            "original".parse::<PdfCompression>(),
            Ok(PdfCompression::Original)
        );
        assert_eq!(
            " Lossless ".parse::<PdfCompression>(),
            Ok(PdfCompression::Lossless)
        );
        assert_eq!("SHARE".parse::<PdfCompression>(), Ok(PdfCompression::Share));
        assert!("tiny".parse::<PdfCompression>().is_err());

        // Orientation-aware 2880x1620 fit without upscaling.
        assert_eq!(share_target_size(3840, 2160), (2880, 1620));
        assert_eq!(share_target_size(2160, 3840), (1620, 2880));
        assert_eq!(share_target_size(1920, 1080), (1920, 1080));
        assert_eq!(share_target_size(4000, 3000), (2160, 1620));
        assert_eq!(share_target_size(800, 600), (800, 600));

        // QR-like checkerboard (2 colors) and tinted 2-color QR are classified as non-photo.
        let mut qr = vec![255u8; 320 * 320 * 3];
        for y in 0..320 {
            for x in 0..320 {
                if ((x / 10) + (y / 10)) % 2 == 0 {
                    let i = (y * 320 + x) * 3;
                    qr[i] = 15;
                    qr[i + 1] = 23;
                    qr[i + 2] = 42;
                }
            }
        }
        assert!(
            is_non_photo_rgb(&qr, 320, 320),
            "tinted QR must be non-photo"
        );

        // Flat floor plan (white bg + black walls + 3 flat room fills) is non-photo.
        let mut plan = vec![255u8; 400 * 300 * 3];
        for y in 20..280 {
            for x in 20..380 {
                let i = (y * 400 + x) * 3;
                if x < 24 || x > 376 || y < 24 || y > 276 || x == 200 {
                    plan[i] = 0;
                    plan[i + 1] = 0;
                    plan[i + 2] = 0;
                } else if x < 200 {
                    plan[i] = 240;
                    plan[i + 1] = 248;
                    plan[i + 2] = 255;
                }
            }
        }
        assert!(
            is_non_photo_rgb(&plan, 400, 300),
            "floor plan must be non-photo"
        );

        // Continuous-tone noisy photo is classified as photo.
        let mut photo = vec![0u8; 400 * 300 * 3];
        let mut seed: u64 = 0x1234_5678_9abc_def0;
        for y in 0..300 {
            for x in 0..400 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let n = ((seed >> 56) as i32 % 25) - 12;
                let i = (y * 400 + x) * 3;
                photo[i] = (60 + (x / 3) as i32 + n).clamp(0, 255) as u8;
                photo[i + 1] = (80 + (y / 2) as i32 + n).clamp(0, 255) as u8;
                photo[i + 2] = (140 - (x / 4) as i32 + n).clamp(0, 255) as u8;
            }
        }
        assert!(
            !is_non_photo_rgb(&photo, 400, 300),
            "photo must be classified as photo"
        );

        // End-to-end 3-mode export on a 4K-photo + QR + alpha + tel:/https: + shadow slide.
        let dir = std::env::temp_dir().join(format!("canvas-pdf-comp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let photo_img = image::RgbImage::from_fn(3840, 2160, |x, y| {
            let h = x.wrapping_mul(2654435761) ^ y.wrapping_mul(2246822519);
            let n = ((h >> 24) as i32 % 19) - 9;
            image::Rgb([
                (50 + (x / 20) as i32 + n).clamp(0, 255) as u8,
                (70 + (y / 14) as i32 + n).clamp(0, 255) as u8,
                (160 - (x / 30) as i32 + n).clamp(0, 255) as u8,
            ])
        });
        photo_img.save(dir.join("photo.png")).unwrap();
        image::RgbImage::from_raw(320, 320, qr)
            .unwrap()
            .save(dir.join("qr.png"))
            .unwrap();
        let alpha_img = image::RgbaImage::from_fn(240, 240, |x, y| {
            if (x as i32 - 120).pow(2) + (y as i32 - 120).pow(2) < 90_i32.pow(2) {
                image::Rgba([59, 130, 246, 200])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        alpha_img.save(dir.join("alpha.png")).unwrap();

        let html = r#"<!doctype html><html><head><meta charset="utf-8">
        <meta name="canvas-viewport" content="1920x1080"><title>Modes</title></head>
        <body style="margin:0;width:1920px;height:1080px;position:relative;background:#fff">
          <img src="photo.png" style="position:absolute;left:0;top:0;width:960px;height:540px">
          <img src="qr.png" style="position:absolute;left:40px;top:600px;width:240px;height:240px">
          <img src="alpha.png" style="position:absolute;left:320px;top:600px;width:200px;height:200px">
          <a href="tel:+77001234567" style="position:absolute;left:600px;top:620px;width:260px;height:40px">Call</a>
          <a href="https://demo.example" style="position:absolute;left:600px;top:680px;width:260px;height:40px">Web</a>
          <a href="javascript:alert(1)" style="position:absolute;left:600px;top:740px;width:100px;height:20px">Skip</a>
          <div style="position:absolute;left:1300px;top:620px;width:260px;height:180px;background:#fef08a;transform:rotate(-6deg);box-shadow:0 20px 40px rgba(0,0,0,0.4)"></div>
        </body></html>"#;
        let html_path = dir.join("slide.html");
        std::fs::write(&html_path, html).unwrap();

        let mut doc = ArtboardDoc::from_file(&html_path, [1920, 1080], 1.0).unwrap();
        let orig = export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Original).unwrap();
        let lossless =
            export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Lossless).unwrap();
        let share = export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Share).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            lossless.len() <= orig.len(),
            "lossless {} > orig {}",
            lossless.len(),
            orig.len()
        );
        assert!(
            share.len() < orig.len(),
            "share {} >= orig {}",
            share.len(),
            orig.len()
        );

        // Share must contain the 2880x1620 downscaled photo, baseline SOF0 (no SOF2 progressive),
        // and must NOT contain a 3840-wide copy.
        assert!(count(&share, b"/Width 2880") >= 1 && count(&share, b"/Height 1620") >= 1);
        assert_eq!(count(&share, b"/Width 3840"), 0);
        // Check every DCTDecode image stream in Share is baseline SOF0 (not progressive SOF2).
        let xref_pos = share.windows(6).rposition(|w| w == b"\nxref\n").unwrap() + 1;
        let mut i = 0;
        let mut dct_checked = 0;
        while i < xref_pos {
            if share[i..].starts_with(b"stream\n") {
                let hdr_start = i.saturating_sub(256);
                let hdr = &share[hdr_start..i];
                if count(hdr, b"/DCTDecode") > 0 {
                    let s = &share[i + 7..];
                    if s.starts_with(&[0xff, 0xd8]) {
                        let mut p = 2;
                        let mut saw_sof0 = false;
                        while p + 4 < s.len() && s[p] == 0xff {
                            let mk = s[p + 1];
                            if mk == 0xda {
                                break;
                            }
                            let len = u16::from_be_bytes([s[p + 2], s[p + 3]]) as usize;
                            assert_ne!(mk, 0xc2, "progressive SOF2 JPEG is forbidden for Quartz");
                            if mk == 0xc0 {
                                saw_sof0 = true;
                                if s[p + 9] == 3 {
                                    // 4:2:0 chroma subsampling for RGB photos.
                                    assert_eq!(
                                        [s[p + 11], s[p + 14], s[p + 17]],
                                        [0x22, 0x11, 0x11]
                                    );
                                }
                            }
                            p += 2 + len;
                        }
                        assert!(saw_sof0, "expected baseline SOF0 JPEG");
                        dct_checked += 1;
                    }
                }
            }
            i += 1;
        }
        assert!(
            dct_checked >= 1,
            "expected at least one DCTDecode stream in share PDF"
        );

        // All 3 modes preserve Quartz SMask normalization, tel:/https: links, and skip javascript:.
        for (label, pdf) in [("orig", &orig), ("lossless", &lossless), ("share", &share)] {
            assert!(
                count(pdf, b"/BBox [0 0 1 1]") >= 1 || count(pdf, b"/BBox[0 0 1 1]") >= 1,
                "{label} missing SMask fix"
            );
            assert!(
                count(pdf, b"tel:+77001234567") >= 1,
                "{label} missing tel: link"
            );
            assert!(
                count(pdf, b"https://demo.example") >= 1,
                "{label} missing https: link"
            );
            assert_eq!(
                count(pdf, b"javascript:"),
                0,
                "{label} leaked javascript: link"
            );
        }

        // Lossless optimization preserves /Outlines bookmarks, deduplicates key-reordered dicts,
        // removes unreferenced objects, and renumbers densely.
        let mut syn = Vec::new();
        syn.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        let bodies: &[&[u8]] = &[
            b"1 0 obj\n<</Type /Catalog /Pages 2 0 R /Outlines 5 0 R>>\nendobj\n",
            b"2 0 obj\n<</Type /Pages /Count 1 /Kids [3 0 R]>>\nendobj\n",
            b"3 0 obj\n<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources <</ExtGState <</A 7 0 R /B 8 0 R>>>>>>\nendobj\n",
            b"4 0 obj\n<</Orphan true>>\nendobj\n",
            b"5 0 obj\n<</Type /Outlines /First 6 0 R /Last 6 0 R /Count 1>>\nendobj\n",
            b"6 0 obj\n<</Title (Intro) /Parent 5 0 R /Dest [3 0 R /Fit]>>\nendobj\n",
            b"7 0 obj\n<</ca .5 /BM /Normal>>\nendobj\n",
            b"8 0 obj\n<</BM /Normal /ca .5>>\nendobj\n",
        ];
        for b in bodies {
            offs.push(syn.len());
            syn.extend_from_slice(b);
        }
        let xp = syn.len();
        write!(syn, "xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).unwrap();
        for o in offs {
            write!(syn, "{o:010} 00000 n \n").unwrap();
        }
        write!(
            syn,
            "trailer\n<</Size {} /Root 1 0 R>>\nstartxref\n{xp}\n%%EOF\n",
            bodies.len() + 1
        )
        .unwrap();

        let opt = optimize_pdf(syn.clone(), PdfCompression::Lossless, false);
        assert!(opt.len() < syn.len());
        assert!(count(&opt, b"/Outlines") >= 1 && count(&opt, b"(Intro)") == 1);
        assert_eq!(count(&opt, b"/Orphan"), 0, "unreferenced object pruned");
        assert_eq!(
            count(&opt, b"/ca .5"),
            1,
            "key-reordered ExtGState deduplicated"
        );
        assert_eq!(
            count(&opt, b"/Size 7"),
            1,
            "densely renumbered 8 -> 6 live objects"
        );
    }

    #[test]
    fn share_mode_never_bloats_small_gradient_or_noisy_assets() {
        let dir = std::env::temp_dir().join(format!(
            "napkin-canvas-pdf-small-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let (w, h) = (120u32, 120u32);
        let mut grad = image::RgbImage::new(w, h);
        let mut noise = image::RgbImage::new(w, h);
        let mut seed = 0x9e37_79b9u32;
        for y in 0..h {
            for x in 0..w {
                grad.put_pixel(x, y, image::Rgb([(x * 2) as u8, (y * 2) as u8, 128]));
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let r = (seed >> 24) as u8;
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let g = (seed >> 24) as u8;
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let b = (seed >> 24) as u8;
                noise.put_pixel(x, y, image::Rgb([r, g, b]));
            }
        }
        grad.save(dir.join("grad.png")).unwrap();
        noise.save(dir.join("noise.png")).unwrap();

        let grad_html = dir.join("grad.html");
        std::fs::write(
            &grad_html,
            "<!doctype html><style>html,body{margin:0;width:400px;height:400px;background:#fff}</style><img src=\"grad.png\" width=\"120\" height=\"120\">",
        )
        .unwrap();
        let noise_html = dir.join("noise.html");
        std::fs::write(
            &noise_html,
            "<!doctype html><style>html,body{margin:0;width:400px;height:400px;background:#fff}</style><img src=\"noise.png\" width=\"120\" height=\"120\">",
        )
        .unwrap();

        for (name, path, expect_paeth) in
            [("grad", &grad_html, true), ("noise", &noise_html, false)]
        {
            let mut doc = canvas_html::ArtboardDoc::from_file(path, [400, 400], 1.0).unwrap();
            let orig =
                export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Original).unwrap();
            let lossless =
                export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Lossless).unwrap();
            let share = export_deck_pdf_bytes_with(&mut [&mut doc], PdfCompression::Share).unwrap();
            assert!(
                lossless.len() <= orig.len(),
                "{name}: lossless {} > orig {}",
                lossless.len(),
                orig.len()
            );
            assert!(
                share.len() <= lossless.len(),
                "{name}: share {} > lossless {}",
                share.len(),
                lossless.len()
            );
            if expect_paeth {
                assert!(
                    share.windows(13).any(|w| w == b"/Predictor 14"),
                    "{name}: expected lossless PNG Paeth predictor in share PDF"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
