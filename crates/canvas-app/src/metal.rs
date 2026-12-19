//! Direct macOS Metal + Skia (Ganesh) window surface.
//!
//! [`MetalSurface`] owns a `CAMetalLayer` installed as the backing layer of the window's
//! `NSView`, a Metal command queue and a Skia [`DirectContext`]. Every frame it wraps the next
//! drawable's texture in a Skia GPU surface, scales the canvas by the window's backing scale so
//! callers draw in logical points while Metal renders at full Retina resolution, then flushes,
//! presents and commits.
//!
//! The setup mirrors `anyrender_skia`'s Metal backend (BGRA8, non-framebuffer-only so Skia blend
//! modes work, explicit sRGB colorspace) with Chromium's macOS text settings (contrast 0, gamma
//! 0) so glyphs match what browsers render for the same HTML.
//!
//! Create the surface on the main thread (AppKit requirement), after winit hands out the window.

use std::fmt;

/// Errors creating or presenting a [`MetalSurface`].
#[derive(Debug, thiserror::Error)]
pub enum MetalError {
    /// The window handle could not be obtained from winit.
    #[error("could not get the window handle: {0}")]
    WindowHandle(#[from] raw_window_handle::HandleError),
    /// The window is not an AppKit window (Metal surfaces need an `NSView`).
    #[error("the window handle is not an AppKit NSView")]
    UnsupportedWindowHandle,
    /// The AppKit handle carried a null `NSView` pointer.
    #[error("the window's NSView pointer is null")]
    NullView,
    /// `MTLCreateSystemDefaultDevice` returned nothing (no Metal-capable GPU).
    #[error("no Metal device found")]
    NoDevice,
    /// The Metal device could not create a command queue.
    #[error("the Metal device could not create a command queue")]
    CommandQueue,
    /// Skia could not create a Ganesh Metal `DirectContext`.
    #[error("failed to create the Skia Metal context")]
    SkiaContext,
    /// `CAMetalLayer::nextDrawable` returned nothing (window occluded, or drawable pool timed
    /// out). Transient: skip this frame and draw again on the next redraw.
    #[error("the Metal layer had no drawable available")]
    NoDrawable,
    /// Skia could not wrap the drawable's texture as a render target.
    #[error("failed to wrap the Metal drawable as a Skia surface ({width}x{height})")]
    SurfaceWrap { width: i32, height: i32 },
    /// Skia's GPU flush failed.
    #[error("Skia GPU flush failed: {0}")]
    Flush(String),
    /// The command queue could not create a command buffer for presenting.
    #[error("the Metal command queue could not create a command buffer")]
    CommandBuffer,
    /// Metal surfaces exist only on macOS.
    #[error("Metal surfaces are only supported on macOS")]
    Unsupported,
}

/// Skia surface properties matching Chromium on macOS: default flags and pixel geometry
/// (grayscale AA on Retina) with text contrast and gamma both `0.0`.
pub fn chromium_mac_surface_props() -> skia_safe::SurfaceProps {
    let defaults = skia_safe::SurfaceProps::default();
    skia_safe::SurfaceProps::new_with_text_properties(
        defaults.flags(),
        defaults.pixel_geometry(),
        0.0,
        0.0,
    )
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::NSView;
    use objc2_core_foundation::CGSize;
    use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
    use objc2_metal::{
        MTLCommandBuffer, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable,
        MTLPixelFormat,
    };
    use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use skia_safe::gpu::{self, DirectContext, SurfaceOrigin, backend_render_targets, mtl};
    use skia_safe::{ColorType, SurfaceProps};

    use super::{MetalError, chromium_mac_surface_props};

    /// A winit window's Metal-backed Skia GPU surface.
    pub struct MetalSurface {
        layer: Retained<CAMetalLayer>,
        command_queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        skia: DirectContext,
        surface_props: SurfaceProps,
        width: u32,
        height: u32,
        contents_scale: f64,
        /// Of the last frame: waiting for a drawable, then drawing and flushing it.
        frame_timing: (std::time::Duration, std::time::Duration),
        /// Whether the first frame has compiled the artboard blit programs.
        warmed: bool,
    }

    impl MetalSurface {
        /// Installs a `CAMetalLayer` as the backing layer of `window`'s `NSView` and creates the
        /// Metal command queue and Skia context. `physical_width`/`physical_height` are the
        /// drawable size in device pixels (`window.surface_size()`).
        pub fn new(
            window: &dyn winit::window::Window,
            physical_width: u32,
            physical_height: u32,
        ) -> Result<Self, MetalError> {
            let device = MTLCreateSystemDefaultDevice().ok_or(MetalError::NoDevice)?;

            let view_ptr = match window.window_handle()?.as_raw() {
                RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr() as *mut NSView,
                _ => return Err(MetalError::UnsupportedWindowHandle),
            };
            // SAFETY: winit guarantees the AppKit handle points at the window's live content
            // view for as long as the window exists; we only borrow it for this call.
            let view = unsafe { view_ptr.as_ref() }.ok_or(MetalError::NullView)?;

            let contents_scale = window.scale_factor();
            let layer = CAMetalLayer::new();
            layer.setDevice(Some(&device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            // The canvas paints its own full background every frame.
            layer.setOpaque(true);
            layer.setPresentsWithTransaction(false);
            // Not framebuffer-only, so Skia can sample the target (blend modes, read-backs).
            layer.setFramebufferOnly(false);
            layer.setContentsScale(contents_scale);
            layer.setDrawableSize(CGSize::new(
                f64::from(physical_width.max(1)),
                f64::from(physical_height.max(1)),
            ));
            // Without an explicit colorspace macOS shows Skia's sRGB values unconverted in the
            // display's native space (Display P3 on most Macs), oversaturating every colour.
            // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics constant.
            let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
            layer.setColorspace(srgb.as_deref());

            view.setWantsLayer(true);
            view.setLayer(Some(&layer.clone().into_super()));

            let command_queue = device.newCommandQueue().ok_or(MetalError::CommandQueue)?;

            // SAFETY: both handles are live, retained Objective-C objects; Skia retains them
            // again for the lifetime of the backend context.
            let backend = unsafe {
                mtl::BackendContext::new(
                    Retained::as_ptr(&device) as mtl::Handle,
                    Retained::as_ptr(&command_queue) as mtl::Handle,
                )
            };
            let mut skia =
                gpu::direct_contexts::make_metal(&backend, None).ok_or(MetalError::SkiaContext)?;
            // Keep decoded slide photos and mipmapped artboard textures resident in unified GPU
            // memory instead of evicting and re-uploading every frame on multi-photo decks.
            skia.set_resource_cache_limit(512 * 1024 * 1024);

            Ok(Self {
                layer,
                command_queue,
                skia,
                surface_props: chromium_mac_surface_props(),
                width: physical_width,
                height: physical_height,
                contents_scale,
                frame_timing: Default::default(),
                warmed: false,
            })
        }

        /// Resizes the drawable to the new physical size. A `0×0` (minimised) size is ignored
        /// and the previous drawable size kept.
        pub fn resize(&mut self, physical_width: u32, physical_height: u32) {
            if physical_width == 0 || physical_height == 0 {
                return;
            }
            if (physical_width, physical_height) == (self.width, self.height) {
                return;
            }
            self.width = physical_width;
            self.height = physical_height;
            self.layer.setDrawableSize(CGSize::new(
                f64::from(physical_width),
                f64::from(physical_height),
            ));
        }

        /// Renders one frame: acquires the next drawable, wraps it as a Skia GPU surface, scales
        /// the canvas by `scale_factor` (so `draw_fn` draws in logical points), runs `draw_fn`,
        /// flushes Skia, then presents the drawable and commits.
        ///
        /// Returns [`MetalError::NoDrawable`] when the layer has no drawable to give; that is
        /// transient, so callers should simply skip the frame.
        pub fn draw_frame<F>(&mut self, scale_factor: f32, draw_fn: F) -> Result<(), MetalError>
        where
            F: FnOnce(&skia_safe::Canvas),
        {
            if self.width == 0 || self.height == 0 {
                return Ok(());
            }
            let scale = f64::from(scale_factor);
            if scale.is_finite()
                && scale > 0.0
                && (scale - self.contents_scale).abs() > f64::EPSILON
            {
                self.contents_scale = scale;
                self.layer.setContentsScale(scale);
            }

            let asked = std::time::Instant::now();
            let drawable = self.layer.nextDrawable().ok_or(MetalError::NoDrawable)?;
            let acquired = std::time::Instant::now();
            let size = self.layer.drawableSize();
            let (width, height) = (size.width as i32, size.height as i32);

            // SAFETY: the drawable keeps its texture alive for this frame and `TextureInfo`
            // retains it again until dropped.
            let texture_info = unsafe {
                mtl::TextureInfo::new(Retained::as_ptr(&drawable.texture()) as mtl::Handle)
            };
            let render_target = backend_render_targets::make_mtl((width, height), &texture_info);
            let mut surface = gpu::surfaces::wrap_backend_render_target(
                &mut self.skia,
                &render_target,
                SurfaceOrigin::TopLeft,
                ColorType::BGRA8888,
                None,
                Some(&self.surface_props),
            )
            .ok_or(MetalError::SurfaceWrap { width, height })?;

            if !self.warmed {
                self.warmed = true;
                // Flushed on its own, or the scene's clear would discard it undrawn.
                if let Some(mut tile) = skia_safe::surfaces::raster_n32_premul((64, 64)) {
                    tile.canvas().clear(skia_safe::Color::WHITE);
                    let texture =
                        canvas_render::upload_texture(&mut self.skia, tile.image_snapshot(), true);
                    canvas_render::warm_up_artboard_blits(surface.canvas(), &texture);
                    let _ = self.skia.flush_and_submit();
                }
            }

            {
                let canvas = surface.canvas();
                canvas.save();
                if scale_factor.is_finite() && scale_factor > 0.0 {
                    canvas.scale((scale_factor, scale_factor));
                }
                draw_fn(canvas);
                canvas.restore();
            }

            self.skia
                .flush_and_submit()
                .map_err(|err| MetalError::Flush(format!("{err:?}")))?;
            drop(surface);
            self.frame_timing = (acquired - asked, acquired.elapsed());

            let command_buffer = self
                .command_queue
                .commandBuffer()
                .ok_or(MetalError::CommandBuffer)?;
            let present: Retained<ProtocolObject<dyn MTLDrawable>> = (&drawable).into();
            command_buffer.presentDrawable(&present);
            command_buffer.commit();
            Ok(())
        }

        /// How long the last frame waited for a drawable, and how long it then took to draw
        /// and flush.
        pub fn frame_timing(&self) -> (std::time::Duration, std::time::Duration) {
            self.frame_timing
        }

        /// Copies a painted image into a GPU texture (see [`canvas_render::upload_texture`]).
        pub fn upload(&mut self, image: skia_safe::Image, mipmapped: bool) -> skia_safe::Image {
            canvas_render::upload_texture(&mut self.skia, image, mipmapped)
        }

        /// The Skia GPU context (for uploading cached artboard images, purging resources, …).
        pub fn direct_context_mut(&mut self) -> &mut DirectContext {
            &mut self.skia
        }

        /// Current drawable size in physical pixels.
        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// Surface properties every frame is rendered with (Chromium macOS text settings).
        pub fn surface_props(&self) -> &SurfaceProps {
            &self.surface_props
        }

        /// The backing `CAMetalLayer`.
        pub fn layer(&self) -> &CAMetalLayer {
            &self.layer
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::MetalError;

    enum Never {}

    /// Stub: Metal surfaces exist only on macOS, so [`MetalSurface::new`] always fails here
    /// and no value of this type can ever exist.
    pub struct MetalSurface {
        never: Never,
    }

    impl MetalSurface {
        pub fn new(
            _window: &dyn winit::window::Window,
            _physical_width: u32,
            _physical_height: u32,
        ) -> Result<Self, MetalError> {
            Err(MetalError::Unsupported)
        }

        pub fn resize(&mut self, _physical_width: u32, _physical_height: u32) {
            match self.never {}
        }

        pub fn draw_frame<F>(&mut self, _scale_factor: f32, _draw_fn: F) -> Result<(), MetalError>
        where
            F: FnOnce(&skia_safe::Canvas),
        {
            match self.never {}
        }

        pub fn size(&self) -> (u32, u32) {
            match self.never {}
        }

        pub fn frame_timing(&self) -> (std::time::Duration, std::time::Duration) {
            match self.never {}
        }

        pub fn upload(&mut self, _image: skia_safe::Image, _mipmapped: bool) -> skia_safe::Image {
            match self.never {}
        }

        pub fn surface_props(&self) -> &skia_safe::SurfaceProps {
            match self.never {}
        }
    }
}

pub use imp::MetalSurface;

impl fmt::Debug for MetalSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height) = self.size();
        f.debug_struct("MetalSurface")
            .field("width", &width)
            .field("height", &height)
            .finish_non_exhaustive()
    }
}
