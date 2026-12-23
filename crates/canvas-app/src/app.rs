//! One open board: its window content drawn through [`MetalSurface`] at display refresh rate,
//! with the agent server embedded. The [`crate::shell`] owns the event loop and lends the
//! window to the board or to the home screen.
//!
//! Threads:
//! - **main** (AppKit): window, input, Blitz documents ([`ArtboardManager`]), Skia drawing.
//! - **Tokio runtime**: the embedded `canvas-server` (HTTP/SSE/MCP for agents) plus a bridge task
//!   forwarding the project's [`BoardEvent`]s into a `std::sync::mpsc` channel and waking the
//!   event loop through its [`EventLoopProxy`]. Agent edits, cursors, claims and broadcasts
//!   repaint the canvas without any HTTP round-trip.
//! - **board saver**: persists the human's board edits through the server's store (which
//!   broadcasts them to agents) with a three-way [`merge_board`] so concurrent agent edits are
//!   never clobbered, and announces artboard source writes as `artboard_reloaded`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use canvas_html::{InlineTextEditor, StylePatch};
use canvas_model::{
    AgentMessage, AgentPresence, Board, BoardEvent, CardAddInput, CardKind, Claim, ElementHit,
    ElementPin, History, HumanSelection, Point, now_ms,
};
use canvas_render::hud::{
    HUD_INSPECTOR_COPY_LOCATION, HUD_INSPECTOR_EDIT_TEXT, HUD_INSPECTOR_FONT_LARGER,
    HUD_INSPECTOR_FONT_SMALLER, HUD_INSPECTOR_HIDE, HUD_INSPECTOR_PIN_AGENT,
};
use canvas_render::{
    ActiveTool, CARET_BLINK_MS, HUD_AGENT_PREFIX, HUD_BOARDS, HUD_BOARDS_COPY, HUD_BOARDS_HOME,
    HUD_BOARDS_MENU, HUD_BOARDS_OPEN_PREFIX, HUD_BOARDS_REVEAL, HUD_EXIT_EDIT, HUD_EXPORT_PDF,
    HUD_INSPECTOR, HUD_MINIMAP, HUD_PDF_MENU, HUD_PDF_MODE_LOSSLESS, HUD_PDF_MODE_ORIGINAL,
    HUD_PDF_MODE_SHARE, HUD_PDF_SCOPE_ALL, HUD_PDF_SCOPE_SELECTED, HUD_THEME_TOGGLE, HUD_TOAST,
    HUD_ZOOM_FIT, HUD_ZOOM_IN, HUD_ZOOM_OUT, HUD_ZOOM_RESET, HudHitTarget, NoteEdit,
    NoteTextLayout, PdfCompression, SceneState, Theme, ThemeMode, draw_canvas_scene, hud_figure,
    hud_hit_test, hud_ink_color, minimap_projection, reset_caret_blink, visible_world_rect,
    world_to_screen_rect,
};
use canvas_render::{text_card_fit, text_card_font_size};
use canvas_server::{AppState, CanvasServerHandle, ServerConfig, bind_server};
use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::RecvError;
use winit::cursor::{Cursor, CursorIcon};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData, Window};

use crate::boards_menu::{self, OpenMenu};
use crate::edit_mode::{ArtboardManager, resolve_source_path, stepped_font_size};
use crate::input::{
    AppCommand, CanvasInteraction, CursorHint, DragAction, KEY_ZOOM_STEP, ResizeHandle, ToolMode,
};
use crate::metal::{MetalError, MetalSurface};
use crate::shell::Stage;
use crate::text_keys;
use crate::{AppConfig, AppError};

/// Waits for a program started from the menu on a thread of its own, so that it leaves no
/// finished process behind however long this window stays open.
pub(crate) fn reap(mut child: std::process::Child) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("canvas-child".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .map(|_| ())
}

/// Initial window size in logical points.
pub const WINDOW_SIZE: (f64, f64) = (1440.0, 900.0);
/// Logical points one wheel "line" scrolls.
pub const LINE_SCROLL_POINTS: f64 = 40.0;
/// How long a status toast stays up.
pub const TOAST_DURATION: Duration = Duration::from_secs(4);
/// How long an agent broadcast stays in the toast pill.
pub const BROADCAST_DURATION_MS: u64 = 8_000;
/// Agent broadcasts kept in memory.
pub const MAX_BROADCASTS: usize = 32;
/// File name of the deck PDF written into the workspace by `Cmd+E` / the PDF button.
pub const EXPORT_FILE_NAME: &str = "deck-export.pdf";

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if bytes < 10 * 1024 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
/// Minimum time between two live re-layouts of an artboard while typing in it.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(16);
/// How long after the last scroll/pinch/pan frame to keep blitting cached GPU artboard textures
/// before swapping zoomed-in artboards back to full vector `SkPicture` replay.
const FAST_CAMERA_SETTLE: Duration = Duration::from_millis(140);
/// How long a graceful server shutdown may take when the window closes.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// Undo steps kept for board edits.
const BOARD_HISTORY_CAPACITY: usize = 200;

// ---------------------------------------------------------------------------------------------
// Board persistence
// ---------------------------------------------------------------------------------------------

/// Work for the board-saver thread.
enum SaveJob {
    /// Persist `local` (the human's board), merged over whatever is on disk relative to `base`
    /// (the last board the app saw from the server).
    Board { base: Board, local: Board },
    /// The app rewrote an artboard source: record its revision on the cards showing it and
    /// publish `artboard_reloaded` so agents see the change.
    ArtboardWritten { path: PathBuf, revision: String },
}

/// Why the board is not on disk right now (`None` when the last save went through). Written
/// by the saver thread, read by the app, which keeps it on screen until a save succeeds.
pub type SaveHealth = Arc<Mutex<Option<String>>>;

/// How long the saver waits before trying a failed save again.
const SAVE_RETRY: Duration = Duration::from_secs(5);

/// The queue into the board-saver thread, and word from that thread that it has finished.
struct Saver {
    /// `None` once the queue is closed.
    jobs: Option<Sender<SaveJob>>,
    /// Closes when the thread ends.
    finished: Receiver<()>,
}

impl Saver {
    /// Queues `job`; false when the saver is gone.
    fn send(&self, job: SaveJob) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }

    /// Closes the queue and waits until everything in it is on disk, for `limit` at most.
    /// Without this an edit made just before quitting is lost with the process. False when the
    /// saver was still writing at the end of `limit`.
    fn finish(&mut self, limit: Duration) -> bool {
        self.jobs = None;
        !matches!(
            self.finished.recv_timeout(limit),
            Err(RecvTimeoutError::Timeout)
        )
    }
}

fn spawn_saver(
    state: Arc<AppState>,
    project: String,
    root: PathBuf,
    health: SaveHealth,
    wake: impl Fn() + Send + 'static,
) -> Saver {
    let (tx, rx) = mpsc::channel::<SaveJob>();
    let (done, finished) = mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("canvas-board-saver".into())
        .spawn(move || {
            // Dropped when the thread ends, however it ends.
            let _done = done;
            // A board save that failed: kept and tried again until it goes through, so an edit
            // made while the disk refused us is not lost when access comes back.
            let mut failed: Option<(Board, Board)> = None;
            loop {
                let first = if failed.is_some() {
                    match rx.recv_timeout(SAVE_RETRY) {
                        Ok(job) => Some(job),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(job) => Some(job),
                        Err(_) => break,
                    }
                };
                let mut jobs: Vec<SaveJob> = first.into_iter().collect();
                jobs.extend(rx.try_iter());
                // Coalesce queued board saves using the oldest queued `base` and newest queued
                // `local` so rapid back-to-back edits (e.g. delete then immediate Cmd+Z before
                // the disk echo returns) keep the exact net diff against disk. A save that
                // failed earlier has the oldest base of all.
                let mut retry = failed.take();
                let oldest_base = retry.as_ref().map(|(base, _)| base.clone()).or_else(|| {
                    jobs.iter().find_map(|job| match job {
                        SaveJob::Board { base, .. } => Some(base.clone()),
                        SaveJob::ArtboardWritten { .. } => None,
                    })
                });
                let newest_board = jobs
                    .iter()
                    .rposition(|job| matches!(job, SaveJob::Board { .. }));
                let save = |base: Board, local: Board| -> Option<(Board, Board)> {
                    let result = persist_board(&state, &project, &base, &local);
                    let error = result.as_ref().err().map(ToString::to_string);
                    let mut slot = health.lock().unwrap_or_else(PoisonError::into_inner);
                    if *slot != error {
                        *slot = error;
                        drop(slot);
                        wake();
                    }
                    result.is_err().then_some((base, local))
                };
                for (i, job) in jobs.into_iter().enumerate() {
                    match job {
                        SaveJob::Board { base, local } => {
                            if Some(i) == newest_board {
                                retry = None; // this newer board holds everything it held
                                failed = save(oldest_base.clone().unwrap_or(base), local);
                            }
                        }
                        SaveJob::ArtboardWritten { path, revision } => {
                            announce_artboard_write(&state, &project, &root, &path, &revision);
                        }
                    }
                }
                if let Some((base, local)) = retry {
                    failed = save(base, local);
                }
            }
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "cannot start the board saver; board edits will not persist");
    }
    Saver {
        jobs: Some(tx),
        finished,
    }
}

fn persist_board(
    state: &AppState,
    project: &str,
    base: &Board,
    local: &Board,
) -> Result<(), canvas_model::ModelError> {
    let result = state.store.transact(project, |disk| {
        let merged = merge_board(base, local, disk);
        *disk = merged;
        Ok(())
    });
    if let Err(error) = &result {
        tracing::error!(%error, "saving the board failed");
    }
    result
}

fn announce_artboard_write(
    state: &AppState,
    project: &str,
    root: &Path,
    path: &Path,
    revision: &str,
) {
    let result = state.store.transact(project, |board| {
        let mut hit = Vec::new();
        for card in board.cards.iter_mut().filter(|card| {
            card.kind == CardKind::Artboard
                && card
                    .html_path
                    .as_deref()
                    .and_then(|raw| resolve_source_path(raw, root))
                    .is_some_and(|p| p == path)
        }) {
            card.revision = Some(revision.to_string());
            hit.push(card.clone());
        }
        Ok(hit)
    });
    match result {
        Ok(cards) => {
            for card in cards {
                state.collab.publish(
                    project,
                    BoardEvent::ArtboardReloaded {
                        project: project.to_string(),
                        card_id: card.id.clone(),
                        html_path: card.html_path.clone().unwrap_or_default(),
                        revision: revision.to_string(),
                    },
                );
            }
        }
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "cannot record artboard revision")
        }
    }
}

/// Three-way board merge: cards and edges the human changed (`local` vs `base`) win; everything
/// else comes from `disk` (so agents' concurrent additions, moves and deletions survive).
///
/// - in `local` and `base`: the local version when it differs from `base`, else the disk one
///   (dropped when the disk deleted it);
/// - only in `local`: added by the human, kept;
/// - only on `disk`: added by an agent, kept (unless it was in `base`, i.e. the human deleted it).
///
/// Order follows `local`, with agent-added items appended in disk order.
pub fn merge_board(base: &Board, local: &Board, disk: &Board) -> Board {
    let cards = merge_items(&base.cards, &local.cards, &disk.cards, |c| c.id.as_str());
    let edges = merge_items(&base.edges, &local.edges, &disk.edges, |e| e.id.as_str());
    let live_paths: std::collections::HashSet<&str> = cards
        .iter()
        .filter(|c| c.kind == canvas_model::CardKind::Artboard)
        .filter_map(|c| c.html_path.as_deref())
        .collect();
    let mut excluded_artboards = merge_items(
        &base.excluded_artboards,
        &local.excluded_artboards,
        &disk.excluded_artboards,
        String::as_str,
    );
    excluded_artboards.retain(|path| !live_paths.contains(path.as_str()));
    Board {
        cards,
        edges,
        excluded_artboards,
    }
}

