//! Artboard display-list cache: live Blitz documents (`stylo` + `taffy` + `parley`) painted
//! through [`anyrender_skia::SkiaScenePainter`] into resolution-independent `SkPicture`s, plus
//! mipmapped raster `SkImage`s for zoomed-out thumbnails and decoded image-card assets.
//!
//! # Coordinate spaces and scale
//!
//! [`blitz_paint::paint_scene`]`(painter, doc, scale, width, height, x, y)` multiplies every
//! *box* position by `scale` and clips to `0..width × 0..height` **device** pixels — but text
//! comes pre-shaped by `parley` at the document's own viewport scale ([`ArtboardDoc::scale`]):
//! glyph runs are positioned in `doc.scale` device pixels and blitz-paint divides font sizes by
//! `scale` assuming the two agree. Painting with any `scale != doc.scale` therefore
//! misplaces and mis-sizes text. Every paint here uses `scale = doc.scale` with
//! `width × height = doc.physical_size()`.
//!
//! The resulting display list is then normalised to **CSS pixels**: when `doc.scale == 1.0`
//! the recording already is (`0..viewport[0] × 0..viewport[1]`); otherwise the device-pixel
//! recording is wrapped in an outer picture scaled by `1 / doc.scale`. Either way the cached
//! [`Picture`] has a cull rect of exactly the CSS viewport and draws crisply at any camera zoom
//! (2%–1600%) because glyphs and paths stay vectors until the GPU rasterises them.
//!
//! # `set_matrix` is absolute
//!
//! `SkiaScenePainter` positions everything with `SkCanvas::setMatrix`, which *replaces* the
//! canvas matrix. Painting straight into a canvas that already carries a camera transform
//! would throw that transform away. Inside an `SkPicture` however, recorded `setMatrix` calls
//! are replayed relative to the matrix in effect at `drawPicture` time, so pictures compose
//! with any transform. [`ArtboardCache::paint_doc_into_canvas`] paints directly only when the
//! canvas matrix is identity, and goes through a picture otherwise.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyrender_skia::{SkiaSceneCache, SkiaScenePainter};
use canvas_html::{ArtboardDoc, HtmlError};
use skia_safe::{
    AlphaType, Canvas, Color, ColorType, Data, Image, ImageInfo, Matrix, Picture, PictureRecorder,
    Rect as SkRect, SurfaceProps, image::CachingHint, images, surfaces,
};

/// Backdrop painted behind an artboard whose root/body background is transparent, matching what
/// a browser shows for a top-level page.
pub const ARTBOARD_BACKDROP: Color = Color::WHITE;

/// Smallest raster scale [`ArtboardCache::get_or_raster`] produces (1/64 ≈ a 30×17 px thumb of
/// a 1920×1080 slide).
pub const MIN_RASTER_SCALE: f32 = 1.0 / 64.0;

/// Largest raster scale [`ArtboardCache::get_or_raster`] produces.
pub const MAX_RASTER_SCALE: f32 = 4.0;

/// Longest raster edge in pixels (Metal's texture limit is 16384).
pub const MAX_RASTER_EDGE: u32 = 16_384;

/// Default global byte budget for cached artboard raster thumbnails (256 MiB).
pub const DEFAULT_MAX_RASTER_BYTES: usize = 256 * 1024 * 1024;

/// Default maximum number of cached artboard display lists (`SkPicture`s).
pub const DEFAULT_MAX_PICTURES: usize = 256;

/// Mip buckets kept per artboard before the least recently used one is evicted.
const MAX_RASTERS_PER_ARTBOARD: usize = 3;

/// Longest edge SVG image-card assets are rasterised to.
const SVG_RASTER_EDGE: f32 = 2048.0;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("artboard has an empty viewport ({width}x{height})")]
    EmptyViewport { width: u32, height: u32 },
    #[error("artboard is still waiting for render-blocking resources")]
    PendingResources,
    #[error("failed to record the artboard display list")]
    Record,
    #[error("failed to allocate a {width}x{height} raster surface")]
    Surface { width: i32, height: i32 },
    #[error("crop {x},{y} {w}x{h} does not overlap the {viewport_w}x{viewport_h} artboard")]
    InvalidCrop {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        viewport_w: u32,
        viewport_h: u32,
    },
    #[error("failed to encode {format}")]
    Encode { format: &'static str },
    #[error("failed to decode image {path}: {reason}")]
    Decode { path: PathBuf, reason: String },
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("PDF export needs at least one artboard")]
    EmptyDeck,
    #[error(transparent)]
    Html(#[from] HtmlError),
}

