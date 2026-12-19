//! Sharp artboard textures sized to the screen.
//!
//! Every artboard keeps one small thumbnail ([`THUMBNAIL_SCALE`]). An artboard drawn larger
//! than its thumbnail gets a GPU texture at the smallest of [`TEXTURE_EDGES`] that is still
//! sharp at its current size, and [`ArtboardTextures`] keeps those under a byte budget. So
//! the sharp pixels in memory follow what is on screen, not how many artboards the board has.
//!
//! Nothing here rasterises on the thread that draws frames. [`ArtboardTextures::frame`] and
//! [`ArtboardDetails::frame`] say what is missing, a [`RasterPool`] paints it on worker
//! threads, and the finished image is handed back with `finish`. Until then the artboard is
//! drawn from the best image it has.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use skia_safe::{Image, Picture, Rect as SkRect};

/// Device pixels per CSS pixel of the thumbnail every artboard keeps.
pub const THUMBNAIL_SCALE: f32 = 0.25;

/// Longest-edge sizes a sharp texture is built at, smallest first.
pub const TEXTURE_EDGES: [u32; 3] = [512, 1024, 2048];

/// Default budget for [`ArtboardTextures`], in bytes of texture memory.
pub const DEFAULT_TEXTURE_BYTES: usize = 256 * 1024 * 1024;

/// An image this fraction of the drawn width or wider is blitted as is; a narrower one is
/// too soft. [`crate::scene`] draws by the same rule.
pub const SHARP_ENOUGH: f32 = 0.92;

/// Textures being painted at once. Kept small so a fast zoom does not queue work for sizes
/// it has already left behind.
const MAX_PENDING_TEXTURES: usize = 4;

/// Finished images uploaded to the GPU in one frame; the rest wait for the next one.
pub const MAX_UPLOADS_PER_FRAME: usize = 2;

/// Longest edge of an [`ArtboardDetail`], in pixels.
const MAX_DETAIL_EDGE: f32 = 4096.0;

/// Pixel size of the texture of a `viewport`-sized artboard at `edge` px on its longest side.
/// Never larger than the artboard itself (1:1 CSS px).
pub fn texture_size(viewport: [u32; 2], edge: u32) -> (i32, i32) {
    let [vw, vh] = viewport;
    let longest = vw.max(vh).max(1);
    let scale = (edge as f32 / longest as f32).min(1.0);
    (
        ((vw as f32) * scale).round().max(1.0) as i32,
        ((vh as f32) * scale).round().max(1.0) as i32,
    )
}

/// Bytes of a mipmapped RGBA texture of [`texture_size`].
fn texture_bytes(viewport: [u32; 2], edge: u32) -> usize {
    let (w, h) = texture_size(viewport, edge);
    (w as usize) * (h as usize) * 4 * 4 / 3
}

/// The texture edge an artboard drawn `device_w` px wide needs, or `None` when its
/// `thumbnail_w` px wide thumbnail is already sharp enough.
pub fn texture_edge_for(
    device_w: f32,
    viewport: [u32; 2],
    thumbnail_w: Option<i32>,
) -> Option<u32> {
    let needed = device_w * SHARP_ENOUGH;
    if thumbnail_w.is_some_and(|w| w as f32 >= needed) {
        return None;
    }
    let largest = TEXTURE_EDGES[TEXTURE_EDGES.len() - 1];
    Some(
        TEXTURE_EDGES
            .into_iter()
            .find(|&edge| texture_size(viewport, edge).0 as f32 >= needed)
            .unwrap_or(largest),
    )
}

/// One artboard as [`ArtboardTextures::frame`] sees it this frame.
pub struct TextureRequest<'a> {
    pub id: &'a str,
    pub picture: &'a Picture,
    pub viewport: [u32; 2],
    /// The edge from [`texture_edge_for`] when the artboard is on screen and drawn larger
    /// than its thumbnail; `None` when it needs no texture this frame.
    pub edge: Option<u32>,
}

struct Texture {
    picture_id: u32,
    image: Image,
    edge: u32,
    bytes: usize,
    /// Last frame an artboard needed this texture.
    last_used: u64,
    /// The edge that frame asked for; a larger texture than this can be given up.
    wanted_edge: u32,
    /// Last frame its artboard still existed with this picture.
    seen: u64,
}

struct PendingTexture {
    picture_id: u32,
    edge: u32,
    bytes: usize,
}