fn merge_items<T: Clone + PartialEq>(
    base: &[T],
    local: &[T],
    disk: &[T],
    id: impl Fn(&T) -> &str,
) -> Vec<T> {
    let base_by_id: HashMap<&str, &T> = base.iter().map(|item| (id(item), item)).collect();
    let disk_by_id: HashMap<&str, &T> = disk.iter().map(|item| (id(item), item)).collect();
    let mut out = Vec::with_capacity(local.len().max(disk.len()));
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for item in local {
        let key = id(item);
        seen.insert(key);
        match (base_by_id.get(key), disk_by_id.get(key)) {
            (Some(before), Some(remote)) => {
                out.push(if *before == item {
                    (*remote).clone()
                } else {
                    item.clone()
                });
            }
            (Some(before), None) => {
                // Deleted on disk; keep it only when the human changed it meanwhile.
                if *before != item {
                    out.push(item.clone());
                }
            }
            (None, _) => out.push(item.clone()),
        }
    }
    for item in disk {
        let key = id(item);
        if !seen.contains(key) && !base_by_id.contains_key(key) {
            out.push(item.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tool / cursor conversions
// ---------------------------------------------------------------------------------------------

/// The toolbar tool shown for an interaction tool.
pub fn active_tool(tool: ToolMode) -> ActiveTool {
    match tool {
        ToolMode::Select => ActiveTool::Select,
        ToolMode::Hand => ActiveTool::Hand,
        ToolMode::Area => ActiveTool::Area,
        ToolMode::Note => ActiveTool::Note,
        ToolMode::Idea => ActiveTool::Idea,
        ToolMode::Text => ActiveTool::Text,
        ToolMode::Connect => ActiveTool::Connect,
        ToolMode::Pen => ActiveTool::Pen,
        ToolMode::Marker => ActiveTool::Marker,
        ToolMode::Eraser => ActiveTool::Eraser,
        ToolMode::Shape => ActiveTool::Shape,
    }
}

/// The interaction tool armed by a toolbar button.
pub fn tool_mode(tool: ActiveTool) -> ToolMode {
    match tool {
        ActiveTool::Select => ToolMode::Select,
        ActiveTool::Hand => ToolMode::Hand,
        ActiveTool::Area => ToolMode::Area,
        ActiveTool::Note => ToolMode::Note,
        ActiveTool::Idea => ToolMode::Idea,
        ActiveTool::Text => ToolMode::Text,
        ActiveTool::Connect => ToolMode::Connect,
        ActiveTool::Pen => ToolMode::Pen,
        ActiveTool::Marker => ToolMode::Marker,
        ActiveTool::Eraser => ToolMode::Eraser,
        ActiveTool::Shape => ToolMode::Shape,
    }
}

/// The system cursor for an interaction cursor hint.
pub fn cursor_icon(hint: CursorHint) -> CursorIcon {
    match hint {
        CursorHint::Default => CursorIcon::Default,
        CursorHint::Pointer => CursorIcon::Pointer,
        CursorHint::Grab => CursorIcon::Grab,
        CursorHint::Grabbing => CursorIcon::Grabbing,
        CursorHint::Crosshair => CursorIcon::Crosshair,
        CursorHint::Text => CursorIcon::Text,
        CursorHint::Move => CursorIcon::Move,
        CursorHint::Resize(handle) => match handle {
            ResizeHandle::TopLeft | ResizeHandle::BottomRight => CursorIcon::NwseResize,
            ResizeHandle::TopRight | ResizeHandle::BottomLeft => CursorIcon::NeswResize,
            ResizeHandle::Top | ResizeHandle::Bottom => CursorIcon::NsResize,
            ResizeHandle::Left | ResizeHandle::Right => CursorIcon::EwResize,
        },
    }
}

/// The key string [`CanvasInteraction::on_shortcut`] expects for a key event. Letters, digits,
/// and common punctuation use their physical key code so shortcuts (`Cmd+Z`, `V`, `H`, `Shift+1`,
/// …) work identically on non-Latin keyboard layouts such as Russian.
pub(crate) fn shortcut_key(event: &KeyEvent) -> String {
    shortcut_key_for(&event.logical_key, event.physical_key)
}

fn shortcut_key_for(logical_key: &Key, physical_key: PhysicalKey) -> String {
    if let PhysicalKey::Code(code) = physical_key {
        let mapped = match code {
            KeyCode::Digit0 => Some("Digit0"),
            KeyCode::Digit1 => Some("Digit1"),
            KeyCode::Digit2 => Some("Digit2"),
            KeyCode::KeyA => Some("a"),
            KeyCode::KeyB => Some("b"),
            KeyCode::KeyC => Some("c"),
            KeyCode::KeyD => Some("d"),
            KeyCode::KeyE => Some("e"),
            KeyCode::KeyF => Some("f"),
            KeyCode::KeyG => Some("g"),
            KeyCode::KeyH => Some("h"),
            KeyCode::KeyI => Some("i"),
            KeyCode::KeyJ => Some("j"),
            KeyCode::KeyK => Some("k"),
            KeyCode::KeyL => Some("l"),
            KeyCode::KeyM => Some("m"),
            KeyCode::KeyN => Some("n"),
            KeyCode::KeyO => Some("o"),
            KeyCode::KeyP => Some("p"),
            KeyCode::KeyQ => Some("q"),
            KeyCode::KeyR => Some("r"),
            KeyCode::KeyS => Some("s"),
            KeyCode::KeyT => Some("t"),
            KeyCode::KeyU => Some("u"),
            KeyCode::KeyV => Some("v"),
            KeyCode::KeyW => Some("w"),
            KeyCode::KeyX => Some("x"),
            KeyCode::KeyY => Some("y"),
            KeyCode::KeyZ => Some("z"),
            KeyCode::Minus => Some("-"),
            KeyCode::Equal => Some("="),
            KeyCode::BracketLeft => Some("["),
            KeyCode::BracketRight => Some("]"),
            _ => None,
        };
        if let Some(s) = mapped {
            return s.to_string();
        }
    }
    match logical_key {
        Key::Named(named) => format!("{named:?}"),
        Key::Character(text) => text.to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UndoOrigin {
    Board,
    Html(String),
}

fn transfer_undo_origin(from: &mut Vec<UndoOrigin>, to: &mut Vec<UndoOrigin>, target: &UndoOrigin) {
    if let Some(pos) = from.iter().rposition(|entry| entry == target) {
        let entry = from.remove(pos);
        to.push(entry);
        if to.len() > BOARD_HISTORY_CAPACITY * 2 {
            to.remove(0);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn activate_macos_app(window: &dyn Window) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSView};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.activate();
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
            && let Some(view) = unsafe { (appkit.ns_view.as_ptr() as *const NSView).as_ref() }
            && let Some(ns_win) = view.window()
        {
            ns_win.orderFrontRegardless();
            ns_win.makeKeyAndOrderFront(None);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_window_number(window: &dyn Window) -> Option<i64> {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    let view = unsafe { (appkit.ns_view.as_ptr() as *const NSView).as_ref() }?;
    let ns_win = view.window()?;
    Some(ns_win.windowNumber() as i64)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn macos_window_number(_window: &dyn Window) -> Option<i64> {
    None
}

// ---------------------------------------------------------------------------------------------
// The application
// ---------------------------------------------------------------------------------------------

/// The running canvas: window, Metal surface, board, interaction state, artboard documents and
/// the embedded server.
/// The note or sticky being typed into.
struct CardTextEditor {
    /// Buffer, caret, selection and undo of the text; `artboard_id` holds the card's id.
    editor: InlineTextEditor,
    /// The card's size when typing began. A note grows to fit the text as it is typed and
    /// never shrinks below this height; a text card is refitted to its text.
    size_before: (f64, f64),
    /// For a text card, the type size its height stood for when typing began.
    type_size: Option<f32>,
}

pub struct CanvasApp {
    config: AppConfig,
    runtime: Option<Runtime>,
    server: Option<CanvasServerHandle>,
    state: Arc<AppState>,
    server_url: String,
    workspace: PathBuf,
    events: Receiver<BoardEvent>,
    saver: Saver,
    /// Shared with the saver thread: why the board is not on disk, if it is not.
    save_health: SaveHealth,
    /// The failure currently shown; stays up until a save goes through.
    save_error: Option<String>,

    window: Option<Box<dyn Window>>,
    metal: Option<MetalSurface>,

    board: Board,
    /// The board as last published by the server (the merge base for saves).
    server_board: Board,
    /// Base snapshot for the next queued `SaveJob::Board`, advanced on every `save_board()` and
    /// shifted by incoming remote diffs so rapid edits (e.g. delete → immediate Cmd+Z before the
    /// echo arrives) merge cleanly instead of reverting against the un-echoed first write.
    save_base: Board,
    /// A remote board waiting for the current drag to end.
    pending_remote: Option<Board>,
    history: History<Board>,
    /// Unified undo/redo recency order so `Cmd+Z` in Board mode undoes whichever happened last
    /// (e.g. a text edit just before exiting Artboard Edit mode vs a card move).
    undo_origin: Vec<UndoOrigin>,
    redo_origin: Vec<UndoOrigin>,
    interaction: CanvasInteraction,
    manager: ArtboardManager,
    /// Per-artboard mipmapped Metal GPU textures (stamped by `SkPicture::unique_id()`).
    gpu_artboards: canvas_render::ArtboardTextures,
    /// Sharper images of what is on screen of the artboards zoomed in past their texture.
    details: canvas_render::ArtboardDetails,
    /// Paints textures and detail images off this thread and wakes it when one is ready.
    raster_pool: canvas_render::RasterPool,
    board_dirty: bool,

    theme: Theme,
    agents: Vec<AgentPresence>,
    claims: Vec<Claim>,
    broadcasts: Vec<AgentMessage>,
    /// Broadcasts at or before this timestamp were dismissed.
    broadcasts_dismissed_ms: u64,
    hud_targets: Vec<HudHitTarget>,
    toast: Option<(String, Instant)>,
    pdf_menu_open: bool,
    pdf_selected_only: bool,
    /// What the window calls its board (see [`boards_menu::board_name`]).
    board_name: String,
    /// The board menu under the board's name, while it is open.
    boards_menu: Option<OpenMenu>,

    cursor: Point,
    modifiers: ModifiersState,
    hud_press: Option<String>,
    minimap_drag: bool,
    middle_pan: bool,
    last_frame: Option<Instant>,
    /// What the last frame spent its time on, for the QA driver.
    frame_stats: serde_json::Value,
    fps: f32,
    last_camera_motion: Option<Instant>,
    last_inline_click: Option<(Instant, Point, u8)>,
    card_editor: Option<CardTextEditor>,
    last_preview: Instant,
    ime_enabled: bool,
    clipboard: Option<arboard::Clipboard>,
    cursor_shown: CursorIcon,
    next_tick: Option<Instant>,
    /// Asked to go to the home screen; the shell takes the window there.
    wants_home: bool,
}

impl std::fmt::Debug for CanvasApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasApp")
            .field("project", &self.config.project)
            .field("server", &self.server_url)
            .field("cards", &self.board.cards.len())
            .field("manager", &self.manager)
            .finish_non_exhaustive()
    }
}

impl CanvasApp {
    /// Starts the embedded server (on its own Tokio runtime), subscribes to the project's live
    /// events and loads the board. The window opens when the event loop runs.
    pub fn new(config: AppConfig, proxy: EventLoopProxy) -> Result<Self, AppError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("canvas-server")
            .build()
            .map_err(AppError::Runtime)?;
        let server = runtime.block_on(bind_server(ServerConfig {
            host: config.host.clone(),
            port: config.port,
            data_dir: config.data_dir.clone(),
            workspace_dir: Some(config.workspace_dir.clone()),
            default_project: config.project.clone(),
            ..ServerConfig::default()
        }))?;
        let state = server.state();
        let server_url = server.url();
        let workspace = state
            .workspace
            .clone()
            .unwrap_or_else(|| config.workspace_dir.clone());

        // Subscribe before reading the board so nothing published in between is missed.
        let (events_tx, events) = mpsc::channel();
        let raster_pool = canvas_render::RasterPool::for_this_machine({
            let proxy = proxy.clone();
            move || proxy.wake_up()
        });
        let save_health: SaveHealth = Arc::new(Mutex::new(None));
        let wake_for_saver = {
            let proxy = proxy.clone();
            move || proxy.wake_up()
        };
        spawn_event_bridge(
            &runtime,
            Arc::clone(&state),
            config.project.clone(),
            events_tx,
            proxy,
        );

        let board = state.store.get(&config.project)?;
        let hub = state.hub(&config.project);
        let (agents, claims) = hub.agents_and_claims();
        let broadcasts = hub.recent_messages(MAX_BROADCASTS);
        let saver = spawn_saver(
            Arc::clone(&state),
            config.project.clone(),
            workspace.clone(),
            Arc::clone(&save_health),
            wake_for_saver,
        );
        tracing::info!(
            url = %server_url,
            project = %config.project,
            workspace = %workspace.display(),
            cards = board.cards.len(),
            "canvas ready: agents can connect"
        );

        Ok(Self {
            theme: Theme::for_mode(config.theme),
            board_name: boards_menu::board_name(&workspace, &config.project),
            boards_menu: None,
            config,
            runtime: Some(runtime),
            server: Some(server),
            state,
            server_url,
            workspace,
            events,
            saver,
            save_health,
            save_error: None,
            window: None,
            metal: None,
            server_board: board.clone(),
            save_base: board.clone(),
            board,
            pending_remote: None,
            history: History::new(BOARD_HISTORY_CAPACITY),
            undo_origin: Vec::new(),
            redo_origin: Vec::new(),
            interaction: CanvasInteraction::new(),
            manager: ArtboardManager::new(),
            gpu_artboards: canvas_render::ArtboardTextures::default(),
            details: canvas_render::ArtboardDetails::default(),
            raster_pool,
            board_dirty: true,
            agents,
            claims,
            broadcasts,
            broadcasts_dismissed_ms: 0,
            hud_targets: Vec::new(),
            toast: None,
            pdf_menu_open: false,
            pdf_selected_only: false,
            cursor: Point::default(),
            modifiers: ModifiersState::empty(),
            hud_press: None,
            minimap_drag: false,
            middle_pan: false,
            last_frame: None,
            frame_stats: serde_json::Value::Null,
            fps: 0.0,
            last_camera_motion: None,
            last_inline_click: None,
            card_editor: None,
            last_preview: Instant::now(),
            ime_enabled: false,
            clipboard: None,
            cursor_shown: CursorIcon::Default,
            next_tick: None,
            wants_home: false,
        })
    }

    /// `http://host:port` agents connect to.
    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    /// Whether this is the board kept as `project` in `data_dir`, shown from `folder`.
    pub(crate) fn shows(&self, folder: &Path, data_dir: &Path, project: &str) -> bool {
        self.workspace == folder
            && self.config.data_dir == data_dir
            && self.config.project == project
    }

    pub(crate) fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub(crate) fn board_name(&self) -> &str {
        &self.board_name
    }

    pub(crate) fn theme_mode(&self) -> ThemeMode {
        self.theme.mode
    }

    /// Whether the person asked for the home screen since the last call.
    pub(crate) fn take_wants_home(&mut self) -> bool {
        std::mem::take(&mut self.wants_home)
    }

    /// Puts the board in `window`: the first time framed whole, afterwards as it was left.
    pub(crate) fn enter(&mut self, stage: Stage, theme: ThemeMode, first: bool) {
        let Stage {
            window,
            metal,
            modifiers,
        } = stage;
        window.set_title(&format!("Napkin Canvas — {}", self.board_name));
        window.set_cursor(Cursor::Icon(CursorIcon::Default));
        self.cursor_shown = CursorIcon::Default;
        self.window = Some(window);
        self.metal = Some(metal);
        self.theme = Theme::for_mode(theme);
        self.set_modifiers(modifiers);
        self.last_frame = None;
        self.sync_manager();
        if first {
            let viewport = self.viewport();
            self.interaction.fit_all(&self.board, viewport);
        }
        self.request_redraw();
    }

    /// Hands the window over, with nothing half done: typed text is kept, menus are closed
    /// and no button or key counts as held. The board and its server go on running.
    pub(crate) fn leave(&mut self) -> Option<Stage> {
        self.commit_text();
        self.close_menus();
        self.hud_press = None;
        self.minimap_drag = false;
        self.middle_pan = false;
        let modifiers = self.modifiers;
        self.set_modifiers(ModifiersState::empty());
        self.interaction.set_space_held(false);
        self.sync_ime();
        Some(Stage {
            window: self.window.take()?,
            metal: self.metal.take()?,
            modifiers,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.board.cards.is_empty()
    }

    pub(crate) fn show_toast(&mut self, text: impl Into<String>) {
        self.toast(text);
    }

    fn set_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
        let primary = self.primary_modifier();
        self.interaction
            .set_modifiers(modifiers.shift_key(), primary, modifiers.alt_key());
    }

    /// Finishes whatever text is being typed, in an artboard or on the board.
    fn commit_text(&mut self) {
        if self.manager.inline_editor().is_some() {
            self.interaction.set_inline_editing(false);
            let selected = self.interaction.selected_element.clone();
            let active = self.interaction.active_artboard_id.clone();
            self.execute(vec![AppCommand::CommitInlineTextEdit], selected, active);
        }
        self.commit_card_text();
    }

    // -- small helpers ------------------------------------------------------------------------

    fn scale_factor(&self) -> f64 {
        self.window
            .as_ref()
            .map(|w| w.scale_factor())
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0)
    }

    /// Window size in logical points.
    fn viewport(&self) -> (f64, f64) {
        match &self.window {
            Some(window) => {
                let size = window.surface_size();
                let scale = self.scale_factor();
                (
                    f64::from(size.width) / scale,
                    f64::from(size.height) / scale,
                )
            }
            None => WINDOW_SIZE,
        }
    }

    fn logical(&self, position: PhysicalPosition<f64>) -> Point {
        let p: LogicalPosition<f64> = position.to_logical(self.scale_factor());
        Point::new(p.x, p.y)
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
        self.request_redraw();
    }

    fn primary_modifier(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.modifiers.meta_key()
        } else {
            self.modifiers.control_key()
        }
    }

    fn sync_manager(&mut self) {
        if std::mem::take(&mut self.board_dirty) {
            self.manager.sync_board_cards(&self.board, &self.workspace);
        }
    }

    /// Picks up what the saver thread reports. A failed save stays on screen until one goes
    /// through; the saver keeps retrying, so nothing typed or moved meanwhile is lost.
    fn sync_save_health(&mut self) {
        let now = self
            .save_health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if now == self.save_error {
            return;
        }
        let recovered = self.save_error.is_some() && now.is_none();
        self.save_error = now;
        if recovered {
            self.toast("Board saved");
            self.retry_failed_loads();
        }
        self.request_redraw();
    }

    /// Tries again every artboard and image that could not be read (after access to the
    /// folder came back, or the window was brought to the front again).
    fn retry_failed_loads(&mut self) {
        if self.manager.forget_failures() {
            self.board_dirty = true;
            self.request_redraw();
        }
    }

    /// The status pill: a passing toast, or the save failure for as long as it lasts.
    fn status_text(&self) -> Option<String> {
        match (&self.toast, &self.save_error) {
            (Some((text, _)), _) => Some(text.clone()),
            (None, Some(error)) => Some(format!("Not saved, retrying: {error}")),
            (None, None) => None,
        }
    }

    fn display_path(&self, file: &str) -> String {
        let path = Path::new(file);
        path.strip_prefix(&self.workspace)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    // -- server events ------------------------------------------------------------------------

    /// Applies every pending server event (agent board edits, artboard reloads, presence,
    /// broadcasts).
    fn drain_events(&mut self) {
        let mut reload: Vec<String> = Vec::new();
        let mut changed = false;
        while let Ok(event) = self.events.try_recv() {
            changed = true;
            match event {
                BoardEvent::Board { board, .. } => self.pending_remote = Some(board),
                BoardEvent::ArtboardReloaded { html_path, .. } => {
                    if !reload.contains(&html_path) {
                        reload.push(html_path);
                    }
                }
                BoardEvent::Presence { agents, claims, .. } => {
                    self.agents = agents;
                    self.claims = claims;
                }
                BoardEvent::Broadcast { message, .. } => {
                    self.broadcasts.push(message);
                    let extra = self.broadcasts.len().saturating_sub(MAX_BROADCASTS);
                    self.broadcasts.drain(..extra);
                }
                // Our own selection echoes; agents' pings carry nothing to draw.
                BoardEvent::Selection { .. } | BoardEvent::Ping { .. } => {}
            }
        }
        self.apply_remote_board();
        for raw in reload {
            if let Some(path) = resolve_source_path(&raw, &self.workspace) {
                self.sync_manager();
                self.manager.reload_path(&path, &self.board);
            }
        }
        if changed {
            self.request_redraw();
        }
    }

    /// Merges the latest board from the server into the local one (deferred while dragging so
    /// a drag never jumps).
    fn apply_remote_board(&mut self) {
        if self.interaction.drag.is_some() {
            return;
        }
        let Some(incoming) = self.pending_remote.take() else {
            return;
        };
        if incoming == self.server_board {
            return;
        }
        let merged = merge_board(&self.server_board, &self.board, &incoming);
        self.save_base = merge_board(&self.server_board, &self.save_base, &incoming);
        self.server_board = incoming;
        if merged == self.board {
            return;
        }
        self.board = merged;
        self.board_dirty = true;
        if let Some(open) = &self.card_editor
            && self.board.card(&open.editor.artboard_id).is_none()
        {
            self.card_editor = None;
            self.interaction.card_text_edit_closed();
        }
        self.fit_card_to_text();

        let mut cmds = Vec::new();
        if let Some(active) = self.interaction.active_artboard_id.clone()
            && self.board.card(&active).is_none()
        {
            self.manager.cancel_inline_edit();
            self.manager.set_pinned_artboard(None);
            self.interaction.set_inline_editing(false);
            cmds.extend(self.interaction.exit_artboard_edit());
            cmds.retain(|cmd| !matches!(cmd, AppCommand::CommitInlineTextEdit));
        }
        let board = &self.board;
        self.interaction
            .selected_cards
            .retain(|id| board.card(id).is_some());
        if self
            .interaction
            .hovered_card
            .as_ref()
            .is_some_and(|id| board.card(id).is_none())
        {
            self.interaction.hovered_card = None;
        }
        if !cmds.is_empty() {
            self.execute(cmds, None, None);
        }
    }

    fn save_board(&mut self) {
        self.board_dirty = true;
        let base = std::mem::replace(&mut self.save_base, self.board.clone());
        let job = SaveJob::Board {
            base,
            local: self.board.clone(),
        };
        if !self.saver.send(job) {
            tracing::error!("the board saver stopped; edits are not being saved");
        }
    }

    /// Tells agents an artboard source changed (after any app write).
    fn announce_write(&mut self, card_id: &str) {
        let Some(doc) = self.manager.doc(card_id) else {
            return;
        };
        let Some(path) = doc.path.clone() else {
            return;
        };
        let revision = doc.revision.clone();
        self.saver.send(SaveJob::ArtboardWritten { path, revision });
    }

    fn sync_selection(&mut self) {
        let selection = HumanSelection {
            card_ids: self.interaction.selected_cards.clone(),
            active_artboard_id: self.interaction.active_artboard_id.clone(),
            element: self.interaction.selected_element_pin(&self.board),
            updated_at_ms: 0,
        };
        self.state
            .hub(&self.config.project)
            .set_selection(selection);
    }

    // -- commands -------------------------------------------------------------------------------

    /// The text editor that has the keyboard: a note's, or else the artboard inline editor.
    fn text_editor(&self) -> Option<&InlineTextEditor> {
        self.card_editor
            .as_ref()
            .map(|open| &open.editor)
            .or_else(|| self.manager.inline_editor())
    }

    /// Applies an edit to whichever text editor has the keyboard.
    fn edit_text(&mut self, edit: impl FnOnce(&mut InlineTextEditor)) {
        match self.card_editor.as_mut() {
            Some(open) => {
                edit(&mut open.editor);
                reset_caret_blink();
                self.fit_card_to_text();
            }
            None => {
                self.manager.edit_inline(edit);
            }
        }
    }

    fn begin_card_text(&mut self, card_id: &str) {
        self.commit_card_text();
        let Some(card) = self.board.card(card_id) else {
            return;
        };
        let text = card.text.clone().unwrap_or_default();
        self.card_editor = Some(CardTextEditor {
            type_size: (card.kind == CardKind::Text).then(|| text_card_font_size(card, &text)),
            editor: InlineTextEditor::plain(card_id, text),
            size_before: (card.w, card.h),
        });
        self.interaction.editing_card = Some(card_id.to_string());
        self.last_inline_click = None;
        reset_caret_blink();
    }

    /// Grows the edited card so every typed line shows. The board is not saved here; the
    /// height is saved with the text when the editor closes.
    fn fit_card_to_text(&mut self) {
        let Some(open) = &self.card_editor else {
            return;
        };
        let text = open.editor.display_text();
        if let Some(card) = self.board.card_mut(&open.editor.artboard_id) {
            match open.type_size {
                Some(size) => (card.w, card.h) = text_card_fit(&text, size),
                None => {
                    let fitted = NoteTextLayout::new(card, &text).fitted_height(card);
                    card.h = fitted.max(open.size_before.1);
                }
            }
        }
    }

    /// Closes the card text editor with the card as it was before typing. A text card that
    /// has no text is removed: nothing would show where it is.
    fn close_card_text(&mut self, open: &CardTextEditor) {
        self.interaction.card_text_edit_closed();
        let id = open.editor.artboard_id.clone();
        let Some(card) = self.board.card_mut(&id) else {
            return;
        };
        (card.w, card.h) = open.size_before;
        if card.kind == CardKind::Text && card.text.as_deref().is_none_or(str::is_empty) {
            self.remove_card(&id);
            self.save_board();
        }
    }

    fn remove_card(&mut self, id: &str) {
        self.board.delete_cards(&[id.to_string()], None);
        self.interaction.selected_cards.retain(|sel| sel != id);
    }

    /// Closes the card text editor and, if the text changed, puts it in the card as one
    /// undoable step and saves the board.
    fn commit_card_text(&mut self) {
        let Some(mut open) = self.card_editor.take() else {
            return;
        };
        open.editor.commit_preedit();
        let id = open.editor.artboard_id.clone();
        let typed = open.editor.buffer.trim_end().to_string();
        let text = (!typed.is_empty()).then(|| typed.clone());
        if self.board.card(&id).is_none_or(|card| card.text == text) {
            self.close_card_text(&open);
            return;
        }
        self.interaction.card_text_edit_closed();
        let mut before = self.board.clone();
        if let Some(card) = before.card_mut(&id) {
            (card.w, card.h) = open.size_before;
        }
        // A note pinned to an element and left with nothing but its tag asks for nothing.
        let empty_pin = self
            .board
            .card(&id)
            .is_some_and(|card| card.pin.is_some() && card.kind.is_tagged())
            && canvas_model::only_tags(&typed);
        if (text.is_none() && open.type_size.is_some()) || empty_pin {
            // A text card emptied of its text is deleted.
            self.remove_card(&id);
        } else if let Some(card) = self.board.card_mut(&id) {
            match open.type_size {
                Some(size) => (card.w, card.h) = text_card_fit(&typed, size),
                None => {
                    let fitted = NoteTextLayout::new(card, &typed).fitted_height(card);
                    card.h = fitted.max(open.size_before.1);
                }
            }
            card.text = text;
        }
        self.history.push(before);
        self.record_undo_origin(UndoOrigin::Board);
        self.save_board();
    }

    /// A click (or a drag, with `extend`) in the text of the card being edited. A second
    /// click in the same place selects the word, a third everything.
    fn place_card_caret(&mut self, at: Point, extend: bool) {
        let clicks = if extend {
            self.last_inline_click = None;
            1
        } else {
            let now = Instant::now();
            let here = self.cursor;
            let next = match self.last_inline_click {
                Some((when, prev, count))
                    if now.saturating_duration_since(when) <= Duration::from_millis(400)
                        && (here.x - prev.x).hypot(here.y - prev.y) < 5.0 =>
                {
                    (count % 3) + 1
                }
                _ => 1,
            };
            self.last_inline_click = Some((now, here, next));
            next
        };
        let Some(open) = self.card_editor.as_mut() else {
            return;
        };
        let Some(card) = self.board.card(&open.editor.artboard_id) else {
            return;
        };
        open.editor.commit_preedit();
        let offset = NoteTextLayout::new(card, &open.editor.buffer).offset_at(at);
        match clicks {
            2 => open.editor.select_word_at(offset),
            3 => open.editor.select_all(),
            _ => open.editor.set_cursor(offset, extend),
        }
        reset_caret_blink();
    }

    /// Moves the card text caret up or down by wrapped lines.
    fn move_card_caret_rows(&mut self, rows: i32, extend: bool) {
        let Some(open) = self.card_editor.as_mut() else {
            return;
        };
        let Some(card) = self.board.card(&open.editor.artboard_id) else {
            return;
        };
        open.editor.commit_preedit();
        let layout = NoteTextLayout::new(card, &open.editor.buffer);
        let offset = layout.offset_rows_from(open.editor.cursor, rows);
        open.editor.set_cursor(offset, extend);
        reset_caret_blink();
    }

    fn record_undo_origin(&mut self, origin: UndoOrigin) {
        self.undo_origin.push(origin);
        if self.undo_origin.len() > BOARD_HISTORY_CAPACITY * 2 {
            self.undo_origin.remove(0);
        }
        self.redo_origin.clear();
    }

    fn is_fast_camera(&self, now: Instant) -> bool {
        self.interaction.is_animating()
            || self
                .last_camera_motion
                .is_some_and(|at| now.saturating_duration_since(at) < FAST_CAMERA_SETTLE)
    }

    /// Runs one interaction call against the board and executes the commands it emits.
    fn dispatch(
        &mut self,
        call: impl FnOnce(&mut CanvasInteraction, &mut Board, &mut History<Board>) -> Vec<AppCommand>,
    ) {
        let selected = self.interaction.selected_element.clone();
        let active = self.interaction.active_artboard_id.clone();
        let cam_before = self.interaction.camera;
        let cmds = call(&mut self.interaction, &mut self.board, &mut self.history);
        if self.interaction.camera != cam_before {
            self.last_camera_motion = Some(Instant::now());
        }
        if cmds.iter().any(|c| matches!(c, AppCommand::SaveBoard))
            && !cmds
                .iter()
                .any(|c| matches!(c, AppCommand::Undo | AppCommand::Redo))
        {
            self.record_undo_origin(UndoOrigin::Board);
        }
        self.execute(cmds, selected, active);
    }

    /// Executes commands (and those they trigger) in order. `selected` / `active` are the
    /// element selection and edited artboard from just before the interaction call (a delete
    /// clears the selection before the command runs).
    fn execute(
        &mut self,
        cmds: Vec<AppCommand>,
        selected: Option<ElementHit>,
        active: Option<String>,
    ) {
        let mut queue: VecDeque<AppCommand> = cmds.into();
        while let Some(cmd) = queue.pop_front() {
            self.run_command(cmd, &selected, &active, &mut queue);
        }
        self.manager.end_undo_group();
        self.sync_ime();
        self.update_cursor();
        self.request_redraw();
    }

    /// The artboard being edited, else the one edited before the interaction call.
    fn active_card_id(&self, before: &Option<String>) -> Option<String> {
        self.interaction
            .active_artboard_id
            .clone()
            .or_else(|| before.clone())
    }

    fn run_command(
        &mut self,
        cmd: AppCommand,
        selected: &Option<ElementHit>,
        active: &Option<String>,
        queue: &mut VecDeque<AppCommand>,
    ) {
        match cmd {
            AppCommand::SaveBoard => self.save_board(),
            AppCommand::PushUndo => {
                if let Some(id) = self.active_card_id(active) {
                    self.manager.begin_undo_group(&id);
                }
            }
            AppCommand::Undo => self.step_html_history(true, queue),
            AppCommand::Redo => self.step_html_history(false, queue),
            AppCommand::EnterArtboardEdit(card_id) => {
                self.manager.set_pinned_artboard(Some(&card_id));
                self.board_dirty |= self.manager.doc_path(&card_id).is_none();
                self.sync_manager();
                self.manager.ensure_doc(&card_id);
                if let Some(error) = self.manager.load_error(&card_id) {
                    let message = format!("Cannot open this artboard: {error}");
                    self.toast(message);
                }
            }
            AppCommand::ExitArtboardEdit => {
                if self.manager.inline_editor().is_some() {
                    self.commit_inline(queue);
                }
                self.manager.set_pinned_artboard(None);
            }
            AppCommand::InspectArtboardHover {
                card_id,
                artboard_pt,
            } => {
                let hit = self.manager.hit_test(&card_id, artboard_pt);
                self.interaction.set_hovered_element(hit);
            }
            AppCommand::SelectArtboardElement {
                card_id,
                artboard_pt,
            } => {
                let hit = self.manager.hit_test(&card_id, artboard_pt);
                queue.extend(self.interaction.set_selected_element(hit));
            }
            AppCommand::BeginInlineTextEdit { card_id, element } => {
                let ok = self.manager.begin_inline_edit(&card_id, &element);
                if ok {
                    reset_caret_blink();
                    self.last_inline_click = None;
                }
                if ok && self.interaction.selected_element.is_none() {
                    queue.extend(self.interaction.set_selected_element(Some(element)));
                }
                self.interaction.set_inline_editing(ok);
                if !ok {
                    self.toast("This element has no directly editable text");
                }
            }
            AppCommand::CommitInlineTextEdit => self.commit_inline(queue),
            AppCommand::BeginCardTextEdit(card_id) => self.begin_card_text(&card_id),
            AppCommand::CommitCardTextEdit => self.commit_card_text(),
            AppCommand::CancelCardTextEdit => {
                if let Some(open) = self.card_editor.take() {
                    self.close_card_text(&open);
                }
            }
            AppCommand::PlaceCardCaret { at, extend } => self.place_card_caret(at, extend),
            AppCommand::CancelInlineTextEdit => {
                self.manager.cancel_inline_edit();
                self.interaction.set_inline_editing(false);
            }
            AppCommand::PlaceInlineCaret {
                artboard_pt,
                extend,
                ..
            } => {
                let styles = self.inline_styles();
                let clicks = if extend {
                    self.last_inline_click = None;
                    1
                } else {
                    let now = Instant::now();
                    let next = match self.last_inline_click {
                        Some((at, prev, count))
                            if now.saturating_duration_since(at) <= Duration::from_millis(400)
                                && (artboard_pt.x - prev.x).hypot(artboard_pt.y - prev.y)
                                    < 18.0 =>
                        {
                            (count % 3) + 1
                        }
                        _ => 1,
                    };
                    self.last_inline_click = Some((now, artboard_pt, next));
                    next
                };
                match clicks {
                    2 => {
                        self.manager
                            .select_inline_word_at(artboard_pt, styles.as_ref());
                    }
                    3 => {
                        self.manager.edit_inline(|e| e.select_all());
                    }
                    _ => {
                        self.manager
                            .place_inline_caret(artboard_pt, extend, styles.as_ref());
                    }
                }
            }
            AppCommand::PatchElementNudge {
                card_id,
                selector,
                dx,
                dy,
            } => self.patch_source(
                &card_id,
                StylePatch {
                    selector: Some(selector),
                    nudge: Some([dx, dy]),
                    ..StylePatch::default()
                },
            ),
            AppCommand::PatchElementResize {
                card_id,
                selector,
                w,
                h,
            } => self.patch_source(
                &card_id,
                StylePatch {
                    selector: Some(selector),
                    resize: Some([w, h]),
                    ..StylePatch::default()
                },
            ),
            AppCommand::PatchElementStyle {
                card_id,
                selector,
                prop,
                value,
            } => self.patch_source(
                &card_id,
                StylePatch {
                    selector: Some(selector),
                    styles: Some(BTreeMap::from([(prop, value)])),
                    ..StylePatch::default()
                },
            ),
            AppCommand::HideSelectedElement => {
                let element = self
                    .interaction
                    .selected_element
                    .clone()
                    .or_else(|| selected.clone());
                if let (Some(card_id), Some(element)) = (self.active_card_id(active), element) {
                    self.patch_source(
                        &card_id,
                        StylePatch {
                            selector: Some(element.selector),
                            visible: Some(false),
                            ..StylePatch::default()
                        },
                    );
                }
            }
            AppCommand::DeleteSelectedElement => {
                let element = selected
                    .clone()
                    .or_else(|| self.interaction.selected_element.clone());
                if let (Some(card_id), Some(element)) = (self.active_card_id(active), element) {
                    self.patch_source(
                        &card_id,
                        StylePatch {
                            selector: Some(element.selector),
                            delete: Some(true),
                            ..StylePatch::default()
                        },
                    );
                    self.interaction.hovered_element = None;
                    if self.interaction.selected_element.is_some() {
                        queue.extend(self.interaction.set_selected_element(None));
                    }
                }
            }
            AppCommand::CopyElementRef(pin) => self.copy_element_ref(&pin),
            AppCommand::PinAgentMention(pin) => self.pin_agent_mention(pin),
            AppCommand::ExportPdf => {
                self.pdf_menu_open = !self.pdf_menu_open;
                if self.pdf_menu_open {
                    self.pdf_selected_only = false;
                }
                self.request_redraw();
            }
            AppCommand::ToggleTheme => {
                self.theme = Theme::for_mode(self.theme.mode.toggled());
            }
            AppCommand::FitAll | AppCommand::FitSelection | AppCommand::ResetZoom => {}
            AppCommand::SyncSelectionToServer => self.sync_selection(),
        }
    }

    fn patch_source(&mut self, card_id: &str, patch: StylePatch) {
        let delete = patch.delete == Some(true);
        let result = self
            .manager
            .apply_patch(card_id, &patch, Some(&self.state.guard));
        match result {
            Ok(Some((_, element))) => {
                if !delete
                    && let Some(selected) = &mut self.interaction.selected_element
                    && selected.selector == element.selector
                {
                    *selected = element;
                }
                self.interaction.hovered_element = None;
                self.record_undo_origin(UndoOrigin::Html(card_id.to_string()));
                self.announce_write(card_id);
            }
            Ok(None) => {}
            Err(error) => self.toast(format!("Edit not applied: {error}")),
        }
    }

    fn commit_inline(&mut self, queue: &mut VecDeque<AppCommand>) {
        let result = self.manager.commit_inline_edit(Some(&self.state.guard));
        self.interaction.set_inline_editing(false);
        match result {
            Ok(Some((card_id, _))) => {
                self.record_undo_origin(UndoOrigin::Html(card_id.clone()));
                self.announce_write(&card_id);
                self.refresh_selected_element(&card_id, queue);
            }
            Ok(None) => {}
            Err(error) => self.toast(format!("Text edit not saved: {error}")),
        }
    }

    fn pick_html_history_card(&self, undo: bool) -> Option<String> {
        let has = |id: &str| {
            if undo {
                self.manager.can_undo(id)
            } else {
                self.manager.can_redo(id)
            }
        };
        if let Some(id) = self.interaction.active_artboard_id.as_deref() {
            return Some(id.to_string());
        }
        if self.interaction.selected_cards.len() == 1 {
            let id = &self.interaction.selected_cards[0];
            if has(id) {
                return Some(id.clone());
            }
        }
        let stack = if undo {
            &self.undo_origin
        } else {
            &self.redo_origin
        };
        stack.iter().rev().find_map(|entry| match entry {
            UndoOrigin::Html(id) if has(id) => Some(id.clone()),
            _ => None,
        })
    }

    fn step_html_history(&mut self, undo: bool, queue: &mut VecDeque<AppCommand>) {
        let Some(card_id) = self.pick_html_history_card(undo) else {
            return;
        };
        self.step_html_history_for(&card_id, undo, queue);
    }

    fn step_html_history_for(
        &mut self,
        card_id: &str,
        undo: bool,
        queue: &mut VecDeque<AppCommand>,
    ) {
        let guard = &self.state.guard;
        let result = if undo {
            self.manager.undo_html(card_id, Some(guard))
        } else {
            self.manager.redo_html(card_id, Some(guard))
        };
        match result {
            Ok(true) => {
                let (from, to) = if undo {
                    (&mut self.undo_origin, &mut self.redo_origin)
                } else {
                    (&mut self.redo_origin, &mut self.undo_origin)
                };
                transfer_undo_origin(from, to, &UndoOrigin::Html(card_id.to_string()));
                self.interaction.set_inline_editing(false);
                self.announce_write(card_id);
                if self.interaction.active_artboard_id.as_deref() == Some(card_id) {
                    self.refresh_selected_element(card_id, queue);
                }
                let verb = if undo { "Undo" } else { "Redo" };
                let label = self
                    .board
                    .card(card_id)
                    .and_then(|c| c.code.as_deref().or(c.title.as_deref()))
                    .map(|s| format!("{verb} in {s}"))
                    .unwrap_or_else(|| verb.to_string());
                self.toast(label);
            }
            Ok(false) => {
                if self.interaction.active_artboard_id.is_some() {
                    self.toast(if undo {
                        "Nothing to undo in this artboard"
                    } else {
                        "Nothing to redo in this artboard"
                    });
                }
            }
            Err(error) => self.toast(format!("Undo failed: {error}")),
        }
    }

    /// Re-resolves the selected element after its source changed (it may have moved or gone).
    fn refresh_selected_element(&mut self, card_id: &str, queue: &mut VecDeque<AppCommand>) {
        self.interaction.hovered_element = None;
        let Some(selector) = self
            .interaction
            .selected_element
            .as_ref()
            .map(|el| el.selector.clone())
        else {
            return;
        };
        match self.manager.find_element(card_id, &selector) {
            Some(element) => self.interaction.selected_element = Some(element),
            None => queue.extend(self.interaction.set_selected_element(None)),
        }
    }

    /// Computed CSS styles of the element being edited inline (for caret & word hit-testing).
    fn inline_styles(&self) -> Option<BTreeMap<String, String>> {
        let editor = self.manager.inline_editor()?;
        self.interaction
            .selected_element
            .as_ref()
            .filter(|el| el.selector == editor.selector)
            .map(|el| el.styles.clone())
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            match arboard::Clipboard::new() {
                Ok(clipboard) => self.clipboard = Some(clipboard),
                Err(error) => {
                    tracing::warn!(%error, "clipboard unavailable");
                    return None;
                }
            }
        }
        self.clipboard.as_mut()
    }

    fn set_clipboard(&mut self, text: String) -> Result<(), AppError> {
        let clipboard = self
            .clipboard()
            .ok_or_else(|| AppError::Clipboard("the clipboard is unavailable".into()))?;
        clipboard
            .set_text(text)
            .map_err(|error| AppError::Clipboard(error.to_string()))
    }

    fn clipboard_text(&mut self) -> Option<String> {
        self.clipboard()?.get_text().ok()
    }

    fn copy_element_ref(&mut self, pin: &ElementPin) {
        let text = format!(
            "{}:{} ({})",
            self.display_path(&pin.file),
            pin.line,
            pin.selector
        );
        match self.set_clipboard(text.clone()) {
            Ok(()) => self.toast(format!("Copied {text}")),
            Err(error) => self.toast(format!("Copy failed: {error}")),
        }
    }

    /// Drops an `@agent` note beside the artboard, pinned to the selected element and wired
    /// from the artboard; saving it wakes every agent waiting on `mention.wait`.
    fn pin_agent_mention(&mut self, pin: ElementPin) {
        let before = self.board.clone();
        let mut input = CardAddInput::new(CardKind::Note).with_text("@agent ");
        input.pin = Some(pin.clone());
        input.after = Some(pin.artboard_id.clone());
        // By the element when there is room on some side of its artboard; otherwise in the
        // column right of it, as any card that follows another.
        if let Some(host) = self.board.card(&pin.artboard_id) {
            let part = canvas_render::element_world_rect(host, pin.rect);
            let size = canvas_model::DEFAULT_CARD_SIZE;
            if let Some(at) = canvas_model::near_part(&self.board, host, part, size) {
                (input.x, input.y) = (Some(at.x), Some(at.y));
            }
        }
        match self.board.add_card(input, None) {
            Ok(note) => {
                self.history.push(before);
                self.record_undo_origin(UndoOrigin::Board);
                self.save_board();
                // The note is ready to be typed into, and in view: zoomed in on an element,
                // even the place next to its artboard is usually off screen. Agents are not
                // handed the note until it says something (`canvas_model::mentions`).
                let (vw, vh) = self.viewport();
                let camera = self.interaction.camera;
                self.interaction.camera = canvas_model::widened(camera, vw, vh, note.rect())
                    .unwrap_or_else(|| {
                        canvas_model::nudged(camera, vw, vh, note.rect(), 70.0, 110.0, 28.0)
                    });
                self.last_camera_motion = Some(Instant::now());
                self.begin_card_text(&note.id);
                let at = format!("{}:{}", self.display_path(&pin.file), pin.line);
                self.toast(format!(
                    "Pinned to {at}. Type what to change, then click away."
                ));
            }
            Err(error) => self.toast(format!("Cannot pin a note: {error}")),
        }
    }

    fn selected_artboard_ids(&self) -> Vec<String> {
        if let Some(active) = &self.interaction.active_artboard_id {
            if self
                .board
                .card(active)
                .is_some_and(|c| c.kind == canvas_model::CardKind::Artboard)
            {
                return vec![active.clone()];
            }
            return Vec::new();
        }
        let mut ids: Vec<String> = self
            .interaction
            .selected_cards
            .iter()
            .filter(|id| {
                self.board
                    .card(id)
                    .is_some_and(|c| c.kind == canvas_model::CardKind::Artboard)
            })
            .cloned()
            .collect();
        ids.sort_by(|a, b| {
            let ca = self.board.card(a);
            let cb = self.board.card(b);
            let ka = ca.map_or((u32::MAX, 0.0, 0.0), |c| {
                (c.order.unwrap_or(u32::MAX), c.y, c.x)
            });
            let kb = cb.map_or((u32::MAX, 0.0, 0.0), |c| {
                (c.order.unwrap_or(u32::MAX), c.y, c.x)
            });
            ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
        });
        ids
    }

    fn export_pdf_with(&mut self, compression: PdfCompression) {
        self.pdf_menu_open = false;
        let selected = if self.pdf_selected_only {
            self.selected_artboard_ids()
        } else {
            Vec::new()
        };
        let suffix = match compression {
            PdfCompression::Original => "",
            PdfCompression::Lossless => "-lossless",
            PdfCompression::Share => "-share",
        };
        let file_name = if selected.len() == 1 {
            format!("slide-export{suffix}.pdf")
        } else if suffix.is_empty() {
            EXPORT_FILE_NAME.to_owned()
        } else {
            format!("deck-export{suffix}.pdf")
        };
        let out = self.workspace.join(&file_name);
        self.sync_manager();
        let filter = (!selected.is_empty()).then_some(selected.as_slice());
        match self
            .manager
            .export_deck_pdf_with(&self.board, filter, &out, compression)
        {
            Ok(pages) => {
                let noun = if pages == 1 { "page" } else { "pages" };
                let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                let size = format_bytes(bytes);
                self.toast(format!(
                    "Exported {pages} {noun} ({}, {size}) → {file_name}",
                    compression.label()
                ));
            }
            Err(error) => self.toast(format!("PDF export failed: {error}")),
        }
    }

    // -- board menu ------------------------------------------------------------------------------

    /// Closes whichever menu is open. Returns whether one was.
    fn close_menus(&mut self) -> bool {
        let was_open = self.pdf_menu_open || self.boards_menu.is_some();
        self.pdf_menu_open = false;
        self.boards_menu = None;
        if was_open {
            self.request_redraw();
        }
        was_open
    }

    fn toggle_boards_menu(&mut self) {
        self.boards_menu = match self.boards_menu {
            Some(_) => None,
            // Read when it opens, so a board opened a moment ago in another window is there.
            None => Some(boards_menu::load(
                &self.workspace,
                &self.server_url,
                canvas_model::BoardList::for_user().as_ref(),
                now_ms(),
            )),
        };
    }

    fn reveal_board_folder(&mut self) {
        self.boards_menu = None;
        if let Err(error) = boards_menu::reveal_command(&self.workspace)
            .spawn()
            .and_then(reap)
        {
            self.toast(format!("Could not show the folder: {error}"));
        }
    }

    fn copy_board_folder(&mut self) {
        self.boards_menu = None;
        let path = self.workspace.display().to_string();
        match self.set_clipboard(path.clone()) {
            Ok(()) => self.toast(format!("Copied {path}")),
            Err(error) => self.toast(format!("Copy failed: {error}")),
        }
    }

    /// Opens the board in row `index` of the board menu in a window of its own.
    fn open_other_board(&mut self, index: usize) {
        let Some(menu) = self.boards_menu.take() else {
            return;
        };
        let Some(board) = menu.others.get(index) else {
            return;
        };
        let name = board.name();
        let opened = std::env::current_exe().and_then(|exe| {
            boards_menu::open_command(&exe, board, self.theme.mode)
                .spawn()
                .and_then(reap)
        });
        match opened {
            Ok(()) => self.toast(format!("Opening {name} in a new window")),
            Err(error) => self.toast(format!("Could not open {name}: {error}")),
        }
    }

    // -- HUD -------------------------------------------------------------------------------------

    fn on_hud_click(&mut self, id: &str, pt: Point) {
        let viewport = self.viewport();
        if self.pdf_menu_open && id != HUD_EXPORT_PDF && !id.starts_with(HUD_PDF_MENU) {
            self.pdf_menu_open = false;
            self.request_redraw();
        }
        if self.boards_menu.is_some() && !id.starts_with(HUD_BOARDS) {
            self.boards_menu = None;
            self.request_redraw();
        }
        match id {
            HUD_BOARDS => self.toggle_boards_menu(),
            HUD_BOARDS_MENU => {}
            HUD_BOARDS_HOME => self.wants_home = true,
            HUD_BOARDS_REVEAL => self.reveal_board_folder(),
            HUD_BOARDS_COPY => self.copy_board_folder(),
            HUD_EXPORT_PDF => self.execute(vec![AppCommand::ExportPdf], None, None),
            HUD_PDF_MENU => {}
            HUD_PDF_SCOPE_ALL => {
                self.pdf_selected_only = false;
                self.request_redraw();
            }
            HUD_PDF_SCOPE_SELECTED => {
                self.pdf_selected_only = true;
                self.request_redraw();
            }
            HUD_PDF_MODE_ORIGINAL => self.export_pdf_with(PdfCompression::Original),
            HUD_PDF_MODE_LOSSLESS => self.export_pdf_with(PdfCompression::Lossless),
            HUD_PDF_MODE_SHARE => self.export_pdf_with(PdfCompression::Share),
            HUD_THEME_TOGGLE => self.execute(vec![AppCommand::ToggleTheme], None, None),
            HUD_ZOOM_OUT => self.interaction.zoom_by(1.0 / KEY_ZOOM_STEP, viewport),
            HUD_ZOOM_IN => self.interaction.zoom_by(KEY_ZOOM_STEP, viewport),
            HUD_ZOOM_RESET => self.interaction.reset_zoom(&self.board, viewport),
            HUD_ZOOM_FIT => self.interaction.fit_all(&self.board, viewport),
            HUD_MINIMAP => {
                self.minimap_drag = true;
                self.center_on_minimap(pt);
            }
            HUD_EXIT_EDIT => self.dispatch(|i, _, _| i.exit_artboard_edit()),
            HUD_INSPECTOR_EDIT_TEXT => {
                if let (Some(card_id), Some(element)) = (
                    self.interaction.active_artboard_id.clone(),
                    self.interaction.selected_element.clone(),
                ) && element.editable_text
                {
                    self.execute(
                        vec![AppCommand::BeginInlineTextEdit { card_id, element }],
                        None,
                        None,
                    );
                }
            }
            HUD_INSPECTOR_FONT_SMALLER => self.step_font(false),
            HUD_INSPECTOR_FONT_LARGER => self.step_font(true),
            HUD_INSPECTOR_HIDE => {
                if self.interaction.selected_element.is_some() {
                    let selected = self.interaction.selected_element.clone();
                    let active = self.interaction.active_artboard_id.clone();
                    self.execute(
                        vec![AppCommand::PushUndo, AppCommand::HideSelectedElement],
                        selected,
                        active,
                    );
                }
            }
            HUD_INSPECTOR_COPY_LOCATION => {
                if let Some(pin) = self.interaction.selected_element_pin(&self.board) {
                    self.execute(vec![AppCommand::CopyElementRef(pin)], None, None);
                }
            }
            HUD_INSPECTOR_PIN_AGENT => {
                if let Some(pin) = self.interaction.selected_element_pin(&self.board) {
                    self.execute(vec![AppCommand::PinAgentMention(pin)], None, None);
                }
            }
            HUD_INSPECTOR => {}
            HUD_TOAST => {
                self.toast = None;
                self.broadcasts_dismissed_ms = now_ms();
            }
            _ => {
                if let Some(index) = id.strip_prefix(HUD_BOARDS_OPEN_PREFIX) {
                    if let Ok(index) = index.parse() {
                        self.open_other_board(index);
                    }
                } else if let Some(name) = id.strip_prefix(HUD_AGENT_PREFIX) {
                    self.focus_agent(name);
                } else if let Some(color) = hud_ink_color(id) {
                    if self.interaction.tool == ToolMode::Select {
                        self.dispatch(|i, board, history| {
                            i.recolor_selection(color, board, history)
                        });
                    } else {
                        self.interaction.set_tool_color(color);
                    }
                } else if let Some(figure) = hud_figure(id) {
                    self.interaction.shape_figure = figure;
                } else if let Some(tool) = ActiveTool::from_hit_id(id) {
                    self.dispatch(|i, _, _| i.set_tool(tool_mode(tool)));
                }
            }
        }
        self.request_redraw();
    }

    /// `A-` / `A+` in the inspector.
    fn step_font(&mut self, larger: bool) {
        let (Some(card_id), Some(element)) = (
            self.interaction.active_artboard_id.clone(),
            self.interaction.selected_element.clone(),
        ) else {
            return;
        };
        let value = stepped_font_size(element.styles.get("font-size").map(String::as_str), larger);
        if let Some(selected) = &mut self.interaction.selected_element {
            selected
                .styles
                .insert("font-size".to_string(), value.clone());
        }
        self.execute(
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementStyle {
                    card_id,
                    selector: element.selector,
                    prop: "font-size".to_string(),
                    value: Some(value),
                },
            ],
            None,
            None,
        );
    }

    /// Clicking an agent avatar frames the card it is working on.
    fn focus_agent(&mut self, name: &str) {
        let Some(agent) = self.agents.iter().find(|a| a.name == name).cloned() else {
            return;
        };
        let viewport = self.viewport();
        if let Some(card_id) = agent.card_id.filter(|id| self.board.card(id).is_some())
            && self.interaction.active_artboard_id.is_none()
        {
            self.interaction.selected_cards = vec![card_id];
            self.interaction.fit_selection(&self.board, viewport);
            self.sync_selection();
        }
        let status = canvas_render::status_label(agent.status);
        let note = agent.note.map(|n| format!(": {n}")).unwrap_or_default();
        self.toast(format!("{name} is {status}{note}"));
    }

    fn center_on_minimap(&mut self, pt: Point) {
        let (vw, vh) = self.viewport();
        let Some(projection) =
            minimap_projection(&self.board, self.interaction.camera, (vw as f32, vh as f32))
        else {
            return;
        };
        let world = projection.to_world(pt);
        let camera = &mut self.interaction.camera;
        camera.x = vw / 2.0 - world.x * camera.z;
        camera.y = vh / 2.0 - world.y * camera.z;
        self.interaction.velocity = Point::default();
        self.last_camera_motion = Some(Instant::now());
        self.request_redraw();
    }

    // -- pointer -------------------------------------------------------------------------------

    fn on_pointer_moved(&mut self, pt: Point) {
        self.cursor = pt;
        if self.minimap_drag {
            self.center_on_minimap(pt);
            return;
        }
        if self.hud_press.is_some() {
            return;
        }
        let now = Instant::now();
        let hov_card_before = self.interaction.hovered_card.clone();
        let drag_before = self.interaction.drag.is_some();
        let cam_before = self.interaction.camera;
        let selected = self.interaction.selected_element.clone();
        let active = self.interaction.active_artboard_id.clone();
        let cmds = self.interaction.on_pointer_move(pt, &mut self.board);
        let moved_cam = self.interaction.camera != cam_before;
        if moved_cam {
            self.last_camera_motion = Some(now);
        }
        let fast = self.is_fast_camera(now);
        // Skip DOM hover hit-testing while actively scrolling/zooming so gestures stay jitter-free.
        let cmds: Vec<AppCommand> = if fast {
            cmds.into_iter()
                .filter(|c| !matches!(c, AppCommand::InspectArtboardHover { .. }))
                .collect()
        } else {
            cmds
        };
        let visual_changed = !cmds.is_empty()
            || moved_cam
            || drag_before
            || self.interaction.drag.is_some()
            || self.interaction.hovered_card != hov_card_before
            || self.interaction.marquee_rect().is_some();
        if !cmds.is_empty() {
            self.execute(cmds, selected, active);
        } else if visual_changed {
            self.update_cursor();
            self.request_redraw();
        } else {
            self.update_cursor();
        }
    }

    fn on_pointer_pressed(&mut self, pt: Point) {
        self.cursor = pt;
        if self.interaction.drag.is_none()
            && let Some(id) = hud_hit_test(&self.hud_targets, pt).map(|t| t.id.clone())
        {
            self.hud_press = Some(id.clone());
            self.on_hud_click(&id, pt);
            return;
        }
        self.close_menus();
        self.dispatch(|i, board, history| i.on_pointer_down(pt, board, history));
    }

    fn on_pointer_released(&mut self, pt: Point) {
        self.cursor = pt;
        if self.hud_press.take().is_some() {
            self.minimap_drag = false;
            return;
        }
        self.dispatch(|i, board, history| i.on_pointer_up(pt, board, history));
        self.apply_remote_board();
    }

    fn update_cursor(&mut self) {
        let over_hud = self.interaction.drag.is_none()
            && hud_hit_test(&self.hud_targets, self.cursor).is_some();
        let icon = if over_hud {
            CursorIcon::Pointer
        } else {
            cursor_icon(self.interaction.cursor_hint())
        };
        if icon != self.cursor_shown
            && let Some(window) = &self.window
        {
            window.set_cursor(Cursor::Icon(icon));
            self.cursor_shown = icon;
        }
    }

    // -- keyboard -------------------------------------------------------------------------------

    fn on_key(&mut self, event: KeyEvent) {
        let pressed = event.state == ElementState::Pressed;
        let is_space = matches!(&event.logical_key, Key::Character(c) if c.as_str() == " ");
        let primary = self.primary_modifier();
        let shift = self.modifiers.shift_key();
        let alt = self.modifiers.alt_key();

        if pressed && primary && !shift && !alt && shortcut_key(&event) == "o" {
            self.wants_home = true;
            return;
        }
        if self.text_editor().is_some() {
            if pressed {
                self.on_editor_key(&event, primary, shift, alt);
            }
            return;
        }
        if is_space && !primary {
            if !pressed || !event.repeat {
                self.interaction.set_space_held(pressed);
                self.update_cursor();
                self.request_redraw();
            }
            return;
        }
        if !pressed {
            return;
        }
        let key = shortcut_key(&event);
        if key == "Escape" && self.close_menus() {
            return;
        }
        if key.is_empty() {
            return;
        }
        // Unified undo/redo in Board mode: honor recency when an artboard HTML edit happened more
        // recently than any board card edit, and avoid recording the undo itself as a new step.
        let is_undo = primary && key == "z" && !shift;
        let is_redo = primary && ((key == "z" && shift) || key == "y");
        if (is_undo || is_redo) && self.interaction.active_artboard_id.is_none() {
            loop {
                let top = if is_undo {
                    self.undo_origin.last().cloned()
                } else {
                    self.redo_origin.last().cloned()
                };
                match top {
                    Some(UndoOrigin::Html(card_id)) => {
                        let can = if is_undo {
                            self.manager.can_undo(&card_id)
                        } else {
                            self.manager.can_redo(&card_id)
                        };
                        if can {
                            let mut queue = VecDeque::new();
                            self.step_html_history_for(&card_id, is_undo, &mut queue);
                            self.execute(queue.into(), None, None);
                            return;
                        }
                        if is_undo {
                            self.undo_origin.pop();
                        } else {
                            self.redo_origin.pop();
                        }
                    }
                    Some(UndoOrigin::Board) => {
                        let can_board = if is_undo {
                            self.history.can_undo()
                        } else {
                            self.history.can_redo()
                        };
                        if can_board {
                            let (from, to) = if is_undo {
                                (&mut self.undo_origin, &mut self.redo_origin)
                            } else {
                                (&mut self.redo_origin, &mut self.undo_origin)
                            };
                            transfer_undo_origin(from, to, &UndoOrigin::Board);
                            break;
                        }
                        if is_undo {
                            self.undo_origin.pop();
                        } else {
                            self.redo_origin.pop();
                        }
                    }
                    None => break,
                }
            }
            let viewport = self.viewport();
            let cmds = self.interaction.on_shortcut(
                &key,
                primary,
                shift,
                alt,
                &mut self.board,
                viewport,
                &mut self.history,
            );
            self.execute(cmds, None, None);
            return;
        }
        let viewport = self.viewport();
        self.dispatch(|i, board, history| {
            i.on_shortcut(&key, primary, shift, alt, board, viewport, history)
        });
    }

    /// Keys while the inline text editor is open.
    fn on_editor_key(&mut self, event: &KeyEvent, primary: bool, shift: bool, alt: bool) {
        self.handle_editor_key(
            &event.logical_key,
            event.physical_key,
            event.text.as_deref(),
            primary,
            shift,
            alt,
        );
    }

    fn handle_editor_key(
        &mut self,
        logical_key: &Key,
        physical_key: PhysicalKey,
        text: Option<&str>,
        primary: bool,
        shift: bool,
        alt: bool,
    ) {
        let viewport = self.viewport();
        match logical_key {
            Key::Named(NamedKey::Escape) => {
                self.dispatch(|i, board, history| {
                    i.on_shortcut("Escape", primary, shift, alt, board, viewport, history)
                });
                return;
            }
            // In a note Enter starts a new line and Cmd+Enter finishes; in an artboard it is
            // the other way round, because HTML collapses typed line breaks anyway.
            Key::Named(NamedKey::Enter) if self.card_editor.is_some() => {
                if primary {
                    self.commit_card_text();
                } else {
                    self.edit_text(|e| e.insert_text("\n"));
                }
            }
            Key::Named(NamedKey::ArrowUp) if self.card_editor.is_some() => {
                self.move_card_caret_rows(-1, shift);
            }
            Key::Named(NamedKey::ArrowDown) if self.card_editor.is_some() => {
                self.move_card_caret_rows(1, shift);
            }
            Key::Named(NamedKey::Enter) if shift && !primary => {
                self.edit_text(|e| e.insert_text("\n"));
            }
            Key::Named(NamedKey::Enter) => {
                // Enter (or Cmd+Enter) commits: HTML collapses typed line breaks anyway.
                self.interaction.set_inline_editing(false);
                let selected = self.interaction.selected_element.clone();
                let active = self.interaction.active_artboard_id.clone();
                self.execute(vec![AppCommand::CommitInlineTextEdit], selected, active);
                return;
            }
            Key::Named(named) if text_keys::is_edit_key(*named) => {
                let named = *named;
                self.edit_text(|e| text_keys::edit(e, named, primary, shift, alt));
            }
            _ if primary => self.on_editor_shortcut_code(physical_key, shift),
            _ => {
                let typing = self.text_editor().is_some_and(|e| e.preedit.is_none());
                if let Some(text) =
                    text.filter(|t| typing && !t.is_empty() && !t.chars().all(char::is_control))
                {
                    let text = text.to_string();
                    self.edit_text(|e| e.insert_text(&text));
                }
            }
        }
        self.request_redraw();
    }

    /// Cmd+A / C / X / V / Z / Shift+Z inside the inline editor (by physical key, so any layout works).
    fn on_editor_shortcut_code(&mut self, physical_key: PhysicalKey, shift: bool) {
        let PhysicalKey::Code(code) = physical_key else {
            return;
        };
        match code {
            KeyCode::KeyA => {
                self.edit_text(|e| e.select_all());
            }
            KeyCode::KeyC => {
                let text = self
                    .text_editor()
                    .and_then(|e| e.selected_text())
                    .map(str::to_string);
                if let Some(text) = text
                    && let Err(error) = self.set_clipboard(text)
                {
                    self.toast(format!("Copy failed: {error}"));
                }
            }
            KeyCode::KeyX => {
                let mut cut = None;
                self.edit_text(|e| cut = e.cut());
                if let Some(text) = cut
                    && let Err(error) = self.set_clipboard(text)
                {
                    self.toast(format!("Cut failed: {error}"));
                }
            }
            KeyCode::KeyV => {
                if let Some(text) = self.clipboard_text() {
                    self.edit_text(|e| e.insert_text(&text));
                }
            }
            KeyCode::KeyZ => {
                self.edit_text(|e| {
                    if shift {
                        e.redo();
                    } else {
                        e.undo();
                    }
                });
            }
            KeyCode::KeyY => {
                self.edit_text(|e| {
                    e.redo();
                });
            }
            _ => {}
        }
    }

    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Preedit(text, _) => {
                self.manager
                    .edit_inline(|e| e.set_preedit((!text.is_empty()).then_some(text)));
            }
            Ime::Commit(text) => {
                self.edit_text(|e| e.insert_text(&text));
            }
            Ime::Enabled | Ime::Disabled | Ime::DeleteSurrounding { .. } => {}
        }
        self.request_redraw();
    }

    /// Enables the macOS input method exactly while an inline editor is open, with its
    /// candidate window anchored under the edited text.
    fn sync_ime(&mut self) {
        let want = self.text_editor().is_some();
        if want == self.ime_enabled {
            return;
        }
        let area = self.ime_area();
        let Some(window) = &self.window else {
            return;
        };
        let request = if want {
            let (position, size) = area;
            let data = ImeRequestData::default().with_cursor_area(position.into(), size.into());
            match ImeEnableRequest::new(ImeCapabilities::new().with_cursor_area(), data) {
                Some(request) => ImeRequest::Enable(request),
                None => return,
            }
        } else {
            ImeRequest::Disable
        };
        if let Err(error) = window.request_ime_update(request) {
            tracing::debug!(?error, "IME update refused");
        }
        self.ime_enabled = want;
    }

    /// The edited text's screen rect (logical points) for the IME candidate window.
    fn ime_area(&self) -> (LogicalPosition<f64>, LogicalSize<f64>) {
        let rect = self.text_editor().and_then(|editor| {
            let card = self.board.card(&editor.artboard_id)?;
            let world = if self.card_editor.is_some() {
                card.rect()
            } else {
                CanvasInteraction::element_world_rect(card, editor.rect)
            };
            Some(world_to_screen_rect(self.interaction.camera, world))
        });
        match rect {
            Some(r) => (
                LogicalPosition::new(r.x, r.y),
                LogicalSize::new(r.w.max(1.0), r.h.max(1.0)),
            ),
            None => (LogicalPosition::new(0.0, 0.0), LogicalSize::new(1.0, 1.0)),
        }
    }

    // -- frame ----------------------------------------------------------------------------------

    fn redraw(&mut self) {
        let frame_started = Instant::now();
        self.drain_events();
        self.sync_manager();
        let now = Instant::now();
        let dt = self
            .last_frame
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.last_frame = Some(now);
        if dt > 0.0 && dt < 0.1 {
            let instant = (1.0 / dt) as f32;
            self.fps = if self.fps <= 0.0 {
                instant
            } else {
                self.fps * 0.85 + instant * 0.15
            };
        }
        let gliding = self.interaction.tick_momentum(dt.min(0.1));
        if gliding {
            self.last_camera_motion = Some(now);
        }
        if self.manager.inline_preview_dirty() && self.last_preview.elapsed() >= PREVIEW_INTERVAL {
            self.manager.refresh_inline_preview();
            self.last_preview = now;
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= TOAST_DURATION)
        {
            self.toast = None;
        }

        let scale = self.scale_factor() as f32;
        let (vw, vh) = self.viewport();
        let drag = &self.interaction.drag;
        let draft_wire = match drag {
            Some(DragAction::WireConnect {
                from_card_id,
                current_world,
            }) => Some((from_card_id.clone(), *current_world)),
            _ => None,
        };
        let draft_ink = match drag {
            Some(DragAction::DrawInk { points, .. }) => Some(points.as_slice()),
            _ => None,
        };
        let marquee = self.interaction.marquee_rect();
        let draft_shape = match drag {
            Some(DragAction::CreateShape {
                start_world,
                current_world,
                figure,
            }) => Some((*figure, *start_world, *current_world)),
            _ => None,
        };
        let drag_preview = self.interaction.element_drag_preview().and_then(|rect| {
            self.interaction.selected_element.clone().map(|mut el| {
                el.rect = rect;
                el
            })
        });
        let fresh_after = now_ms()
            .saturating_sub(BROADCAST_DURATION_MS)
            .max(self.broadcasts_dismissed_ms + 1);
        let first_fresh = self
            .broadcasts
            .iter()
            .position(|m| m.timestamp_ms >= fresh_after)
            .unwrap_or(self.broadcasts.len());
        let fast_camera = self.is_fast_camera(now);
        let view = visible_world_rect(self.interaction.camera, (vw as f32, vh as f32));
        let mut more_gpu_work = false;
        let mut submitted: Vec<u32> = Vec::new();
        let mut uploaded = 0usize;
        let mut detail_jobs = 0usize;
        let textures_started = Instant::now();
        let mut artboard_images: HashMap<String, skia_safe::Image> =
            self.manager.thumbnails().clone();
        if let Some(metal) = self.metal.as_mut() {
            // Images the workers finished: a quick upload each, a few per frame.
            while uploaded < canvas_render::MAX_UPLOADS_PER_FRAME {
                let Some(done) = self.raster_pool.try_recv() else {
                    break;
                };
                uploaded += 1;
                match done.kind {
                    canvas_render::RasterKind::Texture(edge) => {
                        let image = done.image.map(|image| metal.upload(image, true));
                        self.gpu_artboards
                            .finish(&done.id, done.picture_id, edge, image);
                    }
                    canvas_render::RasterKind::Detail(ticket) => {
                        let image = done.image.map(|image| metal.upload(image, false));
                        self.details.finish(&done.id, ticket, image);
                    }
                }
            }
            more_gpu_work = self.raster_pool.has_results();

            let pictures = self.manager.pictures();
            let thumbnails = self.manager.thumbnails();
            let device_scale = self.interaction.camera.z as f32 * scale;
            let editing = self.manager.inline_editor().map(|e| e.artboard_id.as_str());
            let mut requests = Vec::new();
            let mut detail_requests = Vec::new();
            for card in &self.board.cards {
                if card.kind != CardKind::Artboard {
                    continue;
                }
                let Some(picture) = pictures.get(&card.id) else {
                    continue;
                };
                let r = card.rect();
                let visible = r.x < view.right()
                    && r.right() > view.x
                    && r.y < view.bottom()
                    && r.bottom() > view.y;
                let viewport = card.viewport_or_default();
                let device_w = card.w as f32 * device_scale;
                let edge = visible
                    .then(|| {
                        canvas_render::texture_edge_for(
                            device_w,
                            viewport,
                            thumbnails.get(&card.id).map(|thumb| thumb.width()),
                        )
                    })
                    .flatten();
                requests.push(canvas_render::TextureRequest {
                    id: card.id.as_str(),
                    picture,
                    viewport,
                    edge,
                });
                if !visible {
                    continue;
                }
                // Past the largest texture, the part on screen gets its own image. The
                // artboard being edited is drawn live instead.
                let largest = canvas_render::TEXTURE_EDGES[canvas_render::TEXTURE_EDGES.len() - 1];
                let sharpest = canvas_render::texture_size(viewport, largest).0 as f32;
                let past_texture = device_w * canvas_render::SHARP_ENOUGH > sharpest;
                let need = if !past_texture || editing == Some(card.id.as_str()) {
                    canvas_render::DetailNeed::None
                } else if fast_camera {
                    canvas_render::DetailNeed::Keep
                } else {
                    // What is on screen of the artboard, in its CSS pixels, grown to whole
                    // pixels so a still camera always asks for the same rectangle.
                    let css_per_world = viewport[0] as f64 / card.w.max(1e-6);
                    let left = ((view.x.max(r.x) - r.x) * css_per_world).floor();
                    let top = ((view.y.max(r.y) - r.y) * css_per_world).floor();
                    let right = ((view.right().min(r.right()) - r.x) * css_per_world).ceil();
                    let bottom = ((view.bottom().min(r.bottom()) - r.y) * css_per_world).ceil();
                    canvas_render::DetailNeed::Sharp {
                        source: skia_safe::Rect::from_ltrb(
                            left as f32,
                            top as f32,
                            (right as f32).min(viewport[0] as f32),
                            (bottom as f32).min(viewport[1] as f32),
                        ),
                        scale: device_w / viewport[0].max(1) as f32,
                    }
                };
                detail_requests.push(canvas_render::DetailRequest {
                    id: card.id.as_str(),
                    picture,
                    need,
                });
            }
            for (index, edge) in self.gpu_artboards.frame(&requests, &mut artboard_images) {
                let request = &requests[index];
                let [w, h] = request.viewport;
                submitted.push(edge);
                self.raster_pool.submit(canvas_render::RasterJob {
                    id: request.id.to_string(),
                    picture: request.picture.clone(),
                    source: skia_safe::Rect::from_wh(w as f32, h as f32),
                    size: canvas_render::texture_size(request.viewport, edge),
                    kind: canvas_render::RasterKind::Texture(edge),
                });
            }
            for job in self.details.frame(&detail_requests) {
                let request = &detail_requests[job.index];
                detail_jobs += 1;
                self.raster_pool.submit(canvas_render::RasterJob {
                    id: request.id.to_string(),
                    picture: request.picture.clone(),
                    source: job.source,
                    size: job.size,
                    kind: canvas_render::RasterKind::Detail(job.ticket),
                });
            }
        }
        let prepared = Instant::now();
        let note_text = self
            .card_editor
            .as_ref()
            .map(|open| (open, open.editor.display_text()));
        let status_text = self.status_text();
        let scene = SceneState {
            board: &self.board,
            camera: self.interaction.camera,
            viewport: (vw as f32, vh as f32),
            theme: &self.theme,
            tool: active_tool(self.interaction.tool),
            selected_cards: &self.interaction.selected_cards,
            hovered_card: self.interaction.hovered_card.as_deref(),
            active_artboard_id: self.interaction.active_artboard_id.as_deref(),
            hovered_element: self.interaction.hovered_element.as_ref(),
            selected_element: drag_preview
                .as_ref()
                .or(self.interaction.selected_element.as_ref()),
            inline_editor: self.manager.inline_editor(),
            note_edit: note_text.as_ref().map(|(open, text)| NoteEdit {
                card_id: &open.editor.artboard_id,
                text,
                caret: open.editor.display_cursor(),
                selection: open.editor.selected_range(),
                composing: open.editor.preedit_range(),
            }),
            marquee,
            draft_wire,
            draft_ink,
            draft_shape,
            ink_color: self.interaction.tool_color(),
            shape_figure: self.interaction.shape_figure,
            agents: &self.agents,
            claims: &self.claims,
            broadcasts: &self.broadcasts[first_fresh..],
            artboard_pictures: self.manager.pictures(),
            artboard_images: &artboard_images,
            artboard_details: Some(self.details.images()),
            card_images: self.manager.card_images(),
            project_name: &self.board_name,
            fps: self.fps,
            status_toast: status_text.as_deref(),
            fast_camera,
            pdf_menu_open: self.pdf_menu_open,
            pdf_selected_only: self.pdf_selected_only,
            boards_menu: self.boards_menu.as_ref().map(|open| &open.menu),
        };
        let Some(metal) = self.metal.as_mut() else {
            return;
        };
        let mut targets = Vec::new();
        let drawn = metal.draw_frame(scale, |canvas| {
            targets = draw_canvas_scene(canvas, &scene);
        });
        let (acquire, draw) = metal.frame_timing();
        let ms = |d: Duration| (d.as_secs_f64() * 1e5).round() / 100.0;
        self.frame_stats = serde_json::json!({
            "syncMs": ms(textures_started - frame_started),
            "texturesMs": ms(prepared - textures_started),
            "submitted": submitted,
            "uploaded": uploaded,
            "detailJobs": detail_jobs,
            "details": self.details.images().len(),
            "acquireMs": ms(acquire),
            "drawMs": ms(draw),
            "fastCamera": fast_camera,
            "textures": self.gpu_artboards.len(),
            "textureMb": self.gpu_artboards.bytes() / (1024 * 1024),
        });
        match drawn {
            Ok(()) => self.hud_targets = targets,
            Err(MetalError::NoDrawable) => self.request_redraw(),
            Err(error) => tracing::warn!(%error, "frame dropped"),
        }
        self.update_cursor();
        if gliding || more_gpu_work || self.interaction.is_animating() {
            self.request_redraw();
        }
    }

    /// The next moment something on screen changes by itself (caret blink, toast or broadcast
    /// expiry, throttled inline preview).
    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let mut deadline: Option<Instant> = None;
        let mut consider = |at: Instant| {
            deadline = Some(deadline.map_or(at, |d| d.min(at)));
        };
        if self.text_editor().is_some() {
            let blink = u64::try_from(CARET_BLINK_MS).unwrap_or(530);
            consider(now + Duration::from_millis(blink));
        }
        if let Some(at) = self.last_camera_motion {
            let settle = at + FAST_CAMERA_SETTLE;
            if settle > now {
                consider(settle);
            }
        }
        if self.manager.inline_preview_dirty() {
            consider(self.last_preview + PREVIEW_INTERVAL);
        }
        if let Some((_, at)) = &self.toast {
            consider(*at + TOAST_DURATION);
        }
        let now_wall = now_ms();
        if let Some(latest) = self
            .broadcasts
            .iter()
            .map(|m| m.timestamp_ms)
            .filter(|ts| *ts > self.broadcasts_dismissed_ms)
            .max()
        {
            let ends = latest + BROADCAST_DURATION_MS;
            if ends > now_wall {
                consider(now + Duration::from_millis(ends - now_wall));
            }
        }
        deadline
    }

    pub(crate) fn handle_qa_command(&mut self, cmd: &serde_json::Value) -> serde_json::Value {
        let op = cmd.get("op").and_then(|v| v.as_str()).unwrap_or("");
        self.drain_events();
        match op {
            "state" => {
                self.redraw();
                self.qa_state_json()
            }
            "redraw" => {
                if self.manager.inline_preview_dirty() {
                    self.manager.refresh_inline_preview();
                }
                self.redraw();
                self.qa_state_json()
            }
            "move" => {
                let x = cmd.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = cmd.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                self.on_pointer_moved(Point::new(x, y));
                self.redraw();
                self.qa_state_json()
            }
            "click" => {
                let x = cmd.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = cmd.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let pt = Point::new(x, y);
                self.on_pointer_moved(pt);
                self.on_pointer_pressed(pt);
                self.on_pointer_released(pt);
                self.redraw();
                self.qa_state_json()
            }
            "double_click" => {
                let x = cmd.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = cmd.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let pt = Point::new(x, y);
                for _ in 0..2 {
                    self.on_pointer_moved(pt);
                    self.on_pointer_pressed(pt);
                    self.on_pointer_released(pt);
                }
                self.redraw();
                self.qa_state_json()
            }
            "drag" => {
                let x1 = cmd.get("x1").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y1 = cmd.get("y1").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let x2 = cmd.get("x2").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y2 = cmd.get("y2").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let steps = cmd
                    .get("steps")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10)
                    .max(1);
                let start = Point::new(x1, y1);
                self.on_pointer_moved(start);
                self.on_pointer_pressed(start);
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let pt = Point::new(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t);
                    self.on_pointer_moved(pt);
                }
                self.on_pointer_released(Point::new(x2, y2));
                self.redraw();
                self.qa_state_json()
            }
            "wheel" => {
                let dx = cmd.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let dy = cmd.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let x = cmd.get("x").and_then(|v| v.as_f64()).unwrap_or(720.0);
                let y = cmd.get("y").and_then(|v| v.as_f64()).unwrap_or(450.0);
                let zoom = cmd.get("zoom").and_then(|v| v.as_bool()).unwrap_or(false);
                let pt = Point::new(x, y);
                self.on_pointer_moved(pt);
                let before = self.interaction.camera;
                self.interaction.on_wheel(dx, dy, pt, zoom);
                if self.interaction.camera != before {
                    self.last_camera_motion = Some(Instant::now());
                }
                self.redraw();
                self.qa_state_json()
            }
            "click_hud" => {
                let Some(id) = cmd.get("id").and_then(|v| v.as_str()) else {
                    return serde_json::json!({ "ok": false, "error": "missing id" });
                };
                if self.hud_targets.is_empty() {
                    self.redraw();
                }
                let Some(target) = self.hud_targets.iter().rev().find(|t| t.id == id).cloned()
                else {
                    return serde_json::json!({
                        "ok": false,
                        "error": format!("hud target not found: {id}"),
                        "available": self.hud_targets.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
                    });
                };
                let pt = Point::new(
                    target.rect.x + target.rect.w / 2.0,
                    target.rect.y + target.rect.h / 2.0,
                );
                self.on_pointer_moved(pt);
                self.on_pointer_pressed(pt);
                self.on_pointer_released(pt);
                self.redraw();
                self.qa_state_json()
            }
            "element_rect" => {
                let Some(card_id) = cmd.get("card_id").and_then(|v| v.as_str()) else {
                    return serde_json::json!({ "ok": false, "error": "missing card_id" });
                };
                let Some(selector) = cmd.get("selector").and_then(|v| v.as_str()) else {
                    return serde_json::json!({ "ok": false, "error": "missing selector" });
                };
                self.sync_manager();
                let Some(card) = self.board.card(card_id).cloned() else {
                    return serde_json::json!({ "ok": false, "error": "card not found" });
                };
                let Some(hit) = self.manager.find_element(card_id, selector) else {
                    return serde_json::json!({ "ok": false, "error": "element not found" });
                };
                let world = CanvasInteraction::element_world_rect(&card, hit.rect);
                let screen = world_to_screen_rect(self.interaction.camera, world);
                serde_json::json!({
                    "ok": true,
                    "element": hit,
                    "screen": { "x": screen.x, "y": screen.y, "w": screen.w, "h": screen.h }
                })
            }
            "shortcut" => {
                let key = cmd.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let primary = cmd
                    .get("primary")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let shift = cmd.get("shift").and_then(|v| v.as_bool()).unwrap_or(false);
                let alt = cmd.get("alt").and_then(|v| v.as_bool()).unwrap_or(false);
                if primary && !shift && !alt && key.eq_ignore_ascii_case("o") {
                    self.wants_home = true;
                    return serde_json::json!({ "ok": true });
                }
                let viewport = self.viewport();
                self.dispatch(|i, board, history| {
                    i.on_shortcut(key, primary, shift, alt, board, viewport, history)
                });
                self.interaction.set_modifiers(false, false, false);
                self.redraw();
                self.qa_state_json()
            }
            "editor_key" => {
                let name = cmd.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let primary = cmd
                    .get("primary")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let shift = cmd.get("shift").and_then(|v| v.as_bool()).unwrap_or(false);
                let alt = cmd.get("alt").and_then(|v| v.as_bool()).unwrap_or(false);
                let (logical, physical, text) = match name {
                    "Enter" => (
                        Key::Named(NamedKey::Enter),
                        PhysicalKey::Code(KeyCode::Enter),
                        None,
                    ),
                    "Escape" => (
                        Key::Named(NamedKey::Escape),
                        PhysicalKey::Code(KeyCode::Escape),
                        None,
                    ),
                    "Backspace" => (
                        Key::Named(NamedKey::Backspace),
                        PhysicalKey::Code(KeyCode::Backspace),
                        None,
                    ),
                    "Delete" => (
                        Key::Named(NamedKey::Delete),
                        PhysicalKey::Code(KeyCode::Delete),
                        None,
                    ),
                    "ArrowLeft" => (
                        Key::Named(NamedKey::ArrowLeft),
                        PhysicalKey::Code(KeyCode::ArrowLeft),
                        None,
                    ),
                    "ArrowRight" => (
                        Key::Named(NamedKey::ArrowRight),
                        PhysicalKey::Code(KeyCode::ArrowRight),
                        None,
                    ),
                    "ArrowUp" => (
                        Key::Named(NamedKey::ArrowUp),
                        PhysicalKey::Code(KeyCode::ArrowUp),
                        None,
                    ),
                    "ArrowDown" => (
                        Key::Named(NamedKey::ArrowDown),
                        PhysicalKey::Code(KeyCode::ArrowDown),
                        None,
                    ),
                    "KeyA" => (
                        Key::Character("a".into()),
                        PhysicalKey::Code(KeyCode::KeyA),
                        None,
                    ),
                    "KeyZ" => (
                        Key::Character("z".into()),
                        PhysicalKey::Code(KeyCode::KeyZ),
                        None,
                    ),
                    other => (
                        Key::Character(other.into()),
                        PhysicalKey::Code(KeyCode::KeyA),
                        Some(other),
                    ),
                };
                self.handle_editor_key(&logical, physical, text, primary, shift, alt);
                if self.manager.inline_preview_dirty() {
                    self.manager.refresh_inline_preview();
                }
                self.redraw();
                self.qa_state_json()
            }
            "ime_commit" => {
                let text = cmd
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.on_ime(Ime::Commit(text));
                if self.manager.inline_preview_dirty() {
                    self.manager.refresh_inline_preview();
                }
                self.redraw();
                self.qa_state_json()
            }
            other => serde_json::json!({ "ok": false, "error": format!("unknown op: {other}") }),
        }
    }

    fn qa_state_json(&self) -> serde_json::Value {
        let (vw, vh) = self.viewport();
        let cam = self.interaction.camera;
        let window_id = self.window.as_deref().and_then(macos_window_number);
        let cards: Vec<serde_json::Value> = self
            .board
            .cards
            .iter()
            .map(|c| {
                let sr = world_to_screen_rect(cam, c.rect());
                serde_json::json!({
                    "id": c.id,
                    "code": c.code,
                    "kind": c.kind,
                    "title": c.title,
                    "text": c.text,
                    "html_path": c.html_path,
                    "screen": { "x": sr.x, "y": sr.y, "w": sr.w, "h": sr.h }
                })
            })
            .collect();
        let hud_targets: Vec<serde_json::Value> = self
            .hud_targets
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": t.id,
                    "x": t.rect.x,
                    "y": t.rect.y,
                    "w": t.rect.w,
                    "h": t.rect.h
                })
            })
            .collect();
        let inline_editor = self.manager.inline_editor().map(|e| {
            serde_json::json!({
                "artboard_id": e.artboard_id,
                "selector": e.selector,
                "text": e.buffer,
                "caret": e.cursor,
                "anchor": e.anchor,
            })
        });
        serde_json::json!({
            "ok": true,
            "screen": "board",
            "server": self.server_url,
            "window_id": window_id,
            "viewport": [vw, vh],
            "scale_factor": self.scale_factor(),
            "theme": if self.theme.is_dark() { "dark" } else { "light" },
            "board_name": self.board_name,
            "boards_menu": self.boards_menu.as_ref().map(|open| serde_json::json!({
                "folder": open.menu.folder,
                "server": open.menu.server,
                "others": open.others.iter().map(|b| &b.folder).collect::<Vec<_>>(),
                "more": open.menu.more,
            })),
            "camera": { "x": cam.x, "y": cam.y, "z": cam.z },
            "tool": format!("{:?}", self.interaction.tool),
            "fps": self.fps,
            "frame": self.frame_stats,
            "active_artboard_id": self.interaction.active_artboard_id,
            "selected_cards": self.interaction.selected_cards,
            "selected_element": self.interaction.selected_element,
            "hovered_element": self.interaction.hovered_element,
            "inline_editor": inline_editor,
            "card_editor": self.card_editor.as_ref().map(|open| serde_json::json!({
                "card_id": open.editor.artboard_id,
                "text": open.editor.buffer,
                "caret": open.editor.cursor,
                "selection": open.editor.selected_range(),
            })),
            "agents": self.agents,
            "claims": self.claims,
            "toast": self.toast.as_ref().map(|(t, _)| t),
            "save_error": self.save_error,
            "cards": cards,
            "hud_targets": hud_targets,
        })
    }

    /// Commits pending text, waits for the board to be on disk and stops the embedded server.
    pub(crate) fn shutdown(&mut self) {
        if self.manager.inline_editor().is_some() {
            let mut queue = VecDeque::new();
            self.commit_inline(&mut queue);
        }
        self.commit_card_text();
        if !self.saver.finish(SHUTDOWN_TIMEOUT) {
            tracing::warn!("the board was still being saved when the canvas closed");
        }
        self.metal = None;
        self.window = None;
        if let (Some(runtime), Some(server)) = (self.runtime.as_ref(), self.server.take()) {
            runtime.block_on(async {
                if tokio::time::timeout(SHUTDOWN_TIMEOUT, server.shutdown())
                    .await
                    .is_err()
                {
                    tracing::warn!("the canvas server did not stop in time");
                }
            });
        }
    }
}