impl RenderError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Text contrast and gamma Chromium builds Skia with (`SK_GAMMA_CONTRAST` /
/// `SK_GAMMA_EXPONENT`), mirroring `anyrender_skia`'s private `surface_props()`. A gamma of 0
/// means sRGB. Skia's own defaults (contrast 0.5) render text lighter and blurrier than Chrome.
const TEXT_CONTRAST_AND_GAMMA: Option<(f32, f32)> = if cfg!(target_os = "ios") {
    None
} else if cfg!(target_os = "macos") {
    Some((0.0, 0.0))
} else if cfg!(target_os = "windows") {
    Some((1.0, 0.0))
} else if cfg!(target_os = "android") {
    Some((0.0, 1.4))
} else {
    Some((0.2, 1.2))
};

/// Surface properties for every surface artboards are drawn into (raster shots, thumbnails and
/// the Metal window surface), so text is as sharp as Chromium's.
pub fn chromium_surface_props() -> SurfaceProps {
    let props = SurfaceProps::default();
    let Some((contrast, gamma)) = TEXT_CONTRAST_AND_GAMMA else {
        return props;
    };
    SurfaceProps::new_with_text_properties(props.flags(), props.pixel_geometry(), contrast, gamma)
}

/// Allocates an N32 premultiplied raster surface with [`chromium_surface_props`].
pub(crate) fn raster_surface(width: i32, height: i32) -> Result<skia_safe::Surface, RenderError> {
    let info = ImageInfo::new_n32_premul((width, height), None);
    surfaces::raster(&info, None, Some(&chromium_surface_props()))
        .ok_or(RenderError::Surface { width, height })
}

fn same_scale(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn check_paintable(doc: &ArtboardDoc) -> Result<(), RenderError> {
    let [width, height] = doc.viewport;
    if width == 0 || height == 0 {
        return Err(RenderError::EmptyViewport { width, height });
    }
    if doc.base_doc().has_pending_critical_resources() {
        return Err(RenderError::PendingResources);
    }
    Ok(())
}

/// Paints `doc` at its own scale (`doc.scale`, `doc.physical_size()`) onto `canvas` from the
/// canvas's current state. The canvas matrix should be identity (see the module docs); the
/// matrix and clip are restored afterwards.
pub(crate) fn paint_doc_direct(
    scene_cache: &mut SkiaSceneCache,
    canvas: &Canvas,
    doc: &mut ArtboardDoc,
) -> Result<(), RenderError> {
    paint_doc_with_cache(scene_cache, canvas, doc, true)
}

fn paint_doc_with_cache(
    scene_cache: &mut SkiaSceneCache,
    canvas: &Canvas,
    doc: &mut ArtboardDoc,
    advance_gen: bool,
) -> Result<(), RenderError> {
    check_paintable(doc)?;
    let [width, height] = doc.physical_size();
    let scale = f64::from(doc.scale);
    let save_count = canvas.save();
    // Artboards are pages: nothing (overflowing box-shadows, transforms) bleeds outside.
    canvas.clip_rect(SkRect::from_wh(width as f32, height as f32), None, true);
    {
        let mut painter =
            crate::glyph_text::NotingFonts(SkiaScenePainter::new(canvas, scene_cache));
        blitz_paint::paint_scene(&mut painter, doc.base_doc_mut(), scale, width, height, 0, 0);
    }
    canvas.restore_to_count(save_count);
    if advance_gen {
        scene_cache.next_gen();
    }
    Ok(())
}

/// Records `doc` into a CSS-pixel [`Picture`] whose cull rect is exactly
/// `0..viewport[0] × 0..viewport[1]` (see the module docs for why it is recorded at
/// `doc.scale` first).
pub(crate) fn record_doc_picture(
    scene_cache: &mut SkiaSceneCache,
    doc: &mut ArtboardDoc,
) -> Result<Picture, RenderError> {
    record_doc_picture_inner(scene_cache, doc, true)
}

/// Like [`record_doc_picture`], without advancing `scene_cache`'s generation afterwards.
/// Callers recording a multi-page batch (such as PDF export) keep `SkTypeface` instances alive
/// across all pages — even when an intermediate slide omits a font — so Skia's PDF backend
/// deduplicates embedded fonts by `uniqueID` instead of re-embedding them per page.
pub(crate) fn record_doc_picture_batched(
    scene_cache: &mut SkiaSceneCache,
    doc: &mut ArtboardDoc,
) -> Result<Picture, RenderError> {
    record_doc_picture_inner(scene_cache, doc, false)
}

fn record_doc_picture_inner(
    scene_cache: &mut SkiaSceneCache,
    doc: &mut ArtboardDoc,
    advance_gen: bool,
) -> Result<Picture, RenderError> {
    check_paintable(doc)?;
    let [css_w, css_h] = doc.viewport;
    let css_bounds = SkRect::from_wh(css_w as f32, css_h as f32);
    let scale = f64::from(doc.scale);

    let links = canvas_html::extract_links(doc);
    let mut recorder = PictureRecorder::new();
    if same_scale(scale, 1.0) && doc.physical_size() == doc.viewport {
        let canvas = recorder.begin_recording(css_bounds, true);
        paint_doc_with_cache(scene_cache, canvas, doc, advance_gen)?;
        annotate_links(canvas, &links);
        return recorder
            .finish_recording_as_picture(Some(&css_bounds))
            .ok_or(RenderError::Record);
    }

    let [device_w, device_h] = doc.physical_size();
    let device_bounds = SkRect::from_wh(device_w as f32, device_h as f32);
    let canvas = recorder.begin_recording(device_bounds, true);
    paint_doc_with_cache(scene_cache, canvas, doc, advance_gen)?;
    let device_picture = recorder
        .finish_recording_as_picture(Some(&device_bounds))
        .ok_or(RenderError::Record)?;

    let to_css = Matrix::scale((
        css_w as f32 / device_w as f32,
        css_h as f32 / device_h as f32,
    ));
    let canvas = recorder.begin_recording(css_bounds, false);
    canvas.draw_picture(&device_picture, Some(&to_css), None);
    annotate_links(canvas, &links);
    recorder
        .finish_recording_as_picture(Some(&css_bounds))
        .ok_or(RenderError::Record)
}

/// Records clickable PDF URL annotations (ignored on raster/GPU backends).
fn annotate_links(canvas: &Canvas, links: &[(canvas_model::Rect, String)]) {
    for (rect, href) in links {
        if let Ok(cstr) = std::ffi::CString::new(href.as_str()) {
            let data = skia_safe::Data::new_cstr(&cstr);
            let sk = SkRect::from_xywh(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32);
            canvas.annotate_rect_with_url(sk, &data);
        }
    }
}

/// Rasterises a CSS-pixel `picture` of a `viewport`-sized artboard at `scale` device px per CSS
/// px on top of `backdrop`.
pub(crate) fn rasterize_picture(
    picture: &Picture,
    viewport: [u32; 2],
    scale: f32,
    backdrop: Color,
) -> Result<Image, RenderError> {
    let [css_w, css_h] = viewport;
    if css_w == 0 || css_h == 0 {
        return Err(RenderError::EmptyViewport {
            width: css_w,
            height: css_h,
        });
    }
    let width = ((css_w as f32) * scale).round().max(1.0) as i32;
    let height = ((css_h as f32) * scale).round().max(1.0) as i32;
    let mut surface = raster_surface(width, height)?;
    let canvas = surface.canvas();
    canvas.clear(backdrop);
    // Exact fit, so rounding never leaves a hairline of backdrop on the right/bottom edge.
    canvas.scale((width as f32 / css_w as f32, height as f32 / css_h as f32));
    canvas.draw_picture(picture, None, None);
    Ok(surface.image_snapshot())
}

/// Power-of-two raster bucket for a requested scale: `2^bucket >= scale`, so cached thumbnails
/// are always downsampled (never magnified) when drawn.
pub fn raster_scale_bucket(scale: f32) -> i32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(MIN_RASTER_SCALE, MAX_RASTER_SCALE)
    } else {
        1.0
    };
    // Tolerate float noise just above a power of two (0.5000001 stays in the 0.5 bucket).
    (scale.log2() - 1e-4).ceil() as i32
}