/// Sharp textures for the artboards drawn larger than their thumbnail.
///
/// Textures stay within a byte budget. One that is the right size for an artboard on screen
/// this frame is never evicted to make room for another: evicting it would repaint it on the
/// next frame, every frame, for as long as more is in view than the budget holds.
pub struct ArtboardTextures {
    entries: HashMap<String, Texture>,
    pending: HashMap<String, PendingTexture>,
    frame: u64,
    bytes: usize,
    /// Bytes of the textures being painted.
    reserved: usize,
    max_bytes: usize,
}

impl Default for ArtboardTextures {
    fn default() -> Self {
        Self::with_budget(DEFAULT_TEXTURE_BYTES)
    }
}

impl ArtboardTextures {
    pub fn with_budget(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            pending: HashMap::new(),
            frame: 0,
            bytes: 0,
            reserved: 0,
            max_bytes,
        }
    }

    /// Number of resident textures.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes of texture memory held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Hands this frame's resident textures to `images` and returns the textures to paint
    /// now, as `(index into requests, edge)`. Each must be answered with
    /// [`ArtboardTextures::finish`]; until then it is not asked for again.
    pub fn frame(
        &mut self,
        requests: &[TextureRequest<'_>],
        images: &mut HashMap<String, Image>,
    ) -> Vec<(usize, u32)> {
        self.frame += 1;
        let frame = self.frame;
        let mut absent = Vec::new();
        let mut too_coarse = Vec::new();
        for (index, request) in requests.iter().enumerate() {
            let picture_id = request.picture.unique_id();
            match self.entries.get_mut(request.id) {
                Some(entry) if entry.picture_id == picture_id => {
                    entry.seen = frame;
                    if let Some(edge) = request.edge {
                        entry.last_used = frame;
                        entry.wanted_edge = edge;
                        if entry.edge < edge {
                            too_coarse.push((index, edge));
                        }
                    }
                    // Still the sharpest image of this artboard there is.
                    images.insert(request.id.to_string(), entry.image.clone());
                }
                // No texture, or one of a picture that has since been re-recorded.
                _ => {
                    if let Some(edge) = request.edge {
                        absent.push((index, edge));
                    }
                }
            }
        }
        // Drops textures of removed artboards and of re-recorded pictures.
        let mut bytes = self.bytes;
        self.entries.retain(|_, entry| {
            let keep = entry.seen == frame;
            if !keep {
                bytes -= entry.bytes;
            }
            keep
        });
        self.bytes = bytes;

        let mut jobs = Vec::new();
        // Artboards showing only a thumbnail come before ones that already have a texture.
        for (index, edge) in absent.into_iter().chain(too_coarse) {
            let request = &requests[index];
            let picture_id = request.picture.unique_id();
            if let Some(pending) = self.pending.get(request.id)
                && pending.picture_id == picture_id
                && pending.edge >= edge
            {
                continue;
            }
            if self.pending.len() >= MAX_PENDING_TEXTURES && !self.pending.contains_key(request.id)
            {
                break;
            }
            let bytes = texture_bytes(request.viewport, edge);
            if !self.make_room(bytes, request.id, frame) {
                // Everything resident is in use at the right size; the thumbnail, or the
                // coarser texture, serves this artboard.
                continue;
            }
            // A job already running for an older picture or a smaller edge is superseded:
            // its result no longer matches and is dropped by `finish`.
            if let Some(old) = self.pending.insert(
                request.id.to_string(),
                PendingTexture {
                    picture_id,
                    edge,
                    bytes,
                },
            ) {
                self.reserved -= old.bytes;
            }
            self.reserved += bytes;
            jobs.push((index, edge));
        }
        jobs
    }

    /// Takes the texture painted for a job [`ArtboardTextures::frame`] returned (`None` when
    /// painting failed). Returns whether it was kept: a result for a picture or an edge that
    /// has since been superseded is dropped.
    pub fn finish(&mut self, id: &str, picture_id: u32, edge: u32, image: Option<Image>) -> bool {
        match self.pending.get(id) {
            Some(pending) if pending.picture_id == picture_id && pending.edge == edge => {}
            _ => return false,
        }
        let Some(pending) = self.pending.remove(id) else {
            return false;
        };
        self.reserved -= pending.bytes;
        let Some(image) = image else {
            return false;
        };
        let previous = self.entries.insert(
            id.to_string(),
            Texture {
                picture_id,
                image,
                edge,
                bytes: pending.bytes,
                last_used: self.frame,
                wanted_edge: edge,
                seen: self.frame,
            },
        );
        self.bytes = self.bytes - previous.map_or(0, |entry| entry.bytes) + pending.bytes;
        true
    }

    /// Evicts until `extra` more bytes fit: textures no artboard needed this frame first,
    /// oldest first, then ones larger than their artboard needs. Returns whether it fits.
    fn make_room(&mut self, extra: usize, keep: &str, frame: u64) -> bool {
        while self.bytes + self.reserved + extra > self.max_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(id, entry)| {
                    id.as_str() != keep
                        && (entry.last_used < frame || entry.edge > entry.wanted_edge)
                })
                .min_by_key(|(id, entry)| (entry.last_used, id.as_str()))
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else {
                return false;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.bytes -= entry.bytes;
            }
        }
        true
    }
}