impl Drop for CanvasApp {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);
        }
    }
}

/// Forwards the project's live events into `tx`, waking the event loop for each. A lagging
/// receiver gets a fresh board and presence snapshot instead of the missed events.
fn spawn_event_bridge(
    runtime: &Runtime,
    state: Arc<AppState>,
    project: String,
    tx: Sender<BoardEvent>,
    proxy: EventLoopProxy,
) {
    let mut rx = state.subscribe(&project);
    runtime.spawn(async move {
        loop {
            match rx.recv().await {
                Ok((_, event)) => {
                    if tx.send(event).is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "canvas events lagged; resyncing");
                    if let Ok(board) = state.store.get(&project) {
                        let areas = canvas_model::areas(&board);
                        let _ = tx.send(BoardEvent::Board {
                            project: project.clone(),
                            board,
                            areas,
                        });
                    }
                    let _ = tx.send(state.hub(&project).presence_event());
                }
                Err(RecvError::Closed) => break,
            }
            proxy.wake_up();
        }
    });
}

impl CanvasApp {
    /// Something finished on another thread: a painted artboard, a save, an agent's event.
    pub(crate) fn on_wake(&mut self) {
        if self.raster_pool.has_results() {
            self.request_redraw();
        }
        self.sync_save_health();
        self.drain_events();
    }

