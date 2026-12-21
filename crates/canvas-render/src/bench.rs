//! Reproducible infinite-canvas pan/zoom frame benchmark on Apple Silicon Metal GPU
//! (with automatic CPU raster fallback on non-macOS platforms).

use std::collections::HashMap;
use std::time::Instant;

use canvas_html::ArtboardDoc;
use canvas_model::{Board, Camera, Card, CardKind, Rect, artboard_frame, artboard_grid_positions};
use skia_safe::{AlphaType, ColorType, Image, ImageInfo, Picture, Surface, surfaces};

use crate::artboard::{ArtboardCache, RenderError, chromium_surface_props};
use crate::scene::{ActiveTool, SceneState, draw_canvas_scene};
use crate::textures::THUMBNAIL_SCALE;
use crate::theme::{Theme, ThemeMode};
#[cfg(target_os = "macos")]
use crate::{
    scene::visible_world_rect,
    textures::{
        ArtboardTextures, MAX_UPLOADS_PER_FRAME, RasterJob, RasterKind, RasterPool, TextureRequest,
        texture_edge_for, texture_size, upload_texture,
    },
};

/// Timing samples from an infinite-canvas pan/zoom sweep across `N` artboards.
#[derive(Debug, Clone)]
pub struct PanZoomBench {
    pub backend: &'static str,
    pub viewport: [u32; 2],
    pub frames: usize,
    pub warmup_frames: usize,
    pub samples_ms: Vec<f64>,
}