/// A sharper image of the part of an artboard that is on screen, drawn over its texture when
/// the artboard is zoomed in past the largest texture.
#[derive(Clone)]
pub struct ArtboardDetail {
    pub image: Image,
    /// The part of the artboard the image shows, in the artboard's CSS pixels.
    pub source: SkRect,
    /// Image pixels per CSS pixel.
    pub scale: f32,
    picture_id: u32,
}

/// What an artboard needs from [`ArtboardDetails::frame`] this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DetailNeed {
    /// Its texture is sharp enough: any detail image is dropped.
    None,
    /// The camera is moving: a detail image it has stays, no new one is painted.
    Keep,
    /// At rest: it needs `source` (CSS pixels) at `scale` image pixels per CSS pixel.
    Sharp { source: SkRect, scale: f32 },
}

/// One on-screen artboard as [`ArtboardDetails::frame`] sees it this frame.
pub struct DetailRequest<'a> {
    pub id: &'a str,
    pub picture: &'a Picture,
    pub need: DetailNeed,
}

/// A detail image to paint, from [`ArtboardDetails::frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailJob {
    /// Index into the requests.
    pub index: usize,
    pub source: SkRect,
    pub size: (i32, i32),
    /// Identifies the job to [`ArtboardDetails::finish`].
    pub ticket: u64,
}

struct PendingDetail {
    picture_id: u32,
    ticket: u64,
    source: SkRect,
    scale: f32,
}

/// Detail images of the artboards zoomed in past their largest texture: at most one each,
/// covering what was on screen when the camera last came to rest.
#[derive(Default)]
pub struct ArtboardDetails {
    entries: HashMap<String, ArtboardDetail>,
    pending: HashMap<String, PendingDetail>,
    tickets: u64,
}

impl ArtboardDetails {
    /// The detail images to draw, keyed by card id.
    pub fn images(&self) -> &HashMap<String, ArtboardDetail> {
        &self.entries
    }