/// Device-pixel scale of a raster bucket.
pub fn raster_bucket_scale(bucket: i32) -> f32 {
    2f32.powi(bucket)
}

/// Largest bucket `<= bucket` whose raster stays within [`MAX_RASTER_EDGE`].
fn fit_bucket(bucket: i32, viewport: [u32; 2]) -> i32 {
    let longest = viewport[0].max(viewport[1]).max(1) as f32;
    let min_bucket = raster_scale_bucket(MIN_RASTER_SCALE);
    let mut bucket = bucket;
    while bucket > min_bucket && longest * raster_bucket_scale(bucket) > MAX_RASTER_EDGE as f32 {
        bucket -= 1;
    }
    bucket
}

/// What a cached display list was recorded from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DocStamp {
    revision: String,
    viewport: [u32; 2],
    scale_bits: u32,
}

impl DocStamp {
    fn of(doc: &ArtboardDoc) -> Self {
        Self {
            revision: doc.revision.clone(),
            viewport: doc.viewport,
            scale_bits: doc.scale.to_bits(),
        }
    }

    fn matches(&self, doc: &ArtboardDoc) -> bool {
        self.viewport == doc.viewport
            && self.scale_bits == doc.scale.to_bits()
            && self.revision == doc.revision
    }
}

fn raster_image_bytes(image: &Image) -> usize {
    let w = image.width().max(0) as usize;
    let h = image.height().max(0) as usize;
    let base = w.saturating_mul(h).saturating_mul(4);
    if image.has_mipmaps() {
        base.saturating_mul(4) / 3
    } else {
        base
    }
}

struct RasterEntry {
    bucket: i32,
    image: Image,
    bytes: usize,
    last_used: u64,
}