    pub(crate) fn on_window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::SurfaceResized(size) => {
                if let Some(metal) = &mut self.metal {
                    metal.resize(size.width, size.height);
                }
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let (Some(metal), Some(window)) = (&mut self.metal, &self.window) {
                    let size = window.surface_size();
                    metal.resize(size.width, size.height);
                }
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::PointerMoved { position, .. } => {
                let pt = self.logical(position);
                self.on_pointer_moved(pt);
            }
            WindowEvent::PointerButton {
                state,
                position,
                button,
                ..
            } => {
                let pt = self.logical(position);
                match button.mouse_button() {
                    Some(MouseButton::Left) => match state {
                        ElementState::Pressed => self.on_pointer_pressed(pt),
                        ElementState::Released => self.on_pointer_released(pt),
                    },
                    // Middle-drag pans like Space-drag.
                    Some(MouseButton::Middle) => match state {
                        ElementState::Pressed => {
                            self.middle_pan = true;
                            self.interaction.set_space_held(true);
                            self.close_menus();
                            self.dispatch(|i, board, history| {
                                i.on_pointer_down(pt, board, history)
                            });
                        }
                        ElementState::Released if self.middle_pan => {
                            self.middle_pan = false;
                            self.dispatch(|i, board, history| i.on_pointer_up(pt, board, history));
                            self.interaction.set_space_held(false);
                        }
                        ElementState::Released => {}
                    },
                    _ => {}
                }
            }
            WindowEvent::PointerLeft { .. } => {
                self.interaction.hovered_element = None;
                self.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let scale = self.scale_factor();
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (
                        f64::from(x) * LINE_SCROLL_POINTS,
                        f64::from(y) * LINE_SCROLL_POINTS,
                    ),
                    MouseScrollDelta::PixelDelta(p) => (p.x / scale, p.y / scale),
                    _ => return,
                };
                let zoom = self.primary_modifier() || self.modifiers.control_key();
                self.interaction.on_wheel(dx, dy, self.cursor, zoom);
                self.last_camera_motion = Some(Instant::now());
                self.request_redraw();
            }
            WindowEvent::PinchGesture { delta, .. } => {
                self.interaction.on_pinch(delta, self.cursor);
                self.last_camera_motion = Some(Instant::now());
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.set_modifiers(modifiers.state());
                self.update_cursor();
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event),
            WindowEvent::Ime(ime) => self.on_ime(ime),
            WindowEvent::Focused(true) => {
                // Coming back from System Settings after giving access back: try again.
                self.retry_failed_loads();
            }
            WindowEvent::Focused(false) => {
                self.modifiers = ModifiersState::empty();
                self.interaction.set_modifiers(false, false, false);
                self.interaction.set_space_held(false);
                self.hud_press = None;
                self.minimap_drag = false;
            }
            _ => {}
        }
    }

    /// Asks for the frames that are due, and returns when the next one is.
    pub(crate) fn before_wait(&mut self, now: Instant) -> Option<Instant> {
        if self.interaction.is_animating() {
            self.request_redraw();
        }
        if self.next_tick.is_some_and(|tick| now >= tick) {
            self.next_tick = None;
            self.request_redraw();
        }
        if let Some(deadline) = self.next_deadline(now) {
            self.next_tick = Some(self.next_tick.map_or(deadline, |t| t.min(deadline)));
        }
        self.next_tick
    }
}