    /// Drops the detail images of artboards that are not in `requests` (off screen, removed)
    /// or no longer need one, and returns the ones to paint now. Each must be answered with
    /// [`ArtboardDetails::finish`].
    pub fn frame(&mut self, requests: &[DetailRequest<'_>]) -> Vec<DetailJob> {
        let needs: HashMap<&str, (u32, DetailNeed)> = requests
            .iter()
            .map(|request| (request.id, (request.picture.unique_id(), request.need)))
            .collect();
        let wanted = |id: &str, picture_id: u32| {
            needs
                .get(id)
                .is_some_and(|&(current, need)| current == picture_id && need != DetailNeed::None)
        };
        self.entries
            .retain(|id, entry| wanted(id, entry.picture_id));
        self.pending
            .retain(|id, pending| wanted(id, pending.picture_id));

        let mut jobs = Vec::new();
        for (index, request) in requests.iter().enumerate() {
            let DetailNeed::Sharp { source, scale } = request.need else {
                continue;
            };
            if source.is_empty() || !(scale.is_finite() && scale > 0.0) {
                continue;
            }
            let covers = |have: SkRect, have_scale: f32| {
                have_scale >= scale * SHARP_ENOUGH
                    && have.left <= source.left + 0.5
                    && have.top <= source.top + 0.5
                    && have.right >= source.right - 0.5
                    && have.bottom >= source.bottom - 0.5
            };
            if self
                .entries
                .get(request.id)
                .is_some_and(|entry| covers(entry.source, entry.scale))
                || self
                    .pending
                    .get(request.id)
                    .is_some_and(|pending| covers(pending.source, pending.scale))
            {
                continue;
            }
            // Never larger than a screenful of pixels at the worst.
            let scale = scale.min(MAX_DETAIL_EDGE / source.width().max(source.height()));
            let size = (
                (source.width() * scale).round().max(1.0) as i32,
                (source.height() * scale).round().max(1.0) as i32,
            );
            self.tickets += 1;
            self.pending.insert(
                request.id.to_string(),
                PendingDetail {
                    picture_id: request.picture.unique_id(),
                    ticket: self.tickets,
                    source,
                    scale,
                },
            );
            jobs.push(DetailJob {
                index,
                source,
                size,
                ticket: self.tickets,
            });
        }
        jobs
    }

    /// Takes the image painted for a [`DetailJob`]. Returns whether it was kept: a result the
    /// camera has since moved away from is dropped.
    pub fn finish(&mut self, id: &str, ticket: u64, image: Option<Image>) -> bool {
        if self.pending.get(id).is_none_or(|p| p.ticket != ticket) {
            return false;
        }
        let Some(pending) = self.pending.remove(id) else {
            return false;
        };
        let Some(image) = image else {
            return false;
        };
        self.entries.insert(
            id.to_string(),
            ArtboardDetail {
                image,
                source: pending.source,
                scale: pending.scale,
                picture_id: pending.picture_id,
            },
        );
        true
    }
}

/// What a [`RasterJob`] is for, handed back with its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasterKind {
    /// A whole-artboard texture at this edge, for [`ArtboardTextures::finish`].
    Texture(u32),
    /// A detail image with this ticket, for [`ArtboardDetails::finish`].
    Detail(u64),
}

/// A part of an artboard to paint on a worker thread.
pub struct RasterJob {
    pub id: String,
    pub picture: Picture,
    /// The part of the artboard to paint, in its CSS pixels.
    pub source: SkRect,
    /// Pixel size of the image `source` is painted into.
    pub size: (i32, i32),
    pub kind: RasterKind,
}

/// A finished [`RasterJob`]. `image` is a CPU raster, or `None` when painting failed.
pub struct RasterDone {
    pub id: String,
    pub picture_id: u32,
    pub kind: RasterKind,
    pub image: Option<Image>,
}

/// Paints `source` of a CSS-pixel `picture` into a `size` px image on [`ARTBOARD_BACKDROP`].
///
/// [`ARTBOARD_BACKDROP`]: crate::artboard::ARTBOARD_BACKDROP
pub fn rasterize_region(picture: &Picture, source: SkRect, size: (i32, i32)) -> Option<Image> {
    let (w, h) = size;
    if w <= 0 || h <= 0 || source.is_empty() {
        return None;
    }
    let mut surface = crate::artboard::raster_surface(w, h).ok()?;
    let canvas = surface.canvas();
    canvas.clear(crate::artboard::ARTBOARD_BACKDROP);
    canvas.scale((w as f32 / source.width(), h as f32 / source.height()));
    canvas.translate((-source.left, -source.top));
    canvas.draw_picture(picture, None, None);
    Some(surface.image_snapshot())
}

/// Worker threads that paint [`RasterJob`]s, so the thread that draws frames never does.
pub struct RasterPool {
    jobs: Sender<RasterJob>,
    done: Receiver<RasterDone>,
    ready: Arc<AtomicUsize>,
}

impl RasterPool {
    /// Starts `threads` workers. `notify` is called from a worker each time a result is
    /// ready, to wake the thread that will collect it.
    pub fn new(threads: usize, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let (jobs, job_rx) = mpsc::channel::<RasterJob>();
        let (done_tx, done) = mpsc::channel();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let ready = Arc::new(AtomicUsize::new(0));
        let notify = Arc::new(notify);
        for index in 0..threads.max(1) {
            let (job_rx, done_tx) = (Arc::clone(&job_rx), done_tx.clone());
            let (ready, notify) = (Arc::clone(&ready), Arc::clone(&notify));
            let worker = move || {
                loop {
                    // The lock is held only while waiting for a job, not while painting it.
                    let job = match job_rx.lock() {
                        Ok(rx) => rx.recv(),
                        Err(_) => return,
                    };
                    let Ok(job) = job else {
                        return;
                    };
                    let done = RasterDone {
                        picture_id: job.picture.unique_id(),
                        image: rasterize_region(&job.picture, job.source, job.size),
                        id: job.id,
                        kind: job.kind,
                    };
                    ready.fetch_add(1, Ordering::SeqCst);
                    if done_tx.send(done).is_err() {
                        return;
                    }
                    notify();
                }
            };
            if let Err(error) = std::thread::Builder::new()
                .name(format!("canvas-raster-{index}"))
                .spawn(worker)
            {
                tracing::warn!(%error, "cannot start a raster worker");
            }
        }
        Self { jobs, done, ready }
    }