struct ArtboardEntry {
    stamp: DocStamp,
    picture: Picture,
    rasters: Vec<RasterEntry>,
    last_used: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn of(path: &Path) -> Result<Self, RenderError> {
        let meta = std::fs::metadata(path).map_err(|e| RenderError::io(path, e))?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

struct CachedImage {
    stamp: FileStamp,
    image: Image,
}

/// Hit/miss counters, for the HUD and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub picture_hits: u64,
    pub picture_misses: u64,
    pub raster_hits: u64,
    pub raster_misses: u64,
    pub image_hits: u64,
    pub image_misses: u64,
}

/// Per-artboard display-list cache. Keys are card ids or artboard paths; an entry is reused
/// while the document's `(revision, viewport, scale)` is unchanged.
///
/// Live DOM mutations that do not change `revision` (e.g. an inline text-edit preview made via
/// [`ArtboardDoc::base_doc_mut`]) must be followed by [`ArtboardCache::invalidate`].
pub struct ArtboardCache {
    scene_cache: SkiaSceneCache,
    entries: HashMap<String, ArtboardEntry>,
    images: HashMap<PathBuf, CachedImage>,
    tick: u64,
    max_raster_bytes: usize,
    raster_bytes: usize,
    max_pictures: usize,
    stats: CacheStats,
}

impl fmt::Debug for ArtboardCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtboardCache")
            .field("artboards", &self.entries.len())
            .field("images", &self.images.len())
            .field("raster_bytes", &self.raster_bytes)
            .field("max_raster_bytes", &self.max_raster_bytes)
            .field("max_pictures", &self.max_pictures)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Default for ArtboardCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ArtboardCache {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_PICTURES, DEFAULT_MAX_RASTER_BYTES)
    }

    pub fn with_limits(max_pictures: usize, max_raster_bytes: usize) -> Self {
        Self {
            scene_cache: SkiaSceneCache::new(),
            entries: HashMap::new(),
            images: HashMap::new(),
            tick: 0,
            max_raster_bytes,
            raster_bytes: 0,
            max_pictures,
            stats: CacheStats::default(),
        }
    }

    /// Approximate byte footprint of all cached artboard raster thumbnails.
    pub fn raster_bytes(&self) -> usize {
        self.raster_bytes
    }

    /// The shared `anyrender_skia` font/image/typeface cache, for painting other scenes.
    pub fn scene_cache_mut(&mut self) -> &mut SkiaSceneCache {
        &mut self.scene_cache
    }

    /// Paints `doc` (uncached) at `canvas`'s origin with `scale` device px per CSS px on top of
    /// the canvas's current matrix and clip.
    ///
    /// With an identity canvas matrix and `scale == doc.scale` this is a direct
    /// `blitz_paint::paint_scene(SkiaScenePainter::new(canvas, cache), doc, scale, w, h, 0, 0)`;
    /// otherwise the document is recorded into a CSS-px picture first and drawn through
    /// `scale` × the existing matrix (see the module docs). Failures (e.g. pending
    /// resources) are logged and leave the canvas untouched.
    pub fn paint_doc_into_canvas(&mut self, canvas: &Canvas, doc: &mut ArtboardDoc, scale: f64) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let result = if canvas.local_to_device_as_3x3().is_identity()
            && same_scale(scale, f64::from(doc.scale))
        {
            paint_doc_direct(&mut self.scene_cache, canvas, doc)
        } else {
            record_doc_picture(&mut self.scene_cache, doc).map(|picture| {
                let save_count = canvas.save();
                canvas.scale((scale as f32, scale as f32));
                canvas.draw_picture(&picture, None, None);
                canvas.restore_to_count(save_count);
            })
        };
        if let Err(err) = result {
            tracing::warn!(path = ?doc.path, %err, "artboard paint skipped");
        }
    }

    /// Records `doc` into a fresh CSS-pixel [`Picture`] (`0..viewport[0] × 0..viewport[1]`)
    /// that scales crisply to any zoom. Does not touch the cache.
    pub fn paint_to_picture(&mut self, doc: &mut ArtboardDoc) -> Result<Picture, RenderError> {
        record_doc_picture(&mut self.scene_cache, doc)
    }

    /// The cached display list for `key`, re-recorded only when the document's revision,
    /// viewport or scale changed. Hits are a hash lookup plus a refcount bump.
    pub fn get_or_render(
        &mut self,
        key: &str,
        doc: &mut ArtboardDoc,
    ) -> Result<Picture, RenderError> {
        if let Some(entry) = self.entries.get_mut(key)
            && entry.stamp.matches(doc)
        {
            self.tick += 1;
            entry.last_used = self.tick;
            self.stats.picture_hits += 1;
            return Ok(entry.picture.clone());
        }
        self.stats.picture_misses += 1;
        let picture = record_doc_picture(&mut self.scene_cache, doc)?;
        self.tick += 1;
        let tick = self.tick;
        if let Some(old) = self.entries.insert(
            key.to_owned(),
            ArtboardEntry {
                stamp: DocStamp::of(doc),
                picture: picture.clone(),
                rasters: Vec::new(),
                last_used: tick,
            },
        ) {
            let removed_bytes: usize = old.rasters.iter().map(|r| r.bytes).sum();
            self.raster_bytes = self.raster_bytes.saturating_sub(removed_bytes);
        }
        self.evict_pictures(key);
        Ok(picture)
    }

    /// A cached, mipmapped raster of `key` for drawing at roughly `scale` device px per CSS px
    /// (camera zoom × HiDPI factor). Rasters are bucketed to the next power of two
    /// (`1/64 ..= 4`), so the returned image is `viewport × 2^bucket` pixels and should be
    /// drawn into the card rect with linear + mipmap sampling.
    pub fn get_or_raster(
        &mut self,
        key: &str,
        doc: &mut ArtboardDoc,
        scale: f32,
    ) -> Result<Image, RenderError> {
        let picture = self.get_or_render(key, doc)?;
        let bucket = fit_bucket(raster_scale_bucket(scale), doc.viewport);
        self.tick += 1;
        let tick = self.tick;
        {
            let entry = self.entries.get_mut(key).ok_or(RenderError::Record)?;
            if let Some(raster) = entry.rasters.iter_mut().find(|r| r.bucket == bucket) {
                raster.last_used = tick;
                self.stats.raster_hits += 1;
                return Ok(raster.image.clone());
            }
        }
        self.stats.raster_misses += 1;
        let image = rasterize_picture(
            &picture,
            doc.viewport,
            raster_bucket_scale(bucket),
            ARTBOARD_BACKDROP,
        )?;
        let image = image.with_default_mipmaps().unwrap_or(image);
        let bytes = raster_image_bytes(&image);
        {
            let entry = self.entries.get_mut(key).ok_or(RenderError::Record)?;
            if entry.rasters.len() >= MAX_RASTERS_PER_ARTBOARD
                && let Some(lru) = entry
                    .rasters
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| r.last_used)
                    .map(|(i, _)| i)
            {
                let removed = entry.rasters.swap_remove(lru);
                self.raster_bytes = self.raster_bytes.saturating_sub(removed.bytes);
            }
            entry.rasters.push(RasterEntry {
                bucket,
                image: image.clone(),
                bytes,
                last_used: tick,
            });
            self.raster_bytes = self.raster_bytes.saturating_add(bytes);
        }
        self.evict_rasters(key, bucket);
        Ok(image)
    }

    fn evict_pictures(&mut self, keep_key: &str) {
        let limit = self.max_pictures.max(1);
        while self.entries.len() > limit {
            let Some(victim_key) = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != keep_key)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                let removed_bytes: usize = removed.rasters.iter().map(|r| r.bytes).sum();
                self.raster_bytes = self.raster_bytes.saturating_sub(removed_bytes);
            }
        }
    }

    fn evict_rasters(&mut self, keep_key: &str, keep_bucket: i32) {
        while self.raster_bytes > self.max_raster_bytes {
            let victim = self
                .entries
                .iter()
                .flat_map(|(k, entry)| {
                    entry
                        .rasters
                        .iter()
                        .enumerate()
                        .filter(move |(_, r)| !(k == keep_key && r.bucket == keep_bucket))
                        .map(move |(idx, r)| (k.as_str(), idx, r.last_used))
                })
                .min_by_key(|&(_, _, last_used)| last_used)
                .map(|(k, idx, _)| (k.to_owned(), idx));
            let Some((victim_key, victim_idx)) = victim else {
                break;
            };
            if let Some(entry) = self.entries.get_mut(&victim_key) {
                let removed = entry.rasters.swap_remove(victim_idx);
                self.raster_bytes = self.raster_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    /// Whether `key` holds a display list that is current for `doc`.
    pub fn is_fresh(&self, key: &str, doc: &ArtboardDoc) -> bool {
        self.entries.get(key).is_some_and(|e| e.stamp.matches(doc))
    }

    /// Drops the display list and rasters cached for `key`.
    pub fn invalidate(&mut self, key: &str) {
        if let Some(removed) = self.entries.remove(key) {
            let removed_bytes: usize = removed.rasters.iter().map(|r| r.bytes).sum();
            self.raster_bytes = self.raster_bytes.saturating_sub(removed_bytes);
        }
    }

    /// Drops every cached display list, raster and decoded image.
    pub fn invalidate_all(&mut self) {
        self.entries.clear();
        self.images.clear();
        self.raster_bytes = 0;
    }

    /// Number of cached artboards.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Decodes (once) a PNG / JPEG / WebP / GIF / BMP / SVG asset for a `CardKind::Image` card.
    /// Raster images keep their pixel size; SVGs are rasterised so their longest edge is
    /// 2048 px. Entries are revalidated against the file's size and mtime on every call.
    pub fn load_image_cached(&mut self, path: &Path) -> Result<Image, RenderError> {
        let canonical = std::fs::canonicalize(path).map_err(|e| RenderError::io(path, e))?;
        let stamp = FileStamp::of(&canonical)?;
        if let Some(cached) = self.images.get(&canonical)
            && cached.stamp == stamp
        {
            self.stats.image_hits += 1;
            return Ok(cached.image.clone());
        }
        self.stats.image_misses += 1;
        let bytes = std::fs::read(&canonical).map_err(|e| RenderError::io(&canonical, e))?;
        let image = if is_svg(&canonical, &bytes) {
            self.decode_svg(&canonical, &bytes)?
        } else {
            decode_raster(&canonical, &bytes)?
        };
        let image = image.with_default_mipmaps().unwrap_or(image);
        self.images.insert(
            canonical,
            CachedImage {
                stamp,
                image: image.clone(),
            },
        );
        Ok(image)
    }

    /// Renders an SVG file through Blitz (`<img>` → usvg → anyrender), so image cards support
    /// exactly the SVG feature set artboards do.
    fn decode_svg(&mut self, path: &Path, bytes: &[u8]) -> Result<Image, RenderError> {
        let decode_err = |reason: String| RenderError::Decode {
            path: path.to_path_buf(),
            reason,
        };
        // Only the intrinsic size is needed here (Blitz parses the file again to paint it), so
        // nested `<image>` hrefs are not resolved.
        let tree = usvg::Tree::from_data(
            bytes,
            &usvg::Options::default(),
            &usvg::Resolvers::default(),
        )
        .map_err(|e| decode_err(e.to_string()))?;
        let size = tree.size();
        let width = size.width().ceil().max(1.0) as u32;
        let height = size.height().ceil().max(1.0) as u32;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| decode_err("not a file".into()))?;
        let html = format!(
            "<!doctype html><html><head><style>\
             html,body{{margin:0;padding:0;background:transparent;overflow:hidden}}\
             img{{display:block;width:{width}px;height:{height}px}}\
             </style></head><body><img src=\"{}\"></body></html>",
            percent_encode_segment(&file_name)
        );
        let mut doc = ArtboardDoc::from_html(html, path.parent(), [width, height], 1.0)?;
        if let Some(failure) = doc.net_failures().into_iter().next() {
            return Err(decode_err(format!("{failure:?}")));
        }
        let picture = record_doc_picture(&mut self.scene_cache, &mut doc)?;
        let scale = (SVG_RASTER_EDGE / width.max(height) as f32).clamp(MIN_RASTER_SCALE, 64.0);
        rasterize_picture(&picture, [width, height], scale, Color::TRANSPARENT)
    }
}

fn is_svg(path: &Path, bytes: &[u8]) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("svg" | "svgz")) {
        return true;
    }
    let head = &bytes[..bytes.len().min(512)];
    let head = String::from_utf8_lossy(head);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg"))
}