#[cfg(test)]
mod tests {
    use canvas_model::{Card, Edge};

    use super::*;

    fn card(id: &str, x: f64) -> canvas_model::Card {
        let mut card = Card::new(CardKind::Note, canvas_model::Rect::new(x, 0.0, 100.0, 50.0));
        card.id = id.to_string();
        card
    }

    fn board(cards: Vec<canvas_model::Card>) -> Board {
        Board {
            cards,
            edges: Vec::new(),
            ..Board::default()
        }
    }

    #[test]
    fn tool_conversions_round_trip() {
        for tool in ActiveTool::ALL {
            assert_eq!(active_tool(tool_mode(tool)), tool);
        }
        for tool in [
            ToolMode::Select,
            ToolMode::Hand,
            ToolMode::Area,
            ToolMode::Note,
            ToolMode::Idea,
            ToolMode::Text,
            ToolMode::Connect,
            ToolMode::Pen,
            ToolMode::Marker,
            ToolMode::Eraser,
            ToolMode::Shape,
        ] {
            assert_eq!(tool_mode(active_tool(tool)), tool);
            // The toolbar shortcut letter matches the interaction tool.
            assert_eq!(
                ActiveTool::from_hit_id(active_tool(tool).hit_id()),
                Some(active_tool(tool))
            );
        }
    }