    /// A pool sized for this machine: half its cores, at most four, leaving the rest to the
    /// thread that draws.
    pub fn for_this_machine(notify: impl Fn() + Send + Sync + 'static) -> Self {
        let cores = std::thread::available_parallelism().map_or(2, usize::from);
        Self::new((cores / 2).clamp(1, 4), notify)
    }

    /// Queues `job`. Its result arrives through [`RasterPool::try_recv`].
    pub fn submit(&self, job: RasterJob) {
        if self.jobs.send(job).is_err() {
            tracing::warn!("raster workers are gone");
        }
    }

    /// Whether finished jobs are waiting to be collected.
    pub fn has_results(&self) -> bool {
        self.ready.load(Ordering::SeqCst) > 0
    }

    /// The next finished job, if any.
    pub fn try_recv(&self) -> Option<RasterDone> {
        let done = self.done.try_recv().ok()?;
        self.ready.fetch_sub(1, Ordering::SeqCst);
        Some(done)
    }
}

/// Copies a painted image into a GPU texture, so drawing it is one quad with no upload.
/// The texture is not counted against Skia's resource budget: [`ArtboardTextures`] caps
/// these itself, and counted there they would crowd out Skia's own cached textures.
/// Returns `image` itself when the upload fails.
#[cfg(target_os = "macos")]
pub fn upload_texture(
    context: &mut skia_safe::gpu::DirectContext,
    image: Image,
    mipmapped: bool,
) -> Image {
    let mipmapped = if mipmapped {
        skia_safe::gpu::Mipmapped::Yes
    } else {
        skia_safe::gpu::Mipmapped::No
    };
    skia_safe::gpu::images::texture_from_image(
        context,
        &image,
        mipmapped,
        skia_safe::gpu::Budgeted::No,
    )
    .unwrap_or(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWPORT: [u32; 2] = [1920, 1080];

    fn tiny_picture() -> Picture {
        let mut recorder = skia_safe::PictureRecorder::new();
        let canvas = recorder.begin_recording(SkRect::from_wh(8.0, 8.0), false);
        canvas.clear(skia_safe::Color::RED);
        recorder.finish_recording_as_picture(None).expect("picture")
    }

    fn tiny_image() -> Image {
        let mut surface = skia_safe::surfaces::raster_n32_premul((2, 2)).expect("surface");
        surface.image_snapshot()
    }

    fn pictures(n: usize) -> Vec<(String, Picture)> {
        (0..n)
            .map(|i| (format!("card-{i:03}"), tiny_picture()))
            .collect()
    }

    struct Frame {
        /// The edge of every texture painted for this frame.
        built: Vec<u32>,
        images: HashMap<String, Image>,
    }

    fn requests<'a>(
        pictures: &'a [(String, Picture)],
        edge: &dyn Fn(usize) -> Option<u32>,
    ) -> Vec<TextureRequest<'a>> {
        pictures
            .iter()
            .enumerate()
            .map(|(i, (id, picture))| TextureRequest {
                id,
                picture,
                viewport: VIEWPORT,
                edge: edge(i),
            })
            .collect()
    }

    /// Runs one frame over `pictures`, asking for the edge `edge(i)` gives each, and paints
    /// what it asks for before the next frame.
    fn run(
        cache: &mut ArtboardTextures,
        pictures: &[(String, Picture)],
        edge: &dyn Fn(usize) -> Option<u32>,
    ) -> Frame {
        let requests = requests(pictures, edge);
        let mut images = HashMap::new();
        let jobs = cache.frame(&requests, &mut images);
        let mut built = Vec::new();
        for (index, edge) in jobs {
            let request = &requests[index];
            assert!(cache.finish(
                request.id,
                request.picture.unique_id(),
                edge,
                Some(tiny_image())
            ));
            built.push(edge);
        }
        Frame { built, images }
    }

    /// Runs frames until one asks for nothing, and returns every edge painted.
    fn settle(
        cache: &mut ArtboardTextures,
        pictures: &[(String, Picture)],
        edge: &dyn Fn(usize) -> Option<u32>,
    ) -> Vec<u32> {
        let mut built = Vec::new();
        for _ in 0..1000 {
            let frame = run(cache, pictures, edge);
            if frame.built.is_empty() {
                return built;
            }
            built.extend(frame.built);
        }
        panic!("textures never settled");
    }

    /// A budget that holds exactly `n` textures of `edge`.
    fn budget(n: usize, edge: u32) -> ArtboardTextures {
        ArtboardTextures::with_budget(n * texture_bytes(VIEWPORT, edge))
    }

    #[test]
    fn edge_is_the_smallest_that_is_sharp_at_the_drawn_width() {
        let thumb = Some((1920.0 * THUMBNAIL_SCALE) as i32);
        // Drawn no wider than the thumbnail: no texture.
        assert_eq!(texture_edge_for(300.0, VIEWPORT, thumb), None);
        assert_eq!(texture_edge_for(480.0, VIEWPORT, thumb), None);
        assert_eq!(texture_edge_for(540.0, VIEWPORT, thumb), Some(512));
        assert_eq!(texture_edge_for(900.0, VIEWPORT, thumb), Some(1024));
        assert_eq!(texture_edge_for(1500.0, VIEWPORT, thumb), Some(2048));
        // Past 1:1 the largest texture is the best there is.
        assert_eq!(texture_edge_for(6000.0, VIEWPORT, thumb), Some(2048));
        assert_eq!(texture_edge_for(300.0, VIEWPORT, None), Some(512));
        // A texture is never larger than the artboard.
        assert_eq!(texture_size(VIEWPORT, 2048), (1920, 1080));
        assert_eq!(texture_size(VIEWPORT, 512), (512, 288));
        assert_eq!(texture_size([400, 300], 512), (400, 300));
    }

    #[test]
    fn stops_painting_once_the_budget_is_full_of_textures_in_use() {
        let pics = pictures(40);
        let mut cache = budget(24, 2048);
        // Every artboard is in view and wants a texture, more than the budget holds.
        let built = settle(&mut cache, &pics, &|_| Some(2048));
        assert_eq!((built.len(), cache.len()), (24, 24));
        for _ in 0..50 {
            let frame = run(&mut cache, &pics, &|_| Some(2048));
            assert!(
                frame.built.is_empty(),
                "textures were repainted after the budget filled"
            );
        }
        assert_eq!(cache.bytes(), 24 * texture_bytes(VIEWPORT, 2048));
    }

    #[test]
    fn paints_a_few_at_a_time_and_does_not_ask_twice() {
        let pics = pictures(20);
        let mut cache = ArtboardTextures::default();
        let wanted = requests(&pics, &|_| Some(1024));
        let mut images = HashMap::new();
        let first = cache.frame(&wanted, &mut images);
        assert_eq!(first.len(), MAX_PENDING_TEXTURES);
        // While those are being painted, nothing more is asked for.
        assert!(cache.frame(&wanted, &mut images).is_empty());
        assert!(images.is_empty());
        // One comes back: it is shown, and one more is started.
        let (index, edge) = first[0];
        let done = &wanted[index];
        assert!(cache.finish(done.id, done.picture.unique_id(), edge, Some(tiny_image())));
        let next = cache.frame(&wanted, &mut images);
        assert_eq!(next.len(), 1);
        assert!(images.contains_key(done.id));
        // A result nobody is waiting for is dropped, and so is a failed one.
        assert!(!cache.finish(done.id, done.picture.unique_id(), edge, Some(tiny_image())));
        let (index, edge) = next[0];
        assert!(!cache.finish(
            wanted[index].id,
            wanted[index].picture.unique_id(),
            edge,
            None
        ));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn evicts_idle_textures_for_newly_wanted_ones() {
        let pics = pictures(16);
        let mut cache = budget(8, 1024);
        // Fill the budget with the first half, then look at the second half instead.
        settle(&mut cache, &pics, &|i| (i < 8).then_some(1024));
        assert_eq!(cache.len(), 8);
        settle(&mut cache, &pics, &|i| (i >= 8).then_some(1024));
        let frame = run(&mut cache, &pics, &|i| (i >= 8).then_some(1024));
        assert_eq!(cache.len(), 8);
        for (i, (id, _)) in pics.iter().enumerate() {
            assert_eq!(frame.images.contains_key(id), i >= 8, "{id}");
        }
    }

    #[test]
    fn paints_small_textures_for_many_small_artboards_and_sharpens_on_zoom() {
        let pics = pictures(60);
        let mut cache = ArtboardTextures::default();
        // Sixty artboards in view, each a little wider than its thumbnail.
        settle(&mut cache, &pics, &|_| Some(512));
        assert_eq!(cache.len(), 60);
        assert_eq!(cache.bytes(), 60 * texture_bytes(VIEWPORT, 512));

        // Zooming in on two of them replaces just those with sharper textures, and the
        // coarse ones keep being shown until then.
        let zoomed = |i: usize| (i < 2).then_some(2048);
        let frame = run(&mut cache, &pics, &zoomed);
        assert_eq!(frame.built, [2048, 2048]);
        assert_eq!(frame.images.len(), 60);
        assert!(run(&mut cache, &pics, &zoomed).built.is_empty());

        // Zooming back out keeps the sharper textures: they are already paid for.
        assert!(run(&mut cache, &pics, &|_| Some(512)).built.is_empty());
    }

    #[test]
    fn gives_up_oversized_textures_when_the_budget_is_short() {
        let pics = pictures(12);
        // Room for four large textures.
        let mut cache = budget(4, 2048);
        settle(&mut cache, &pics, &|i| (i < 4).then_some(2048));
        assert_eq!(cache.len(), 4);

        // Zoomed out, all twelve are in view and need only small textures. The large ones
        // are in use but larger than needed, so they make way and come back small.
        let built = settle(&mut cache, &pics, &|_| Some(512));
        assert_eq!(cache.len(), 12);
        assert!(built.iter().all(|&edge| edge == 512), "{built:?}");
        assert!(cache.bytes() <= 4 * texture_bytes(VIEWPORT, 2048));
    }

    #[test]
    fn follows_re_recorded_and_removed_pictures() {
        let mut pics = pictures(3);
        let mut cache = ArtboardTextures::default();
        settle(&mut cache, &pics, &|_| Some(2048));

        // A hot reload re-records one picture: only that texture is repainted.
        pics[1].1 = tiny_picture();
        assert_eq!(run(&mut cache, &pics, &|_| Some(2048)).built.len(), 1);

        // A reload while the texture is still being painted supersedes that job.
        let stale = pics[2].1.unique_id();
        pics[2].1 = tiny_picture();
        let wanted = requests(&pics, &|_| Some(2048));
        let mut images = HashMap::new();
        assert_eq!(cache.frame(&wanted, &mut images), [(2, 2048)]);
        drop(wanted);
        pics[2].1 = tiny_picture();
        let wanted = requests(&pics, &|_| Some(2048));
        assert_eq!(cache.frame(&wanted, &mut images), [(2, 2048)]);
        assert!(!cache.finish("card-002", stale, 2048, Some(tiny_image())));
        assert!(cache.finish("card-002", pics[2].1.unique_id(), 2048, Some(tiny_image())));
        drop(wanted);

        // A removed artboard gives its texture back.
        pics.remove(0);
        let frame = run(&mut cache, &pics, &|_| Some(2048));
        assert_eq!(
            (frame.built.len(), frame.images.len(), cache.len()),
            (0, 2, 2)
        );
        assert_eq!(cache.bytes(), 2 * texture_bytes(VIEWPORT, 2048));

        // An artboard that no longer needs one keeps using it while it is resident.
        let frame = run(&mut cache, &pics, &|_| None);
        assert_eq!((frame.built.len(), frame.images.len()), (0, 2));
    }

    #[test]
    fn details_follow_the_camera_at_rest() {
        let pics = pictures(2);
        let mut details = ArtboardDetails::default();
        let at = |need: DetailNeed| {
            vec![DetailRequest {
                id: &pics[0].0,
                picture: &pics[0].1,
                need,
            }]
        };
        let view = SkRect::from_xywh(100.0, 50.0, 400.0, 300.0);
        let sharp = DetailNeed::Sharp {
            source: view,
            scale: 4.0,
        };

        // At rest: one image of what is on screen, at the size it is drawn.
        let jobs = details.frame(&at(sharp));
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].source, jobs[0].size), (view, (1600, 1200)));
        // Not asked for again while it is being painted, nor once it is there.
        assert!(details.frame(&at(sharp)).is_empty());
        assert!(details.finish(&pics[0].0, jobs[0].ticket, Some(tiny_image())));
        assert!(details.frame(&at(sharp)).is_empty());
        assert_eq!(details.images()[&pics[0].0].source, view);

        // Moving: the image stays and nothing is painted.
        assert!(details.frame(&at(DetailNeed::Keep)).is_empty());
        assert_eq!(details.images().len(), 1);

        // Resting somewhere it does not cover, or closer in, paints a new one. A result for
        // the place the camera left is dropped.
        let moved = DetailNeed::Sharp {
            source: view.with_offset((300.0, 0.0)),
            scale: 4.0,
        };
        let first = details.frame(&at(moved));
        assert_eq!(first.len(), 1);
        let closer = DetailNeed::Sharp {
            source: SkRect::from_xywh(500.0, 100.0, 100.0, 75.0),
            scale: 16.0,
        };
        let second = details.frame(&at(closer));
        assert_eq!(second.len(), 1);
        assert!(!details.finish(&pics[0].0, first[0].ticket, Some(tiny_image())));
        assert!(details.finish(&pics[0].0, second[0].ticket, Some(tiny_image())));
        // Resting inside what it covers, no sharper than it is, needs nothing new.
        let inside = DetailNeed::Sharp {
            source: SkRect::from_xywh(520.0, 110.0, 50.0, 40.0),
            scale: 16.0,
        };
        assert!(details.frame(&at(inside)).is_empty());

        // A huge view is capped, not painted at a size no screen has.
        let huge = DetailNeed::Sharp {
            source: SkRect::from_wh(1920.0, 1080.0),
            scale: 8.0,
        };
        assert_eq!(details.frame(&at(huge))[0].size, (4096, 2304));

        // Zoomed back out, or off screen: the image is dropped.
        details.frame(&at(DetailNeed::None));
        assert!(details.images().is_empty());
        let jobs = details.frame(&at(sharp));
        assert!(details.finish(&pics[0].0, jobs[0].ticket, Some(tiny_image())));
        details.frame(&[]);
        assert!(details.images().is_empty());
    }

    #[test]
    fn pool_paints_regions_off_the_calling_thread() {
        let mut recorder = skia_safe::PictureRecorder::new();
        let canvas = recorder.begin_recording(SkRect::from_wh(100.0, 100.0), false);
        canvas.clear(skia_safe::Color::BLUE);
        let mut red = skia_safe::Paint::default();
        red.set_color(skia_safe::Color::RED);
        canvas.draw_rect(SkRect::from_xywh(50.0, 0.0, 50.0, 100.0), &red);
        let picture = recorder.finish_recording_as_picture(None).expect("picture");

        let (woken_tx, woken) = mpsc::channel();
        let woken_tx = Mutex::new(woken_tx);
        let pool = RasterPool::new(2, move || {
            let _ = woken_tx.lock().unwrap().send(std::thread::current().id());
        });
        assert!(!pool.has_results());
        // The right half only, at twice the size.
        pool.submit(RasterJob {
            id: "card".into(),
            picture: picture.clone(),
            source: SkRect::from_xywh(50.0, 0.0, 50.0, 100.0),
            size: (100, 200),
            kind: RasterKind::Detail(7),
        });
        pool.submit(RasterJob {
            id: "card".into(),
            picture: picture.clone(),
            source: SkRect::from_wh(100.0, 100.0),
            size: (10, 10),
            kind: RasterKind::Texture(512),
        });
        let mut done = Vec::new();
        for _ in 0..2 {
            let worker = woken
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("a result");
            assert_ne!(worker, std::thread::current().id());
            assert!(pool.has_results());
            done.push(pool.try_recv().expect("the result"));
        }
        assert!(!pool.has_results());
        assert!(pool.try_recv().is_none());
        for result in done {
            assert_eq!(
                (result.id.as_str(), result.picture_id),
                ("card", picture.unique_id())
            );
            let image = result.image.expect("image");
            let pixel = |x, y| image.peek_pixels().expect("raster").get_color((x, y));
            match result.kind {
                RasterKind::Detail(7) => {
                    assert_eq!((image.width(), image.height()), (100, 200));
                    assert_eq!(pixel(2, 100), skia_safe::Color::RED);
                }
                RasterKind::Texture(512) => {
                    assert_eq!((image.width(), image.height()), (10, 10));
                    assert_eq!(pixel(2, 5), skia_safe::Color::BLUE);
                    assert_eq!(pixel(8, 5), skia_safe::Color::RED);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}