/// Decodes a raster image with Skia's codecs (PNG, JPEG, GIF, BMP, ICO), falling back to the
/// `image` crate (WebP, TIFF, …) for formats this Skia build lacks.
fn decode_raster(path: &Path, bytes: &[u8]) -> Result<Image, RenderError> {
    if let Some(image) = Image::from_encoded(Data::new_copy(bytes))
        .and_then(|lazy| lazy.make_raster_image(None, CachingHint::Allow))
    {
        return Ok(image);
    }
    let decoded = image::load_from_memory(bytes)
        .map_err(|e| RenderError::Decode {
            path: path.to_path_buf(),
            reason: e.to_string(),
        })?
        .into_rgba8();
    let (width, height) = decoded.dimensions();
    let info = ImageInfo::new(
        (width as i32, height as i32),
        ColorType::RGBA8888,
        AlphaType::Unpremul,
        None,
    );
    images::raster_from_data(&info, Data::new_copy(decoded.as_raw()), width as usize * 4)
        .ok_or_else(|| RenderError::Decode {
            path: path.to_path_buf(),
            reason: format!("cannot wrap {width}x{height} RGBA pixels"),
        })
}

/// Percent-encodes one URL path segment (everything except RFC 3986 unreserved characters).
fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Instant;

    pub(crate) fn deck_dir() -> PathBuf {
        let in_tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        if in_tree.is_dir() {
            return in_tree;
        }
        // Builds that include this file by path from outside the workspace: resolve from the
        // source file (`<root>/crates/canvas-render/src/artboard.rs`).
        Path::new(file!())
            .ancestors()
            .nth(4)
            .unwrap_or(Path::new("."))
            .join("examples/demo-deck")
    }

    pub(crate) fn deck_doc(name: &str, scale: f32) -> ArtboardDoc {
        ArtboardDoc::from_file(&deck_dir().join(name), canvas_html::DEFAULT_VIEWPORT, scale)
            .unwrap_or_else(|e| panic!("load {name}: {e}"))
    }

    /// RGBA8 unpremultiplied pixels of a raster image.
    pub(crate) fn pixels(image: &Image) -> (Vec<u8>, usize, usize) {
        let (w, h) = (image.width() as usize, image.height() as usize);
        let info = ImageInfo::new(
            (w as i32, h as i32),
            ColorType::RGBA8888,
            AlphaType::Unpremul,
            None,
        );
        let mut out = vec![0u8; w * h * 4];
        assert!(image.read_pixels(&info, &mut out, w * 4, (0, 0), CachingHint::Allow));
        (out, w, h)
    }

    pub(crate) fn px(buf: &(Vec<u8>, usize, usize), x: usize, y: usize) -> [u8; 4] {
        let i = (y * buf.1 + x) * 4;
        [buf.0[i], buf.0[i + 1], buf.0[i + 2], buf.0[i + 3]]
    }

    /// Mean absolute per-channel difference between two equally sized RGBA buffers.
    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        sum as f64 / a.len() as f64
    }

    #[test]
    fn surface_props_match_chromium_on_macos() {
        let props = chromium_surface_props();
        if cfg!(target_os = "macos") {
            assert_eq!(props.text_contrast(), 0.0);
            assert_eq!(props.text_gamma(), 0.0);
        }
        assert_eq!(
            props.pixel_geometry(),
            SurfaceProps::default().pixel_geometry()
        );
    }

    #[test]
    fn scale_buckets_are_powers_of_two_rounding_up() {
        assert_eq!(raster_scale_bucket(1.0), 0);
        assert_eq!(raster_scale_bucket(0.5), -1);
        assert_eq!(raster_scale_bucket(0.5000001), -1);
        assert_eq!(raster_scale_bucket(0.3), -1);
        assert_eq!(raster_scale_bucket(0.26), -1);
        assert_eq!(raster_scale_bucket(0.2), -2);
        assert_eq!(raster_scale_bucket(1.5), 1);
        assert_eq!(raster_scale_bucket(100.0), 2, "clamped to 4x");
        assert_eq!(raster_scale_bucket(0.0001), -6, "clamped to 1/64");
        assert_eq!(raster_scale_bucket(f32::NAN), 0);
        assert_eq!(raster_bucket_scale(-2), 0.25);
        // 1920 * 4 = 7680 fits; a 5000px-wide board at 4x would not.
        assert_eq!(fit_bucket(2, [1920, 1080]), 2);
        assert_eq!(fit_bucket(2, [5000, 1000]), 1);
        assert_eq!(percent_encode_segment("a b+ж.svg"), "a%20b%2B%D0%B6.svg");
    }

    /// The CSS-px picture must be 1:1 with a direct device paint at scale 1.
    #[test]
    fn picture_is_one_to_one_css_pixels() {
        let mut doc = deck_doc("01-cover.html", 1.0);
        let mut cache = ArtboardCache::new();
        let picture = cache.paint_to_picture(&mut doc).unwrap();
        assert_eq!(picture.cull_rect(), SkRect::from_wh(1920.0, 1080.0));
        assert!(picture.approximate_op_count() > 20, "real display list");

        let via_picture =
            pixels(&rasterize_picture(&picture, [1920, 1080], 1.0, Color::WHITE).unwrap());

        let mut surface = raster_surface(1920, 1080).unwrap();
        surface.canvas().clear(Color::WHITE);
        cache.paint_doc_into_canvas(surface.canvas(), &mut doc, 1.0);
        let direct = pixels(&surface.image_snapshot());
        let diff = mean_abs_diff(&via_picture.0, &direct.0);
        assert!(diff < 0.05, "picture vs direct paint differ by {diff}");

        // Cover slide: dark gradient top-left, white headline text, blue accents.
        let corner = px(&direct, 4, 4);
        assert!(
            corner[0] < 40 && corner[1] < 40 && corner[2] < 50,
            "{corner:?}"
        );
        let has_white = direct
            .0
            .chunks(4)
            .any(|p| p[0] > 245 && p[1] > 245 && p[2] > 245);
        let has_blue = direct.0.chunks(4).any(|p| p[2] > 200 && p[0] < 80);
        assert!(has_white && has_blue);
    }

    /// A doc laid out at HiDPI scale 2 still yields a CSS-px picture that matches the 1x one
    /// (text is shaped at 2x, so it is recorded at 2x and wrapped).
    #[test]
    fn hidpi_documents_normalise_to_css_pixels() {
        let mut cache = ArtboardCache::new();
        let mut doc1 = deck_doc("02-overview.html", 1.0);
        let mut doc2 = deck_doc("02-overview.html", 2.0);
        let p1 = cache.paint_to_picture(&mut doc1).unwrap();
        let p2 = cache.paint_to_picture(&mut doc2).unwrap();
        assert_eq!(p2.cull_rect(), SkRect::from_wh(1920.0, 1080.0));

        let r1 = pixels(&rasterize_picture(&p1, [1920, 1080], 0.5, Color::WHITE).unwrap());
        let r2 = pixels(&rasterize_picture(&p2, [1920, 1080], 0.5, Color::WHITE).unwrap());
        assert_eq!((r1.1, r1.2), (960, 540));
        let diff = mean_abs_diff(&r1.0, &r2.0);
        assert!(diff < 2.0, "1x vs 2x layouts differ by {diff}");

        // Drawing the same picture at 2x zoom gives a 2x-sized, still-detailed raster.
        let big = rasterize_picture(&p1, [1920, 1080], 2.0, Color::WHITE).unwrap();
        assert_eq!((big.width(), big.height()), (3840, 2160));
    }

    /// `SkiaScenePainter` uses absolute `setMatrix`; drawing under a camera transform must keep
    /// that transform instead of painting at 1x in the corner.
    #[test]
    fn paint_into_transformed_canvas_keeps_camera_matrix() {
        let mut doc = deck_doc("01-cover.html", 1.0);
        let mut cache = ArtboardCache::new();
        let mut surface = raster_surface(1000, 600).unwrap();
        let canvas = surface.canvas();
        canvas.clear(Color::from_rgb(255, 0, 255));
        canvas.translate((20.0, 30.0));
        canvas.scale((0.5, 0.5));
        cache.paint_doc_into_canvas(canvas, &mut doc, 1.0);
        let shot = pixels(&surface.image_snapshot());
        let magenta = |p: [u8; 4]| p[0] > 240 && p[1] < 15 && p[2] > 240;
        assert!(magenta(px(&shot, 10, 10)), "outside the artboard origin");
        assert!(!magenta(px(&shot, 25, 35)), "artboard starts at (20,30)");
        assert!(!magenta(px(&shot, 975, 565)), "artboard spans 960x540");
        assert!(magenta(px(&shot, 985, 575)), "artboard ends at (980,570)");
        // Painting at 0.25 with no pre-transform also scales instead of clipping.
        let mut surface = raster_surface(480, 270).unwrap();
        surface.canvas().clear(Color::from_rgb(255, 0, 255));
        cache.paint_doc_into_canvas(surface.canvas(), &mut doc, 0.25);
        let small = pixels(&surface.image_snapshot());
        assert!(!magenta(px(&small, 470, 260)));
    }

    #[test]
    fn display_list_cache_hits_and_invalidation() {
        let mut cache = ArtboardCache::new();
        assert!(cache.is_empty());
        let mut doc = deck_doc("03-agents.html", 1.0);

        let started = Instant::now();
        let first = cache.get_or_render("3A", &mut doc).unwrap();
        let record_time = started.elapsed();

        let started = Instant::now();
        let mut again = first.clone();
        for _ in 0..1000 {
            again = cache.get_or_render("3A", &mut doc).unwrap();
        }
        let hit_time = started.elapsed() / 1000;
        assert_eq!(again.unique_id(), first.unique_id(), "served from cache");
        assert!(hit_time.as_micros() < 50, "hit took {hit_time:?}");
        eprintln!("record {record_time:?}, cache hit {hit_time:?}");
        assert_eq!(cache.len(), 1);
        assert!(cache.is_fresh("3A", &doc));
        assert_eq!(cache.stats().picture_hits, 1000);
        assert_eq!(cache.stats().picture_misses, 1);

        // Another key, same doc: separate entry.
        cache
            .get_or_render("deck/03-agents.html", &mut doc)
            .unwrap();
        assert_eq!(cache.len(), 2);

        // A source edit changes the revision → re-recorded.
        let edited = doc.html.replace("</body>", "<p>edited</p></body>");
        doc.reload_html(edited).unwrap();
        assert!(!cache.is_fresh("3A", &doc));
        let rerecorded = cache.get_or_render("3A", &mut doc).unwrap();
        assert_ne!(rerecorded.unique_id(), first.unique_id());

        // Viewport changes re-record too.
        doc.set_viewport([1280, 720], 1.0);
        let resized = cache.get_or_render("3A", &mut doc).unwrap();
        assert_eq!(resized.cull_rect(), SkRect::from_wh(1280.0, 720.0));

        cache.invalidate("3A");
        assert_eq!(cache.len(), 1);
        assert!(!cache.is_fresh("3A", &doc));
        cache.invalidate_all();
        assert!(cache.is_empty());
    }

    #[test]
    fn raster_thumbnails_are_bucketed_mipmapped_and_cached() {
        let mut cache = ArtboardCache::new();
        let mut doc = deck_doc("04-features.html", 1.0);

        let thumb = cache.get_or_raster("4A", &mut doc, 0.3).unwrap();
        assert_eq!(
            (thumb.width(), thumb.height()),
            (960, 540),
            "0.3 → 0.5 bucket"
        );
        assert!(thumb.has_mipmaps());
        let started = Instant::now();
        let again = cache.get_or_raster("4A", &mut doc, 0.45).unwrap();
        let hit = started.elapsed();
        assert_eq!(again.unique_id(), thumb.unique_id(), "same bucket reused");
        assert!(hit.as_millis() < 5, "raster hit took {hit:?}");

        let tiny = cache.get_or_raster("4A", &mut doc, 0.05).unwrap();
        assert_eq!((tiny.width(), tiny.height()), (120, 68));
        let full = cache.get_or_raster("4A", &mut doc, 1.0).unwrap();
        assert_eq!((full.width(), full.height()), (1920, 1080));
        // A fourth bucket evicts the least recently used one (the 0.5 bucket was used before
        // the 1/16 and 1x ones).
        cache.get_or_raster("4A", &mut doc, 2.0).unwrap();
        let reraster = cache.get_or_raster("4A", &mut doc, 0.5).unwrap();
        assert_ne!(reraster.unique_id(), thumb.unique_id());
        assert_eq!(cache.stats().raster_hits, 1);

        // Thumbnail has real content (not blank).
        let buf = pixels(&thumb);
        let mut seen = std::collections::HashSet::new();
        for p in buf.0.chunks(4) {
            seen.insert([p[0] >> 3, p[1] >> 3, p[2] >> 3]);
        }
        assert!(seen.len() > 50, "only {} distinct colours", seen.len());

        // A revision change drops stale rasters along with the picture.
        let edited = doc.html.replace("</body>", "<p>v2</p></body>");
        doc.reload_html(edited).unwrap();
        let fresh = cache.get_or_raster("4A", &mut doc, 0.3).unwrap();
        assert_ne!(fresh.unique_id(), thumb.unique_id());
    }

    #[test]
    fn image_assets_decode_and_cache() {
        let dir = std::env::temp_dir().join(format!("canvas-render-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png_path = dir.join("swatch.png");
        let mut img = image::RgbaImage::new(40, 20);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 20 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 128])
            };
        }
        img.save(&png_path).unwrap();

        let webp_path = dir.join("photo.webp");
        image::RgbaImage::from_pixel(8, 6, image::Rgba([0, 200, 0, 255]))
            .save(&webp_path)
            .unwrap();

        let svg_path = dir.join("logo mark.svg");
        std::fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32" viewBox="0 0 64 32">
                <rect width="32" height="32" fill="#2563eb"/>
                <circle cx="48" cy="16" r="12" fill="#f2c200"/>
            </svg>"##,
        )
        .unwrap();

        let mut cache = ArtboardCache::new();
        let png = cache.load_image_cached(&png_path).unwrap();
        assert_eq!((png.width(), png.height()), (40, 20));
        let buf = pixels(&png);
        assert_eq!(px(&buf, 5, 5), [255, 0, 0, 255]);
        let blue = px(&buf, 30, 5);
        assert!(blue[2] > 250 && blue[3].abs_diff(128) <= 1, "{blue:?}");

        let again = cache.load_image_cached(&png_path).unwrap();
        assert_eq!(again.unique_id(), png.unique_id());
        assert_eq!(cache.stats().image_hits, 1);

        let webp = cache.load_image_cached(&webp_path).unwrap();
        assert_eq!((webp.width(), webp.height()), (8, 6));
        assert_eq!(px(&pixels(&webp), 4, 3)[1], 200);

        let svg = cache.load_image_cached(&svg_path).unwrap();
        assert_eq!(
            (svg.width(), svg.height()),
            (2048, 1024),
            "SVG rasterised crisp"
        );
        let buf = pixels(&svg);
        let left = px(&buf, 512, 512);
        let right = px(&buf, 1536, 512);
        let outside = px(&buf, 1100, 40);
        assert!(left[2] > 200 && left[0] < 80 && left[3] == 255, "{left:?}");
        assert!(
            right[0] > 220 && right[1] > 170 && right[2] < 40,
            "{right:?}"
        );
        assert_eq!(outside[3], 0, "transparent outside the circle");

        // Rewriting a file invalidates its cached decode.
        std::thread::sleep(std::time::Duration::from_millis(20));
        image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 0, 255]))
            .save(&png_path)
            .unwrap();
        let reloaded = cache.load_image_cached(&png_path).unwrap();
        assert_eq!((reloaded.width(), reloaded.height()), (10, 10));

        assert!(matches!(
            cache.load_image_cached(&dir.join("missing.png")),
            Err(RenderError::Io { .. })
        ));
        std::fs::write(dir.join("junk.png"), b"not an image").unwrap();
        assert!(matches!(
            cache.load_image_cached(&dir.join("junk.png")),
            Err(RenderError::Decode { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raster_cache_enforces_global_lru_byte_budget() {
        // 1920x1080 at scale 0.25 = 480x270; mipmapped ≈ 480 * 270 * 4 * 4 / 3 = 691,200 bytes.
        // A 2 MiB budget fits 3 such rasters (2,073,600 B <= 2,097,152 B) and must evict the
        // globally oldest raster when a 4th arrives.
        let budget = 2 * 1024 * 1024;
        let mut cache = ArtboardCache::with_limits(DEFAULT_MAX_PICTURES, budget);
        assert_eq!(cache.raster_bytes(), 0);

        let mut doc_a = deck_doc("01-cover.html", 1.0);
        let mut doc_b = deck_doc("02-overview.html", 1.0);
        let mut doc_c = deck_doc("03-agents.html", 1.0);
        let mut doc_d = deck_doc("04-features.html", 1.0);

        let img_a = cache.get_or_raster("A", &mut doc_a, 0.25).unwrap();
        let img_b = cache.get_or_raster("B", &mut doc_b, 0.25).unwrap();
        let img_c = cache.get_or_raster("C", &mut doc_c, 0.25).unwrap();
        let one_raster = raster_image_bytes(&img_a);
        assert_eq!(cache.raster_bytes(), one_raster * 3);
        assert!(cache.raster_bytes() <= budget);

        // Touch A so B becomes the globally least recently used raster.
        let hit_a = cache.get_or_raster("A", &mut doc_a, 0.25).unwrap();
        assert_eq!(hit_a.unique_id(), img_a.unique_id());

        // Inserting D pushes total over 2 MiB → B must be evicted, while A, C, D stay cached.
        let img_d = cache.get_or_raster("D", &mut doc_d, 0.25).unwrap();
        assert!(cache.raster_bytes() <= budget);
        assert_eq!(cache.raster_bytes(), one_raster * 3);
        let actual_sum: usize = cache
            .entries
            .values()
            .flat_map(|e| e.rasters.iter())
            .map(|r| r.bytes)
            .sum();
        assert_eq!(cache.raster_bytes(), actual_sum);

        assert_eq!(
            cache
                .get_or_raster("A", &mut doc_a, 0.25)
                .unwrap()
                .unique_id(),
            img_a.unique_id(),
            "A was recently touched and must remain cached"
        );
        assert_eq!(
            cache
                .get_or_raster("C", &mut doc_c, 0.25)
                .unwrap()
                .unique_id(),
            img_c.unique_id()
        );
        assert_eq!(
            cache
                .get_or_raster("D", &mut doc_d, 0.25)
                .unwrap()
                .unique_id(),
            img_d.unique_id()
        );
        // B was evicted so fetching it produces a fresh image (and evicts A/oldest next).
        let refetched_b = cache.get_or_raster("B", &mut doc_b, 0.25).unwrap();
        assert_ne!(refetched_b.unique_id(), img_b.unique_id());
        assert!(cache.raster_bytes() <= budget);

        // A single raster larger than the entire budget evicts all other rasters but keeps itself.
        let huge = cache.get_or_raster("D", &mut doc_d, 1.0).unwrap();
        let huge_bytes = raster_image_bytes(&huge);
        assert!(huge_bytes > budget);
        assert_eq!(cache.raster_bytes(), huge_bytes);

        // Replacing an artboard via revision change subtracts its cached raster bytes.
        let edited = doc_d.html.replace("</body>", "<p>v2</p></body>");
        doc_d.reload_html(edited).unwrap();
        cache.get_or_render("D", &mut doc_d).unwrap();
        assert_eq!(cache.raster_bytes(), 0);

        // Invalidate single key and invalidate_all both bring raster_bytes back to 0.
        cache.get_or_raster("A", &mut doc_a, 0.25).unwrap();
        cache.get_or_raster("B", &mut doc_b, 0.25).unwrap();
        assert_eq!(cache.raster_bytes(), one_raster * 2);
        cache.invalidate("A");
        assert_eq!(cache.raster_bytes(), one_raster);
        cache.invalidate_all();
        assert_eq!(cache.raster_bytes(), 0);
        assert!(cache.is_empty());
    }
}
