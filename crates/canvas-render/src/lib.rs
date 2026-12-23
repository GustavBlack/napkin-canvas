//! Skia (Metal GPU + headless CPU) + Blitz painting engine, artboard display-list cache,
//! infinite canvas scene renderer, editing overlays, HUD chrome, PNG screenshotter, and
//! native vector-text PDF exporter.

pub mod artboard;
pub mod bench;
pub mod export;
mod fallback_text;
pub(crate) mod glyph_text;
pub mod home;
pub mod hud;
pub mod note_text;
pub mod overlays;
pub(crate) mod pdf_compat;
pub(crate) mod pdf_optimize;
pub mod scene;
pub mod textures;
pub mod theme;

pub use artboard::{
    ARTBOARD_BACKDROP, ArtboardCache, CacheStats, MAX_RASTER_EDGE, MAX_RASTER_SCALE,
    MIN_RASTER_SCALE, RenderError, chromium_surface_props, raster_bucket_scale,
    raster_scale_bucket,
};
pub use bench::{PanZoomBench, bench_pan_zoom_frames};
pub use export::{
    PDF_POINTS_PER_CSS_PX, PdfCompression, ShotResult, encode_png, export_deck_pdf,
    export_deck_pdf_bytes, export_deck_pdf_bytes_with, export_deck_pdf_with, export_pictures_pdf,
    export_pictures_pdf_with, record_artboard_picture, render_artboard_png, render_picture_png,
    write_bytes_atomic,
};
pub use home::{HomeCard, HomeConnect, HomeDialog, HomeField, HomeLayout, HomeView, draw_home};
pub use hud::{
    HUD_AGENT_PREFIX, HUD_BOARDS, HUD_BOARDS_COPY, HUD_BOARDS_HOME, HUD_BOARDS_MENU,
    HUD_BOARDS_OPEN_PREFIX, HUD_BOARDS_REVEAL, HUD_BOARDS_ROWS, HUD_EXIT_EDIT, HUD_EXPORT_PDF,
    HUD_INSPECTOR, HUD_MARGIN, HUD_MINIMAP, HUD_PDF_MENU, HUD_PDF_MODE_LOSSLESS,
    HUD_PDF_MODE_ORIGINAL, HUD_PDF_MODE_SHARE, HUD_PDF_SCOPE_ALL, HUD_PDF_SCOPE_SELECTED,
    HUD_THEME_TOGGLE, HUD_TOAST, HUD_TOOL_OPTIONS, HUD_ZOOM_FIT, HUD_ZOOM_IN, HUD_ZOOM_OUT,
    HUD_ZOOM_RESET, HudHitTarget, MinimapProjection, draw_hud, hud_figure, hud_hit_test,
    hud_ink_color, hud_layout, minimap_projection,
};
pub use note_text::{NoteEdit, NoteTextLayout, text_card_fit, text_card_font_size};
pub use overlays::{
    CARET_BLINK_MS, HANDLE_SIZE, Handle, InlineEditorMetrics, InlineTextAlign, PORT_OFFSET,
    PORT_RADIUS, artboard_scale, card_connect_port, card_resize_handles, draw_world_overlays,
    element_label, element_resize_handles, element_world_rect, handle_rect, inline_editor_metrics,
    reset_caret_blink,
};
pub use scene::{
    ActiveTool, BoardsMenu, BoardsMenuRow, GRID_STEP, SceneState, WIRE_GAP, artboard_title,
    draw_canvas_scene, status_label, visible_world_rect, warm_up_artboard_blits, world_to_screen,
    world_to_screen_rect,
};
#[cfg(target_os = "macos")]
pub use textures::upload_texture;
pub use textures::{
    ArtboardDetail, ArtboardDetails, ArtboardTextures, DEFAULT_TEXTURE_BYTES, DetailJob,
    DetailNeed, DetailRequest, MAX_UPLOADS_PER_FRAME, RasterDone, RasterJob, RasterKind,
    RasterPool, SHARP_ENOUGH, TEXTURE_EDGES, THUMBNAIL_SCALE, TextureRequest, rasterize_region,
    texture_edge_for, texture_size,
};
pub use theme::{
    Theme, ThemeMode, ink_skia_color, make_css_font, make_mono_font, make_ui_font, mono_typeface,
    parse_hex_color, try_parse_hex_color, typeface_covers, ui_typeface, with_alpha,
};