/// Runs a realistic pan/zoom camera sweep across `docs` rendered onto an infinite canvas
/// at `viewport` (e.g. `1440×900`) with cached `SkPicture`s, small raster thumbnails, sharp
/// screen-sized textures,
/// full shadows, headers, dot grid, minimap, and floating HUD chrome.
///
/// On macOS, renders onto a real Apple Silicon Metal GPU Skia surface and synchronizes GPU
/// completion (`flush_submit_and_sync_cpu`) after every frame so timings reflect true end-to-end
/// GPU draw + composite latency rather than queued command submission.
pub fn bench_pan_zoom_frames(
    docs: &mut [ArtboardDoc],
    viewport: [u32; 2],
    frames: usize,
) -> Result<PanZoomBench, RenderError> {
    if docs.is_empty() {
        return Err(RenderError::EmptyDeck);
    }

    let mut cache = ArtboardCache::new();
    let mut board = Board::default();
    let mut pictures: HashMap<String, Picture> = HashMap::with_capacity(docs.len());
    let mut images: HashMap<String, Image> = HashMap::with_capacity(docs.len());
    let empty_card_images: HashMap<String, Image> = HashMap::new();

    let (card_w, card_h) = artboard_frame(docs[0].viewport);
    let positions = artboard_grid_positions(&board, docs.len(), card_w, card_h, 4, 48.0);

    for (i, doc) in docs.iter_mut().enumerate() {
        let pos = positions[i];
        let mut card = Card::new(CardKind::Artboard, Rect::new(pos.x, pos.y, card_w, card_h));
        card.title = doc.title().or_else(|| Some(format!("Slide {:02}", i + 1)));
        card.code = Some(format!("1{}", (b'A' + (i % 26) as u8) as char));
        card.viewport = Some(doc.viewport);
        card.order = Some((i + 1) as u32);
        let id = card.id.clone();

        let pic = cache.get_or_render(&id, doc)?;
        // The small thumbnail the live app keeps of every artboard.
        let thumb = cache.get_or_raster(&id, doc, THUMBNAIL_SCALE)?;
        pictures.insert(id.clone(), pic);
        images.insert(id, thumb);
        board.cards.push(card);
    }

    let theme = Theme::for_mode(ThemeMode::Dark);
    let [vw, vh] = viewport;
    let warmup_frames = 10usize;
    let total_frames = warmup_frames + frames;

    let camera_for_step = |step: usize| -> Camera {
        let t = (step as f64) / (total_frames.max(1) as f64);
        let angle = t * std::f64::consts::TAU * 2.0;
        let z = 0.22 + 0.58 * (0.5 + 0.5 * (t * std::f64::consts::TAU).sin());
        let world_x = 900.0 + angle.cos() * 750.0;
        let world_y = 650.0 + angle.sin() * 480.0;
        Camera {
            x: (vw as f64) * 0.5 - world_x * z,
            y: (vh as f64) * 0.5 - world_y * z,
            z,
        }
    };

    #[cfg(target_os = "macos")]
    if let Some((mut ctx, mut surface)) = make_metal_offscreen_surface(vw, vh) {
        // As in the live app: thumbnails everywhere, and a sharp texture, sized to the
        // screen, for each artboard drawn larger than its thumbnail. Worker threads paint
        // those; the frame that receives one uploads it, and that is inside the timing.
        let mut textures = ArtboardTextures::default();
        let pool = RasterPool::for_this_machine(|| {});
        let no_details = HashMap::new();
        let mut samples_ms = Vec::with_capacity(frames);
        for step in 0..total_frames {
            let camera = camera_for_step(step);
            let t = Instant::now();
            let view = visible_world_rect(camera, (vw as f32, vh as f32));
            let requests: Vec<TextureRequest<'_>> = board
                .cards
                .iter()
                .filter_map(|card| {
                    let r = card.rect();
                    let visible = r.x < view.right()
                        && r.right() > view.x
                        && r.y < view.bottom()
                        && r.bottom() > view.y;
                    let viewport = card.viewport_or_default();
                    let edge = visible
                        .then(|| {
                            texture_edge_for(
                                card.w as f32 * camera.z as f32,
                                viewport,
                                images.get(&card.id).map(|thumb| thumb.width()),
                            )
                        })
                        .flatten();
                    Some(TextureRequest {
                        id: card.id.as_str(),
                        picture: pictures.get(&card.id)?,
                        viewport,
                        edge,
                    })
                })
                .collect();
            for _ in 0..MAX_UPLOADS_PER_FRAME {
                let Some(done) = pool.try_recv() else {
                    break;
                };
                if let RasterKind::Texture(edge) = done.kind {
                    let image = done
                        .image
                        .map(|image| upload_texture(&mut ctx, image, true));
                    textures.finish(&done.id, done.picture_id, edge, image);
                }
            }
            let mut frame_images = images.clone();
            for (index, edge) in textures.frame(&requests, &mut frame_images) {
                let request = &requests[index];
                let [w, h] = request.viewport;
                pool.submit(RasterJob {
                    id: request.id.to_string(),
                    picture: request.picture.clone(),
                    source: skia_safe::Rect::from_wh(w as f32, h as f32),
                    size: texture_size(request.viewport, edge),
                    kind: RasterKind::Texture(edge),
                });
            }
            let state = SceneState {
                board: &board,
                camera,
                viewport: (vw as f32, vh as f32),
                theme: &theme,
                tool: ActiveTool::Select,
                selected_cards: &[],
                hovered_card: None,
                active_artboard_id: None,
                hovered_element: None,
                selected_element: None,
                inline_editor: None,
                note_edit: None,
                marquee: None,
                draft_wire: None,
                draft_ink: None,
                draft_shape: None,
                ink_color: Default::default(),
                shape_figure: canvas_model::types::Figure::Rect,
                agents: &[],
                claims: &[],
                broadcasts: &[],
                artboard_pictures: &pictures,
                artboard_images: &frame_images,
                artboard_details: Some(&no_details),
                card_images: &empty_card_images,
                project_name: "bench",
                fps: 120.0,
                status_toast: None,
                fast_camera: true,
                boards_menu: None,
                pdf_menu_open: false,
                pdf_selected_only: false,
            };
            draw_canvas_scene(surface.canvas(), &state);
            let _ = ctx.flush_submit_and_sync_cpu();
            let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
            if step >= warmup_frames {
                samples_ms.push(elapsed_ms);
            }
        }
        return Ok(PanZoomBench {
            backend: "skia-metal-gpu",
            viewport,
            frames,
            warmup_frames,
            samples_ms,
        });
    }

    // Fallback: Skia CPU raster surface.
    let info = ImageInfo::new(
        (vw as i32, vh as i32),
        ColorType::RGBA8888,
        AlphaType::Premul,
        None,
    );
    let props = chromium_surface_props();
    let mut surface = surfaces::raster(&info, None, Some(&props)).ok_or(RenderError::Surface {
        width: vw as i32,
        height: vh as i32,
    })?;
    let mut samples_ms = Vec::with_capacity(frames);
    for step in 0..total_frames {
        let camera = camera_for_step(step);
        let state = SceneState {
            board: &board,
            camera,
            viewport: (vw as f32, vh as f32),
            theme: &theme,
            tool: ActiveTool::Select,
            selected_cards: &[],
            hovered_card: None,
            active_artboard_id: None,
            hovered_element: None,
            selected_element: None,
            inline_editor: None,
            note_edit: None,
            marquee: None,
            draft_wire: None,
            draft_ink: None,
            draft_shape: None,
            ink_color: Default::default(),
            shape_figure: canvas_model::types::Figure::Rect,
            agents: &[],
            claims: &[],
            broadcasts: &[],
            artboard_pictures: &pictures,
            artboard_images: &images,
            artboard_details: None,
            card_images: &empty_card_images,
            project_name: "bench",
            fps: 120.0,
            status_toast: None,
            fast_camera: true,
            boards_menu: None,
            pdf_menu_open: false,
            pdf_selected_only: false,
        };
        let t = Instant::now();
        draw_canvas_scene(surface.canvas(), &state);
        let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
        if step >= warmup_frames {
            samples_ms.push(elapsed_ms);
        }
    }
    Ok(PanZoomBench {
        backend: "skia-cpu-raster",
        viewport,
        frames,
        warmup_frames,
        samples_ms,
    })
}

#[cfg(target_os = "macos")]
fn make_metal_offscreen_surface(
    width: u32,
    height: u32,
) -> Option<(skia_safe::gpu::DirectContext, Surface)> {
    use objc2::rc::Retained;
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};
    use skia_safe::gpu::{Budgeted, SurfaceOrigin, direct_contexts, mtl, surfaces as gpu_surfaces};

    let device = MTLCreateSystemDefaultDevice()?;
    let queue = device.newCommandQueue()?;
    let backend = unsafe {
        mtl::BackendContext::new(
            Retained::as_ptr(&device) as mtl::Handle,
            Retained::as_ptr(&queue) as mtl::Handle,
        )
    };
    let mut ctx = direct_contexts::make_metal(&backend, None)?;
    let info = ImageInfo::new(
        (width as i32, height as i32),
        ColorType::BGRA8888,
        AlphaType::Premul,
        None,
    );
    let props = chromium_surface_props();
    let surface = gpu_surfaces::render_target(
        &mut ctx,
        Budgeted::Yes,
        &info,
        None,
        SurfaceOrigin::TopLeft,
        Some(&props),
        false,
        None,
    )?;
    // Keep Metal device/queue alive for the duration of DirectContext via BackendContext
    // (Skia retains the Metal handles internally in GrMtlGpu).
    Some((ctx, surface))
}