    #[test]
    fn cursor_icons_cover_every_resize_handle() {
        assert_eq!(
            cursor_icon(CursorHint::Resize(ResizeHandle::TopLeft)),
            CursorIcon::NwseResize
        );
        assert_eq!(
            cursor_icon(CursorHint::Resize(ResizeHandle::BottomLeft)),
            CursorIcon::NeswResize
        );
        assert_eq!(
            cursor_icon(CursorHint::Resize(ResizeHandle::Top)),
            CursorIcon::NsResize
        );
        assert_eq!(
            cursor_icon(CursorHint::Resize(ResizeHandle::Right)),
            CursorIcon::EwResize
        );
        assert_eq!(cursor_icon(CursorHint::Grab), CursorIcon::Grab);
    }

    #[test]
    fn merge_keeps_local_edits_and_agent_changes() {
        let base = board(vec![card("a", 0.0), card("b", 200.0), card("c", 400.0)]);
        // The human moved `a`, deleted `c` and added `h`.
        let mut local = base.clone();
        local.cards[0].x = 50.0;
        local.cards.retain(|c| c.id != "c");
        local.cards.push(card("h", 900.0));
        // Meanwhile an agent moved `b` and added `g`.
        let mut disk = base.clone();
        disk.cards[1].x = 250.0;
        disk.cards.push(card("g", 700.0));
        disk.edges.push(Edge {
            id: "e1".into(),
            from: "a".into(),
            to: "g".into(),
        });

        let merged = merge_board(&base, &local, &disk);
        let ids: Vec<&str> = merged.cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "h", "g"]);
        assert_eq!(merged.card("a").unwrap().x, 50.0);
        assert_eq!(merged.card("b").unwrap().x, 250.0);
        assert_eq!(merged.edges.len(), 1);

        // An agent deleting a card the human did not touch removes it.
        let mut disk = base.clone();
        disk.cards.retain(|c| c.id != "b");
        let merged = merge_board(&base, &base, &disk);
        assert!(merged.card("b").is_none());

        // With no local edits the merge is exactly the disk board.
        assert_eq!(merge_board(&base, &base, &disk), disk);

        // Local artboard deletion persists its exclusion; undo clears it; live card wins if kept.
        let mut art = card("ab", 0.0);
        art.kind = canvas_model::CardKind::Artboard;
        art.html_path = Some("/deck/02.html".into());
        let base_ab = board(vec![card("a", 0.0), art]);
        let mut local_del = base_ab.clone();
        local_del.delete_cards(&["ab".into()], None);
        let merged_del = merge_board(&base_ab, &local_del, &base_ab);
        assert!(merged_del.card("ab").is_none());
        assert_eq!(merged_del.excluded_artboards, ["/deck/02.html"]);

        let merged_undo = merge_board(&merged_del, &base_ab, &merged_del);
        assert!(merged_undo.card("ab").is_some());
        assert!(merged_undo.excluded_artboards.is_empty());

        // Delete -> immediate Cmd+Z before the disk echo arrives must restore the card and clear
        // the exclusion, while keeping any concurrent agent card added between the two writes.
        let mut agent_added = merged_del.clone();
        agent_added.cards.push(card("agent", 200.0));
        // Job 1 wrote local_del against base_ab; Job 2 uses save_base = local_del.
        let seq_undo = merge_board(&local_del, &base_ab, &agent_added);
        assert!(seq_undo.card("ab").is_some());
        assert!(seq_undo.card("agent").is_some());
        assert!(seq_undo.excluded_artboards.is_empty());
        // Coalesced batch (oldest base = base_ab, newest local = base_ab) also preserves agent.
        let mut disk_with_agent = base_ab.clone();
        disk_with_agent.cards.push(card("agent", 200.0));
        let coalesced_undo = merge_board(&base_ab, &base_ab, &disk_with_agent);
        assert!(coalesced_undo.card("ab").is_some());
        assert!(coalesced_undo.card("agent").is_some());
        assert!(coalesced_undo.excluded_artboards.is_empty());
    }

    #[test]
    fn saver_merges_boards_and_announces_artboard_writes_to_agents() {
        let deck = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        let dir = std::env::temp_dir().join(format!("canvas-app-saver-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["01-cover.html", "tokens.css"] {
            std::fs::copy(deck.join(name), dir.join(name)).unwrap();
        }
        let server = canvas_server::CanvasServer::new(ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.join(".canvas-data"),
            workspace_dir: Some(dir.clone()),
            default_project: "saver".into(),
            ..ServerConfig::default()
        })
        .unwrap();
        let state = server.state();
        let root = state.workspace.clone().unwrap();
        let mut events = state.subscribe("saver");

        // The workspace slide is mirrored as an artboard card.
        let base = state.store.get("saver").unwrap();
        assert_eq!(base.cards.len(), 1);
        let artboard_id = base.cards[0].id.clone();

        // The human adds a note while an agent adds an idea.
        let mut local = base.clone();
        local
            .add_card(CardAddInput::new(CardKind::Note).with_text("human"), None)
            .unwrap();
        state
            .store
            .add_card(
                "saver",
                CardAddInput::new(CardKind::Idea).with_text("agent"),
                Some("codex"),
            )
            .unwrap();
        persist_board(&state, "saver", &base, &local).unwrap();
        let saved = state.store.get("saver").unwrap();
        let texts: Vec<Option<&str>> = saved.cards.iter().map(|c| c.text.as_deref()).collect();
        assert_eq!(saved.cards.len(), 3, "{texts:?}");
        assert!(texts.contains(&Some("human")) && texts.contains(&Some("agent")));

        // An app write of the slide updates its card revision and tells agents.
        let slide = std::fs::canonicalize(dir.join("01-cover.html")).unwrap();
        announce_artboard_write(&state, "saver", &root, &slide, "rev-from-app");
        let saved = state.store.get("saver").unwrap();
        assert_eq!(
            saved.card(&artboard_id).unwrap().revision.as_deref(),
            Some("rev-from-app")
        );
        let mut reloaded = false;
        while let Ok((_, event)) = events.try_recv() {
            if let BoardEvent::ArtboardReloaded {
                card_id, revision, ..
            } = event
            {
                assert_eq!(card_id, artboard_id);
                assert_eq!(revision, "rev-from-app");
                reloaded = true;
            }
        }
        assert!(reloaded, "agents were told about the write");

        drop(state);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn saver_keeps_an_edit_through_a_refused_save_and_writes_it_when_access_returns() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("canvas-app-retry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = canvas_server::CanvasServer::new(ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.join(".canvas-data"),
            workspace_dir: None,
            default_project: "retry".into(),
            ..ServerConfig::default()
        })
        .unwrap();
        let state = server.state();
        state.store.save("retry", &Board::default()).unwrap();
        let file = state.store.board_path("retry").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_to_string(&file).is_ok() {
            return; // running as root: nothing is unreadable
        }

        let health: SaveHealth = Arc::new(Mutex::new(None));
        let (woke_tx, woke) = mpsc::channel::<()>();
        let saver = spawn_saver(
            Arc::clone(&state),
            "retry".into(),
            dir.clone(),
            Arc::clone(&health),
            move || {
                let _ = woke_tx.send(());
            },
        );
        let base = Board::default();
        let mut local = base.clone();
        local
            .add_card(CardAddInput::new(CardKind::Note).with_text("kept"), None)
            .unwrap();
        assert!(saver.send(SaveJob::Board { base, local }));

        // The save is refused: the app is told why, with the file named.
        woke.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = health.lock().unwrap().clone().expect("a save error");
        assert!(error.contains("board.json"), "{error}");

        // Access comes back: the saver writes the same edit without being asked again.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        woke.recv_timeout(SAVE_RETRY + Duration::from_secs(10))
            .unwrap();
        assert_eq!(*health.lock().unwrap(), None);
        let saved = state.store.get("retry").unwrap();
        assert_eq!(saved.cards.len(), 1);
        assert_eq!(saved.cards[0].text.as_deref(), Some("kept"));

        drop(saver);
        drop(state);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_waits_for_the_last_edit_to_be_on_disk() {
        let dir = std::env::temp_dir().join(format!("canvas-app-finish-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = canvas_server::CanvasServer::new(ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.join(".canvas-data"),
            workspace_dir: None,
            default_project: "last".into(),
            ..ServerConfig::default()
        })
        .unwrap();
        let state = server.state();
        state.store.save("last", &Board::default()).unwrap();
        let mut saver = spawn_saver(
            Arc::clone(&state),
            "last".into(),
            dir.clone(),
            Arc::new(Mutex::new(None)),
            || {},
        );
        // Many edits in a row, the way typing queues them, and then the window closes.
        let mut board = Board::default();
        for n in 0..40 {
            let base = board.clone();
            board
                .add_card(
                    CardAddInput::new(CardKind::Note).with_text(format!("note {n}")),
                    None,
                )
                .unwrap();
            assert!(saver.send(SaveJob::Board {
                base,
                local: board.clone(),
            }));
        }
        assert!(saver.finish(Duration::from_secs(30)));
        assert_eq!(state.store.get("last").unwrap().cards.len(), 40);
        // Closing twice is harmless, and nothing more is taken.
        assert!(saver.finish(Duration::from_millis(10)));
        assert!(!saver.send(SaveJob::Board {
            base: board.clone(),
            local: board,
        }));

        drop(state);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn russian_layout_shortcut_and_undo_origin_transfer() {
        // Physical key codes map Russian-layout shortcuts to their Latin command letters.
        assert_eq!(
            shortcut_key_for(
                &Key::Character("я".into()),
                PhysicalKey::Code(KeyCode::KeyZ)
            ),
            "z"
        );
        assert_eq!(
            shortcut_key_for(
                &Key::Character("ф".into()),
                PhysicalKey::Code(KeyCode::KeyA)
            ),
            "a"
        );
        assert_eq!(
            shortcut_key_for(
                &Key::Character("с".into()),
                PhysicalKey::Code(KeyCode::KeyC)
            ),
            "c"
        );
        assert_eq!(
            shortcut_key_for(
                &Key::Character("м".into()),
                PhysicalKey::Code(KeyCode::KeyV)
            ),
            "v"
        );
        assert_eq!(
            shortcut_key_for(
                &Key::Character("ч".into()),
                PhysicalKey::Code(KeyCode::KeyX)
            ),
            "x"
        );

        // Edit-mode HTML undo moves the matching Html origin onto redo so Board-mode undo/redo
        // stays aligned across interleaved board and HTML edits.
        let mut undo = vec![
            UndoOrigin::Board,
            UndoOrigin::Html("1B".into()),
            UndoOrigin::Board,
        ];
        let mut redo = Vec::new();
        transfer_undo_origin(&mut undo, &mut redo, &UndoOrigin::Html("1B".into()));
        assert_eq!(undo, vec![UndoOrigin::Board, UndoOrigin::Board]);
        assert_eq!(redo, vec![UndoOrigin::Html("1B".into())]);
        transfer_undo_origin(&mut redo, &mut undo, &UndoOrigin::Html("1B".into()));
        assert_eq!(
            undo,
            vec![
                UndoOrigin::Board,
                UndoOrigin::Board,
                UndoOrigin::Html("1B".into())
            ]
        );
        assert!(redo.is_empty());
    }
}
