//! Board + Artboard Edit mode interaction state machine for the native canvas.
//!
//! [`CanvasInteraction`] turns already-decoded input (wheel deltas, pinch magnification, pointer
//! presses in logical screen points, shortcut keys) into camera moves, direct [`Board`] edits
//! (with undo snapshots pushed onto the caller's [`History`]) and [`AppCommand`]s for the app to
//! carry out. It never touches winit, Skia or the HTML engine, so every behaviour is unit-tested
//! below.
//!
//! Coordinates: *screen* points are logical window points (what `MetalSurface::draw_frame`
//! callers draw in); *world* points are board coordinates (`screen = world * z + (x, y)`);
//! *artboard* points are CSS pixels inside an artboard's HTML viewport.
//!
//! Undo split: board edits (moving, resizing, creating, deleting cards) are applied here and
//! snapshotted onto the `History<Board>` passed in, followed by [`AppCommand::SaveBoard`]. HTML
//! source edits inside an artboard are only *requested* (`PatchElement*`, `HideSelectedElement`,
//! `DeleteSelectedElement`), each group preceded by [`AppCommand::PushUndo`] so the app can
//! snapshot the artboard source first; `Cmd+Z` in Artboard Edit mode becomes
//! [`AppCommand::Undo`] for the app's source-level undo stack.
//!
//! Artboard element hit-testing needs the live HTML document, so it is the app's job: this
//! machine emits [`AppCommand::InspectArtboardHover`] / [`AppCommand::SelectArtboardElement`]
//! and the app answers with [`CanvasInteraction::set_hovered_element`] /
//! [`CanvasInteraction::set_selected_element`].

use std::collections::HashSet;
use std::time::{Duration, Instant};

use canvas_model::geometry::{MAX_ZOOM, areas, bounds, fit, intersects, to_world, zoom_at};
use canvas_model::{
    AREA_TAB, Board, Camera, Card, CardAddInput, CardKind, ElementHit, ElementPin, Figure, History,
    InkColor, InkStyle, Point, Rect,
};

/// Two presses closer than this in time (and [`DOUBLE_CLICK_SLOP`] in space) make a double-click.
/// Matches the macOS default `NSEvent.doubleClickInterval`.
pub const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// Furthest apart (screen points) the two presses of a double-click may be.
pub const DOUBLE_CLICK_SLOP: f64 = 5.0;
/// How far from a drawing a click still lands on it, in world units.
const DRAWING_SLACK: f64 = 4.0;
/// How far around the pointer the eraser reaches, in screen points.
const ERASER_RADIUS: f64 = 8.0;
/// How tall new text is on screen, in points, at the zoom it is placed at.
const TEXT_SCREEN_SIZE: f64 = 18.0;
/// A text card's line height as a multiple of its type size (the renderer's).
const TEXT_LINE: f64 = 1.38;
/// Screen distance a press must travel before it counts as a drag rather than a click.
pub const DRAG_THRESHOLD: f64 = 4.0;
/// Grab radius (screen points) around resize handles and edges.
pub const HANDLE_HIT_RADIUS: f64 = 6.0;
/// Cmd/Ctrl + scroll zoom speed per scroll point.
pub const WHEEL_ZOOM_SPEED: f64 = 0.01;
/// Largest log-zoom step a single scroll event may take.
pub const WHEEL_ZOOM_MAX_STEP: f64 = 0.22;
/// Padding (screen points) kept around fitted content.
pub const FIT_PADDING: f64 = 96.0;
/// `Shift+1` never zooms in past this.
pub const FIT_ALL_MAX_ZOOM: f64 = 1.0;
/// `Shift+2` on cards never zooms in past this.
pub const FIT_SELECTION_MAX_ZOOM: f64 = 4.0;
/// Arrow-key nudge (world px for cards, CSS px for elements).
pub const NUDGE_STEP: f64 = 1.0;
/// `Shift+Arrow` nudge.
pub const NUDGE_STEP_LARGE: f64 = 10.0;
/// `+` / `-` zoom factor.
pub const KEY_ZOOM_STEP: f64 = 1.25;

/// Momentum keeps this fraction of its speed per 1/120 s frame.
const MOMENTUM_DECAY: f64 = 0.92;
/// Momentum stops below this speed (screen points per frame).
const MOMENTUM_MIN_SPEED: f64 = 0.1;
/// Momentum never flings faster than this (screen points per frame).
const MOMENTUM_MAX_SPEED: f64 = 90.0;
/// A pan released this long after its last move does not fling.
const MOMENTUM_STALE: Duration = Duration::from_millis(80);
/// Arrow nudges of the same selection within this window share one undo step.
const NUDGE_COALESCE: Duration = Duration::from_millis(1000);
/// Smallest area the Area tool creates (world px).
const MIN_AREA_SIZE: (f64, f64) = (60.0, 40.0);
/// Screen distance a Shape-tool press must travel to draw a shape.
const SHAPE_DRAG_MIN: f64 = 5.0;
/// Screen distance between recorded ink points.
const INK_MIN_STEP: f64 = 2.0;

/// The active board tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolMode {
    #[default]
    Select,
    Hand,
    Area,
    Note,
    Idea,
    Text,
    Connect,
    Pen,
    Marker,
    Eraser,
    Shape,
}

/// One of the eight grips around a selected card or element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl ResizeHandle {
    /// Every handle, corners first.
    pub const ALL: [ResizeHandle; 8] = [
        ResizeHandle::TopLeft,
        ResizeHandle::TopRight,
        ResizeHandle::BottomRight,
        ResizeHandle::BottomLeft,
        ResizeHandle::Top,
        ResizeHandle::Right,
        ResizeHandle::Bottom,
        ResizeHandle::Left,
    ];

    pub fn moves_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::Left | Self::BottomLeft)
    }

    pub fn moves_right(self) -> bool {
        matches!(self, Self::TopRight | Self::Right | Self::BottomRight)
    }

    pub fn moves_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::Top | Self::TopRight)
    }

    pub fn moves_bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::Bottom | Self::BottomRight)
    }

    pub fn is_corner(self) -> bool {
        matches!(
            self,
            Self::TopLeft | Self::TopRight | Self::BottomRight | Self::BottomLeft
        )
    }

    /// Where this handle sits on `rect` (for drawing the grip squares).
    pub fn position(self, rect: Rect) -> Point {
        let x = if self.moves_left() {
            rect.x
        } else if self.moves_right() {
            rect.right()
        } else {
            rect.x + rect.w / 2.0
        };
        let y = if self.moves_top() {
            rect.y
        } else if self.moves_bottom() {
            rect.bottom()
        } else {
            rect.y + rect.h / 2.0
        };
        Point::new(x, y)
    }
}

/// A pointer drag in progress.
#[derive(Debug, Clone, PartialEq)]
pub enum DragAction {
    /// Hand tool / Space-drag panning.
    Pan { last_screen: Point },
    /// Rubbing with the eraser; `last_world` is where it was a moment ago.
    Erase { last_world: Point },
    /// Moving the selected cards (`origins`) and the cards sitting in any selected area
    /// (`area_members`), each with its position when the drag began.
    MoveCards {
        start_world: Point,
        origins: Vec<(String, Point)>,
        area_members: Vec<(String, Point)>,
    },
    /// Resizing one card by a grip; `orig` is its rect when the drag began.
    ResizeCard {
        card_id: String,
        handle: ResizeHandle,
        start_world: Point,
        orig: Rect,
    },
    /// Rubber-band selection (world space).
    Marquee {
        start_world: Point,
        current_world: Point,
    },
    /// Area tool rubber band.
    CreateArea {
        start_world: Point,
        current_world: Point,
    },
    /// Shape tool rubber band (`current_world` is already Shift-constrained).
    CreateShape {
        start_world: Point,
        current_world: Point,
        figure: Figure,
    },
    /// Pen / Marker stroke being drawn (world points).
    DrawInk { points: Vec<Point>, style: InkStyle },
    /// Dragging a new wire out of a card.
    WireConnect {
        from_card_id: String,
        current_world: Point,
    },
    /// Dragging the selected DOM element; `accum_*` is the whole-CSS-px offset so far.
    NudgeElement {
        card_id: String,
        selector: String,
        start_artboard_pt: Point,
        accum_dx: f64,
        accum_dy: f64,
    },
    /// Resizing the selected DOM element by a grip; `orig` is its box in artboard CSS px.
    ResizeElement {
        card_id: String,
        selector: String,
        handle: ResizeHandle,
        start_artboard_pt: Point,
        orig: Rect,
    },
}

/// Work the app carries out on behalf of [`CanvasInteraction`].
#[derive(Debug, Clone, PartialEq)]
pub enum AppCommand {
    /// The board changed here (and was snapshotted onto the history): persist it.
    SaveBoard,
    /// Snapshot the active artboard's source before the HTML patch commands that follow.
    PushUndo,
    /// Undo the last artboard source patch (board undo is applied here directly).
    Undo,
    /// Redo the last undone artboard source patch.
    Redo,
    /// Artboard Edit mode began on this artboard card.
    EnterArtboardEdit(String),
    /// Artboard Edit mode ended.
    ExitArtboardEdit,
    /// Hit-test the artboard at `artboard_pt` (CSS px) and report it with
    /// [`CanvasInteraction::set_hovered_element`].
    InspectArtboardHover {
        card_id: String,
        artboard_pt: Point,
    },
    /// Hit-test the artboard at `artboard_pt` and confirm the pick with
    /// [`CanvasInteraction::set_selected_element`] (a hovered element is pre-selected
    /// optimistically so it can be dragged at once).
    SelectArtboardElement {
        card_id: String,
        artboard_pt: Point,
    },
    /// Open an `InlineTextEditor` on this element's text run.
    BeginInlineTextEdit {
        card_id: String,
        element: ElementHit,
    },
    /// Write the inline edit back to the source and close the editor.
    CommitInlineTextEdit,
    /// Discard the inline edit and close the editor.
    CancelInlineTextEdit,
    /// Open a text editor on this note or sticky.
    BeginCardTextEdit(String),
    /// Put the typed text into the card and close its editor.
    CommitCardTextEdit,
    /// Close the card's text editor, dropping what was typed.
    CancelCardTextEdit,
    /// Move the card text caret to the character at world point `at`; `extend` grows the
    /// selection instead (Shift+click, or dragging across the text).
    PlaceCardCaret {
        at: Point,
        extend: bool,
    },
    /// Move the inline editor's caret to the glyph at `artboard_pt`; `extend` grows the text
    /// selection instead (Shift+click, or dragging across the text).
    PlaceInlineCaret {
        card_id: String,
        artboard_pt: Point,
        extend: bool,
    },
    /// Translate the element by `dx`/`dy` CSS px (`canvas_html::nudge_element`).
    PatchElementNudge {
        card_id: String,
        selector: String,
        dx: f64,
        dy: f64,
    },
    /// Set the element's width and/or height in CSS px (`canvas_html::resize_element`).
    PatchElementResize {
        card_id: String,
        selector: String,
        w: Option<f64>,
        h: Option<f64>,
    },
    /// Set (`Some`) or remove (`None`) one inline style property.
    PatchElementStyle {
        card_id: String,
        selector: String,
        prop: String,
        value: Option<String>,
    },
    /// Hide the selected element (`visibility: hidden`).
    HideSelectedElement,
    /// Delete the selected element from the source.
    DeleteSelectedElement,
    /// Copy `file:line` (and selector) of the pinned element to the clipboard.
    CopyElementRef(ElementPin),
    /// Drop an `@agent` note pinned to this element.
    PinAgentMention(ElementPin),
    ExportPdf,
    ToggleTheme,
    /// The camera was already reframed to fit everything (redraw, or glide to it).
    FitAll,
    /// The camera was already reframed to fit the selection.
    FitSelection,
    /// The camera was already reset to 100%.
    ResetZoom,
    /// The human's selection changed: publish it to agents.
    SyncSelectionToServer,
}

/// Which pointer cursor the app should show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorHint {
    Default,
    Pointer,
    Grab,
    Grabbing,
    Crosshair,
    Text,
    Move,
    Resize(ResizeHandle),
}

/// The press that started the current pointer gesture.
#[derive(Debug, Clone)]
struct Press {
    screen: Point,
    tool: ToolMode,
    card_id: Option<String>,
    was_selected: bool,
    additive: bool,
    moved: bool,
    /// Pressed inside the text run being edited: drags extend the text selection.
    text_select: bool,
}

impl Press {
    fn new(screen: Point, tool: ToolMode) -> Self {
        Self {
            screen,
            tool,
            card_id: None,
            was_selected: false,
            additive: false,
            moved: false,
            text_select: false,
        }
    }
}

type SelectionSignature = (Vec<String>, Option<String>, Option<(usize, String)>);

/// The canvas's whole pointer/keyboard interaction state.
#[derive(Debug, Clone)]
pub struct CanvasInteraction {
    pub camera: Camera,
    pub tool: ToolMode,
    pub space_held: bool,
    pub shift_held: bool,
    pub cmd_held: bool,
    pub alt_held: bool,
    pub selected_cards: Vec<String>,
    pub hovered_card: Option<String>,
    /// The artboard in Artboard Edit mode (`None` = board mode).
    pub active_artboard_id: Option<String>,
    pub hovered_element: Option<ElementHit>,
    pub selected_element: Option<ElementHit>,
    /// An inline text editor is open on `selected_element`; keys belong to it.
    pub inline_editing: bool,
    /// The note or sticky whose text is being typed; keys belong to its editor.
    pub editing_card: Option<String>,
    /// Resize grip under the pointer (for the cursor and grip highlight).
    pub hovered_handle: Option<ResizeHandle>,
    pub drag: Option<DragAction>,
    /// Last press `(screen point, time, card id)` for double-click detection.
    pub last_click: Option<(Point, Instant, Option<String>)>,
    /// Pan fling speed in screen points per 1/120 s frame; see [`Self::tick_momentum`].
    pub velocity: Point,
    /// What the Pen and Shape tools draw with.
    pub ink_color: InkColor,
    /// What the Marker draws with; a highlighter starts out yellow.
    pub marker_color: InkColor,
    pub shape_figure: Figure,
    press: Option<Press>,
    /// Board as it was before the current drag first changed it.
    pending_undo: Option<Board>,
    /// Selection a Shift/Cmd marquee adds to.
    marquee_base: Vec<String>,
    /// Latest artboard point of an element resize drag.
    element_drag_pt: Option<Point>,
    last_pan_move: Option<Instant>,
    last_nudge: Option<(Vec<String>, Instant)>,
}

impl Default for CanvasInteraction {
    fn default() -> Self {
        Self::new()
    }
}

impl CanvasInteraction {
    pub fn new() -> Self {
        Self::with_camera(Camera::default())
    }

    pub fn with_camera(camera: Camera) -> Self {
        Self {
            camera,
            tool: ToolMode::Select,
            space_held: false,
            shift_held: false,
            cmd_held: false,
            alt_held: false,
            selected_cards: Vec::new(),
            hovered_card: None,
            active_artboard_id: None,
            hovered_element: None,
            selected_element: None,
            inline_editing: false,
            hovered_handle: None,
            drag: None,
            editing_card: None,
            last_click: None,
            velocity: Point::default(),
            ink_color: InkColor::default(),
            marker_color: InkColor::Yellow,
            shape_figure: Figure::Rect,
            press: None,
            pending_undo: None,
            marquee_base: Vec::new(),
            element_drag_pt: None,
            last_pan_move: None,
            last_nudge: None,
        }
    }

    // -- small state helpers ----------------------------------------------------------------

    /// Records the current modifier keys (call on every modifiers-changed event).
    pub fn set_modifiers(&mut self, shift: bool, cmd: bool, alt: bool) {
        self.shift_held = shift;
        self.cmd_held = cmd;
        self.alt_held = alt;
    }

    /// Space pressed/released (temporary hand tool).
    pub fn set_space_held(&mut self, held: bool) {
        self.space_held = held;
    }

    /// Whether Artboard Edit mode is active.
    pub fn is_artboard_editing(&self) -> bool {
        self.active_artboard_id.is_some()
    }

    /// Whether key presses should go to a text editor first (only `Escape` and `Cmd+Enter`
    /// are handled by [`Self::on_shortcut`] then).
    pub fn wants_text_input(&self) -> bool {
        self.inline_editing || self.editing_card.is_some()
    }

    /// The colour the active tool draws with.
    pub fn tool_color(&self) -> InkColor {
        if self.tool == ToolMode::Marker {
            self.marker_color
        } else {
            self.ink_color
        }
    }

    /// Picks the colour for the active tool; the marker keeps its own.
    pub fn set_tool_color(&mut self, color: InkColor) {
        if self.tool == ToolMode::Marker {
            self.marker_color = color;
        } else {
            self.ink_color = color;
        }
    }

    /// Gives the selected drawings and text `color`, as one undoable step.
    pub fn recolor_selection(
        &mut self,
        color: InkColor,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        let before = board.clone();
        let mut changed = false;
        for card in board
            .cards
            .iter_mut()
            .filter(|card| card.kind.has_ink_color() && self.selected_cards.contains(&card.id))
        {
            if card.color.unwrap_or_default() != color {
                card.color = Some(color);
                changed = true;
            }
        }
        if !changed {
            return Vec::new();
        }
        history.push(before);
        self.last_nudge = None;
        vec![AppCommand::SaveBoard]
    }

    /// Removes what the eraser touches on its way from `from` to `to`: drawings, shapes,
    /// text, notes and stickies. Artboards, images and areas are never erased. The board
    /// changes at once; the whole rub becomes one undo step when the pointer lifts.
    fn erase_along(&mut self, from: Point, to: Point, board: &mut Board) {
        let reach = ERASER_RADIUS / self.camera.z.max(1e-6);
        let steps = ((dist(from, to) / (reach * 0.5)).ceil() as usize).clamp(1, 400);
        let touched: Vec<String> = board
            .cards
            .iter()
            .filter(|card| {
                (0..=steps).any(|i| {
                    let t = i as f64 / steps as f64;
                    let at = Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
                    card_touched(card, at, reach)
                })
            })
            .map(|card| card.id.clone())
            .collect();
        if touched.is_empty() {
            return;
        }
        self.begin_board_change(board);
        board.delete_cards(&touched, None);
        self.selected_cards.retain(|id| !touched.contains(id));
        self.hovered_card = None;
        self.hovered_handle = None;
    }

    fn begin_card_text(&mut self, id: String, cmds: &mut Vec<AppCommand>) {
        self.editing_card = Some(id.clone());
        cmds.push(AppCommand::BeginCardTextEdit(id));
    }

    /// Closes the card text editor, keeping what was typed.
    fn end_card_text(&mut self, cmds: &mut Vec<AppCommand>) {
        if self.editing_card.take().is_some() {
            cmds.push(AppCommand::CommitCardTextEdit);
        }
    }

    /// The app closed the card text editor itself (its card is gone).
    pub fn card_text_edit_closed(&mut self) {
        self.editing_card = None;
    }

    pub fn screen_to_world(&self, screen: Point) -> Point {
        to_world(self.camera, screen)
    }

    pub fn world_to_screen(&self, world: Point) -> Point {
        canvas_model::to_screen(self.camera, world)
    }

    /// Switches tool. Any tool but Select/Hand leaves Artboard Edit mode first.
    pub fn set_tool(&mut self, tool: ToolMode) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let cmds = self.set_tool_inner(tool);
        self.finish(cmds, before)
    }

    fn set_tool_inner(&mut self, tool: ToolMode) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        self.end_card_text(&mut cmds);
        if !matches!(tool, ToolMode::Select | ToolMode::Hand) && self.active_artboard_id.is_some() {
            cmds.extend(self.exit_artboard_edit_inner());
        }
        self.tool = tool;
        cmds
    }

    /// The app's hover hit-test answer for the latest [`AppCommand::InspectArtboardHover`].
    pub fn set_hovered_element(&mut self, hit: Option<ElementHit>) {
        self.hovered_element = hit;
    }

    /// The app's answer for [`AppCommand::SelectArtboardElement`] (or any programmatic
    /// selection). Retargets a not-yet-moved element drag to the confirmed element.
    pub fn set_selected_element(&mut self, hit: Option<ElementHit>) -> Vec<AppCommand> {
        let before = self.selection_signature();
        if let Some(DragAction::NudgeElement {
            selector,
            accum_dx,
            accum_dy,
            ..
        }) = &mut self.drag
            && *accum_dx == 0.0
            && *accum_dy == 0.0
        {
            match &hit {
                Some(el) => selector.clone_from(&el.selector),
                None => self.drag = None,
            }
        }
        if hit.is_none() {
            self.inline_editing = false;
        }
        self.selected_element = hit;
        self.finish(Vec::new(), before)
    }

    /// Tell the machine whether the app's inline editor is open (e.g. `false` when
    /// [`AppCommand::BeginInlineTextEdit`] could not open one).
    pub fn set_inline_editing(&mut self, editing: bool) {
        self.inline_editing = editing && self.selected_element.is_some();
    }

    /// Enters Artboard Edit mode on an artboard card.
    pub fn enter_artboard_edit(&mut self, board: &Board, card_id: &str) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let cmds = self.enter_artboard_edit_inner(board, card_id);
        self.finish(cmds, before)
    }

    /// Leaves Artboard Edit mode (committing any inline edit); the artboard stays selected.
    pub fn exit_artboard_edit(&mut self) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let cmds = self.exit_artboard_edit_inner();
        self.finish(cmds, before)
    }

    fn enter_artboard_edit_inner(&mut self, board: &Board, card_id: &str) -> Vec<AppCommand> {
        let Some(card) = board.card(card_id) else {
            return Vec::new();
        };
        if card.kind != CardKind::Artboard {
            return Vec::new();
        }
        let mut cmds = Vec::new();
        if self.inline_editing {
            cmds.push(AppCommand::CommitInlineTextEdit);
        }
        self.inline_editing = false;
        self.active_artboard_id = Some(card.id.clone());
        self.selected_cards = vec![card.id.clone()];
        self.hovered_element = None;
        self.selected_element = None;
        self.hovered_handle = None;
        self.tool = ToolMode::Select;
        self.drag = None;
        self.press = None;
        cmds.push(AppCommand::EnterArtboardEdit(card.id.clone()));
        cmds
    }

    fn exit_artboard_edit_inner(&mut self) -> Vec<AppCommand> {
        let Some(id) = self.active_artboard_id.take() else {
            return Vec::new();
        };
        let mut cmds = Vec::new();
        if self.inline_editing {
            self.inline_editing = false;
            cmds.push(AppCommand::CommitInlineTextEdit);
        }
        self.hovered_element = None;
        self.selected_element = None;
        self.hovered_handle = None;
        self.element_drag_pt = None;
        if matches!(
            self.drag,
            Some(DragAction::NudgeElement { .. } | DragAction::ResizeElement { .. })
        ) {
            self.drag = None;
        }
        self.selected_cards = vec![id];
        cmds.push(AppCommand::ExitArtboardEdit);
        cmds
    }

    // -- camera -------------------------------------------------------------------------------

    /// Scroll input. Without Cmd/Ctrl it pans (two-finger trackpad swipe or mouse wheel; Shift
    /// turns a vertical wheel sideways); with Cmd/Ctrl it zooms about `cursor`.
    ///
    /// `dx`/`dy` follow winit's `MouseScrollDelta::PixelDelta` sign convention in logical
    /// points: positive moves the content right/down. (Convert `LineDelta` by ~40 pt/line.)
    pub fn on_wheel(&mut self, dx: f64, dy: f64, cursor: Point, is_cmd_or_ctrl: bool) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        // macOS delivers its own momentum phase as more scroll events.
        self.velocity = Point::default();
        if is_cmd_or_ctrl {
            let turn = (dy * WHEEL_ZOOM_SPEED).clamp(-WHEEL_ZOOM_MAX_STEP, WHEEL_ZOOM_MAX_STEP);
            if turn != 0.0 {
                self.camera = zoom_at(self.camera, cursor, self.camera.z * turn.exp());
            }
            return;
        }
        let (dx, dy) = if self.shift_held && dx == 0.0 {
            (dy, 0.0)
        } else {
            (dx, dy)
        };
        self.camera.x += dx;
        self.camera.y += dy;
    }

    /// Trackpad pinch (winit `PinchGesture` magnification delta; positive zooms in) about
    /// `cursor`.
    pub fn on_pinch(&mut self, delta: f64, cursor: Point) {
        if !delta.is_finite() {
            return;
        }
        self.velocity = Point::default();
        let factor = (1.0 + delta).max(0.05);
        self.camera = zoom_at(self.camera, cursor, self.camera.z * factor);
    }

    /// Advances a pan fling by `dt_secs`. Returns `true` while the camera is still gliding
    /// (keep requesting frames).
    pub fn tick_momentum(&mut self, dt_secs: f64) -> bool {
        if self.drag.is_some() || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return false;
        }
        if self.velocity.x.hypot(self.velocity.y) < MOMENTUM_MIN_SPEED {
            self.velocity = Point::default();
            return false;
        }
        let frames = (dt_secs * 120.0).min(12.0);
        let decay = MOMENTUM_DECAY.powf(frames);
        // Distance covered while decaying geometrically over `frames` frames.
        let travel = if (1.0 - MOMENTUM_DECAY).abs() < f64::EPSILON {
            frames
        } else {
            (1.0 - decay) / (1.0 - MOMENTUM_DECAY)
        };
        self.camera.x += self.velocity.x * travel;
        self.camera.y += self.velocity.y * travel;
        self.velocity = Point::new(self.velocity.x * decay, self.velocity.y * decay);
        true
    }

    /// Whether a fling is still running.
    pub fn is_animating(&self) -> bool {
        self.drag.is_none() && self.velocity.x.hypot(self.velocity.y) >= MOMENTUM_MIN_SPEED
    }

    /// Frames every card (`Shift+1`). An empty board resets to the default camera.
    pub fn fit_all(&mut self, board: &Board, viewport: (f64, f64)) {
        let rects: Vec<Rect> = board.cards.iter().map(fit_rect).collect();
        self.camera = match bounds(&rects) {
            Some(all) => fit(all, viewport.0, viewport.1, FIT_PADDING, FIT_ALL_MAX_ZOOM),
            None => Camera::default(),
        };
        self.velocity = Point::default();
    }

    /// Frames the selection (`Shift+2`): the selected element in Artboard Edit mode, else the
    /// active artboard, else the selected cards, else everything.
    pub fn fit_selection(&mut self, board: &Board, viewport: (f64, f64)) {
        self.velocity = Point::default();
        if let Some(card) = self.active_card(board) {
            let (rect, padding) = match &self.selected_element {
                Some(el) => (Self::element_world_rect(card, el.rect), FIT_PADDING / 2.0),
                None => (card.rect(), FIT_PADDING / 2.0),
            };
            self.camera = fit(rect, viewport.0, viewport.1, padding, MAX_ZOOM);
            return;
        }
        let rects: Vec<Rect> = board
            .cards
            .iter()
            .filter(|card| self.selected_cards.contains(&card.id))
            .map(fit_rect)
            .collect();
        match bounds(&rects) {
            Some(rect) => {
                self.camera = fit(
                    rect,
                    viewport.0,
                    viewport.1,
                    FIT_PADDING,
                    FIT_SELECTION_MAX_ZOOM,
                );
            }
            None => self.fit_all(board, viewport),
        }
    }

    /// `Shift+0`: 100% about the viewport centre. In Artboard Edit mode 100% means one artboard
    /// CSS pixel per screen point.
    pub fn reset_zoom(&mut self, board: &Board, viewport: (f64, f64)) {
        let z = self
            .active_card(board)
            .filter(|card| card.w > 0.0)
            .map(|card| f64::from(card.viewport_or_default()[0]) / card.w)
            .unwrap_or(1.0);
        let centre = Point::new(viewport.0 / 2.0, viewport.1 / 2.0);
        self.camera = zoom_at(self.camera, centre, z);
        self.velocity = Point::default();
    }

    /// Multiplies the zoom by `factor` about the viewport centre.
    pub fn zoom_by(&mut self, factor: f64, viewport: (f64, f64)) {
        let centre = Point::new(viewport.0 / 2.0, viewport.1 / 2.0);
        self.camera = zoom_at(self.camera, centre, self.camera.z * factor);
    }

    // -- pointer --------------------------------------------------------------------------------

    /// Primary button pressed at `screen_pt`.
    pub fn on_pointer_down(
        &mut self,
        screen_pt: Point,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        if self.drag.is_some() || self.press.is_some() {
            // A release went missing (focus loss mid-drag): finish that gesture first.
            cmds.extend(self.on_pointer_up(screen_pt, board, history));
        }
        let before = self.selection_signature();
        self.velocity = Point::default();
        self.last_pan_move = None;
        self.element_drag_pt = None;
        let world = to_world(self.camera, screen_pt);
        let now = Instant::now();

        if self.tool == ToolMode::Hand || self.space_held {
            self.press = Some(Press::new(screen_pt, self.tool));
            self.drag = Some(DragAction::Pan {
                last_screen: screen_pt,
            });
            return self.finish(cmds, before);
        }

        if let Some(id) = self.editing_card.clone() {
            if board
                .card(&id)
                .is_some_and(|card| card.rect().contains(world))
            {
                cmds.push(AppCommand::PlaceCardCaret {
                    at: world,
                    extend: self.shift_held,
                });
                let mut press = Press::new(screen_pt, self.tool);
                press.card_id = Some(id);
                press.text_select = true;
                self.press = Some(press);
                return self.finish(cmds, before);
            }
            // A press anywhere else keeps the text and goes on to do what it would have.
            self.end_card_text(&mut cmds);
        }

        if let Some(active_id) = self.active_artboard_id.clone() {
            match board.card(&active_id).cloned() {
                None => {
                    // The artboard vanished (deleted by an agent): drop out of edit mode.
                    if self.inline_editing {
                        self.inline_editing = false;
                        cmds.push(AppCommand::CancelInlineTextEdit);
                    }
                    cmds.extend(self.exit_artboard_edit_inner());
                    self.selected_cards.clear();
                }
                Some(card) if card.rect().contains(world) => {
                    self.artboard_press(&card, screen_pt, world, now, &mut cmds);
                    return self.finish(cmds, before);
                }
                Some(_) => {
                    // Pressing outside the artboard steps back out to the board.
                    cmds.extend(self.exit_artboard_edit_inner());
                }
            }
        }

        let mut press = Press::new(screen_pt, self.tool);
        match self.tool {
            ToolMode::Pen | ToolMode::Marker => {
                let style = if self.tool == ToolMode::Pen {
                    InkStyle::Pen
                } else {
                    InkStyle::Marker
                };
                self.drag = Some(DragAction::DrawInk {
                    points: vec![world],
                    style,
                });
            }
            ToolMode::Shape => {
                self.drag = Some(DragAction::CreateShape {
                    start_world: world,
                    current_world: world,
                    figure: self.shape_figure,
                });
            }
            ToolMode::Eraser => {
                self.erase_along(world, world, board);
                self.drag = Some(DragAction::Erase { last_world: world });
            }
            ToolMode::Area => {
                self.drag = Some(DragAction::CreateArea {
                    start_world: world,
                    current_world: world,
                });
            }
            ToolMode::Note | ToolMode::Idea | ToolMode::Text => {
                // Placed on release, under the pointer.
            }
            ToolMode::Connect => {
                if let Some(card) = Self::hit_test_card(board, world)
                    && is_connectable(card)
                {
                    press.card_id = Some(card.id.clone());
                    self.drag = Some(DragAction::WireConnect {
                        from_card_id: card.id.clone(),
                        current_world: world,
                    });
                }
            }
            ToolMode::Select | ToolMode::Hand => {
                self.select_press(&mut press, world, now, board, &mut cmds);
            }
        }
        if !cmds
            .iter()
            .any(|cmd| matches!(cmd, AppCommand::EnterArtboardEdit(_)))
        {
            self.press = Some(press);
        }
        self.finish(cmds, before)
    }

    fn select_press(
        &mut self,
        press: &mut Press,
        world: Point,
        now: Instant,
        board: &Board,
        cmds: &mut Vec<AppCommand>,
    ) {
        let additive = self.shift_held || self.cmd_held;
        press.additive = additive;

        // The grips of a lone selected card win over everything under them.
        if let [only] = self.selected_cards.as_slice()
            && let Some(card) = board.card(only)
            && card.kind != CardKind::Ink
            && let Some(handle) = Self::hit_test_resize_handle(card, world, self.camera.z)
        {
            press.card_id = Some(card.id.clone());
            press.was_selected = true;
            self.drag = Some(DragAction::ResizeCard {
                card_id: card.id.clone(),
                handle,
                start_world: world,
                orig: card.rect(),
            });
            return;
        }

        let Some((id, kind)) = self
            .pick_card(board, world)
            .map(|card| (card.id.clone(), card.kind))
        else {
            self.register_click(press.screen, None, now);
            self.marquee_base = if additive {
                self.selected_cards.clone()
            } else {
                Vec::new()
            };
            if !additive {
                self.selected_cards.clear();
            }
            self.drag = Some(DragAction::Marquee {
                start_world: world,
                current_world: world,
            });
            return;
        };

        let double = self.register_click(press.screen, Some(id.clone()), now);
        if double && kind == CardKind::Artboard && !additive {
            cmds.extend(self.enter_artboard_edit_inner(board, &id));
            return;
        }
        if double && matches!(kind, CardKind::Note | CardKind::Idea | CardKind::Text) && !additive {
            self.selected_cards = vec![id.clone()];
            press.card_id = Some(id.clone());
            press.text_select = true;
            self.begin_card_text(id, cmds);
            cmds.push(AppCommand::PlaceCardCaret {
                at: world,
                extend: false,
            });
            return;
        }
        let was_selected = self.selected_cards.contains(&id);
        press.card_id = Some(id.clone());
        press.was_selected = was_selected;
        if additive {
            if was_selected {
                self.selected_cards.retain(|sel| *sel != id);
                return;
            }
            self.selected_cards.push(id);
        } else if !was_selected {
            self.selected_cards = vec![id];
        }
        self.drag = Some(self.move_drag(board, world));
    }

    /// A press inside the artboard being edited.
    fn artboard_press(
        &mut self,
        card: &Card,
        screen: Point,
        world: Point,
        now: Instant,
        cmds: &mut Vec<AppCommand>,
    ) {
        let apt = Self::world_to_artboard(card, world);
        let card_id = card.id.clone();
        let mut press = Press::new(screen, self.tool);
        press.card_id = Some(card_id.clone());

        if self.inline_editing {
            if self.selected_element.as_ref().is_some_and(|el| {
                // Allow a small margin below/right so clicking a line that grew while typing
                // does not accidentally commit and close the editor.
                let pad = Rect::new(
                    el.rect.x - 8.0,
                    el.rect.y - 6.0,
                    el.rect.w + 40.0,
                    el.rect.h + 48.0,
                );
                pad.contains(apt)
            }) {
                cmds.push(AppCommand::PlaceInlineCaret {
                    card_id,
                    artboard_pt: apt,
                    extend: self.shift_held,
                });
                press.text_select = true;
                self.press = Some(press);
                return;
            }
            self.inline_editing = false;
            cmds.push(AppCommand::CommitInlineTextEdit);
        }

        if let Some(el) = &self.selected_element
            && let Some(handle) = Self::hit_test_handle_rect(
                Self::element_world_rect(card, el.rect),
                world,
                self.camera.z,
            )
        {
            self.drag = Some(DragAction::ResizeElement {
                card_id,
                selector: el.selector.clone(),
                handle,
                start_artboard_pt: apt,
                orig: el.rect,
            });
            self.element_drag_pt = Some(apt);
            self.press = Some(press);
            return;
        }

        let double = self.register_click(screen, Some(card_id.clone()), now);
        // The selected element keeps the press unless a different (deeper) element is
        // hovered right there, in which case the click picks that one instead.
        let on_selected = self.selected_element.as_ref().is_some_and(|sel| {
            sel.rect.contains(apt)
                && self
                    .hovered_element
                    .as_ref()
                    .is_none_or(|hov| same_element(hov, sel) || !hov.rect.contains(apt))
        });
        if on_selected {
            let el = self.selected_element.clone().expect("checked above");
            if double && el.editable_text {
                self.inline_editing = true;
                cmds.push(AppCommand::BeginInlineTextEdit {
                    card_id: card_id.clone(),
                    element: el,
                });
                cmds.push(AppCommand::PlaceInlineCaret {
                    card_id,
                    artboard_pt: apt,
                    extend: false,
                });
                return;
            }
            self.drag = Some(DragAction::NudgeElement {
                card_id,
                selector: el.selector,
                start_artboard_pt: apt,
                accum_dx: 0.0,
                accum_dy: 0.0,
            });
            self.press = Some(press);
            return;
        }

        cmds.push(AppCommand::SelectArtboardElement {
            card_id: card_id.clone(),
            artboard_pt: apt,
        });
        let hovered = self
            .hovered_element
            .clone()
            .filter(|el| el.rect.contains(apt));
        if let Some(el) = &hovered {
            self.drag = Some(DragAction::NudgeElement {
                card_id,
                selector: el.selector.clone(),
                start_artboard_pt: apt,
                accum_dx: 0.0,
                accum_dy: 0.0,
            });
        }
        self.selected_element = hovered;
        self.press = Some(press);
    }

    /// Pointer moved (pressed or not) to `screen_pt`.
    pub fn on_pointer_move(&mut self, screen_pt: Point, board: &mut Board) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let mut cmds = Vec::new();
        let world = to_world(self.camera, screen_pt);
        let moved = match &mut self.press {
            Some(press) => {
                if !press.moved && dist(press.screen, screen_pt) >= DRAG_THRESHOLD {
                    press.moved = true;
                }
                press.moved
            }
            None => false,
        };

        if self.press.as_ref().is_some_and(|press| press.text_select) {
            if self.editing_card.is_some() {
                if moved {
                    cmds.push(AppCommand::PlaceCardCaret {
                        at: world,
                        extend: true,
                    });
                }
            } else if let Some(card) = self.active_card(board) {
                cmds.push(AppCommand::PlaceInlineCaret {
                    card_id: card.id.clone(),
                    artboard_pt: Self::world_to_artboard(card, world),
                    extend: true,
                });
            }
            return self.finish(cmds, before);
        }

        match self.drag.take() {
            Some(drag) => {
                self.drag = Some(self.update_drag(drag, screen_pt, world, moved, board));
            }
            None if self.press.is_none() => self.update_hover(world, board, &mut cmds),
            None => {}
        }
        self.finish(cmds, before)
    }

    fn update_drag(
        &mut self,
        drag: DragAction,
        screen: Point,
        world: Point,
        moved: bool,
        board: &mut Board,
    ) -> DragAction {
        match drag {
            DragAction::Pan { last_screen } => {
                let (dx, dy) = (screen.x - last_screen.x, screen.y - last_screen.y);
                self.camera.x += dx;
                self.camera.y += dy;
                let now = Instant::now();
                let frames = self
                    .last_pan_move
                    .map(|t| (now.duration_since(t).as_secs_f64() * 120.0).max(0.5))
                    .unwrap_or(1.0);
                let blended = Point::new(
                    self.velocity.x * 0.4 + dx / frames * 0.6,
                    self.velocity.y * 0.4 + dy / frames * 0.6,
                );
                self.velocity = clamp_speed(blended);
                self.last_pan_move = Some(now);
                DragAction::Pan {
                    last_screen: screen,
                }
            }
            DragAction::MoveCards {
                start_world,
                origins,
                area_members,
            } => {
                if moved {
                    self.begin_board_change(board);
                    let (dx, dy) = (world.x - start_world.x, world.y - start_world.y);
                    for (id, origin) in origins.iter().chain(area_members.iter()) {
                        if let Some(card) = board.card_mut(id) {
                            card.x = (origin.x + dx).round();
                            card.y = (origin.y + dy).round();
                        }
                    }
                }
                DragAction::MoveCards {
                    start_world,
                    origins,
                    area_members,
                }
            }
            DragAction::ResizeCard {
                card_id,
                handle,
                start_world,
                orig,
            } => {
                if moved {
                    self.begin_board_change(board);
                    let keep = self.shift_held;
                    if let Some(card) = board.card_mut(&card_id) {
                        // Text scales with its card, so its card keeps its shape too.
                        let keep = keep
                            || matches!(
                                card.kind,
                                CardKind::Artboard | CardKind::Image | CardKind::Text
                            );
                        let rect = resized_rect(
                            orig,
                            handle,
                            world.x - start_world.x,
                            world.y - start_world.y,
                            keep,
                            min_card_size(card.kind),
                        );
                        card.x = rect.x.round();
                        card.y = rect.y.round();
                        card.w = rect.w.round();
                        card.h = rect.h.round();
                    }
                }
                DragAction::ResizeCard {
                    card_id,
                    handle,
                    start_world,
                    orig,
                }
            }
            DragAction::Marquee { start_world, .. } => {
                if moved {
                    let rect = rect_between(start_world, world);
                    let mut picked = self.marquee_base.clone();
                    for card in &board.cards {
                        let hit = if card.kind == CardKind::Area {
                            encloses(rect, card.rect())
                        } else {
                            intersects(card.rect(), rect)
                        };
                        if hit && !picked.contains(&card.id) {
                            picked.push(card.id.clone());
                        }
                    }
                    self.selected_cards = picked;
                }
                DragAction::Marquee {
                    start_world,
                    current_world: world,
                }
            }
            DragAction::CreateArea { start_world, .. } => DragAction::CreateArea {
                start_world,
                current_world: world,
            },
            DragAction::CreateShape {
                start_world,
                figure,
                ..
            } => DragAction::CreateShape {
                start_world,
                current_world: if self.shift_held {
                    constrain(start_world, world, figure)
                } else {
                    world
                },
                figure,
            },
            DragAction::Erase { last_world } => {
                self.erase_along(last_world, world, board);
                DragAction::Erase { last_world: world }
            }
            DragAction::DrawInk { mut points, style } => {
                let far_enough = points
                    .last()
                    .is_none_or(|last| dist(*last, world) * self.camera.z >= INK_MIN_STEP);
                if far_enough {
                    points.push(world);
                }
                DragAction::DrawInk { points, style }
            }
            DragAction::WireConnect { from_card_id, .. } => {
                self.hovered_card = Self::hit_test_card(board, world)
                    .filter(|card| card.id != from_card_id && is_connectable(card))
                    .map(|card| card.id.clone());
                DragAction::WireConnect {
                    from_card_id,
                    current_world: world,
                }
            }
            DragAction::NudgeElement {
                card_id,
                selector,
                start_artboard_pt,
                accum_dx,
                accum_dy,
            } => {
                let (mut dx, mut dy) = (accum_dx, accum_dy);
                if moved && let Some(card) = board.card(&card_id) {
                    let apt = Self::world_to_artboard(card, world);
                    dx = (apt.x - start_artboard_pt.x).round();
                    dy = (apt.y - start_artboard_pt.y).round();
                    if self.shift_held {
                        if dx.abs() >= dy.abs() {
                            dy = 0.0;
                        } else {
                            dx = 0.0;
                        }
                    }
                }
                DragAction::NudgeElement {
                    card_id,
                    selector,
                    start_artboard_pt,
                    accum_dx: dx,
                    accum_dy: dy,
                }
            }
            DragAction::ResizeElement {
                card_id,
                selector,
                handle,
                start_artboard_pt,
                orig,
            } => {
                if let Some(card) = board.card(&card_id) {
                    self.element_drag_pt = Some(Self::world_to_artboard(card, world));
                }
                DragAction::ResizeElement {
                    card_id,
                    selector,
                    handle,
                    start_artboard_pt,
                    orig,
                }
            }
        }
    }

    fn update_hover(&mut self, world: Point, board: &Board, cmds: &mut Vec<AppCommand>) {
        if let Some(card) = self.active_card(board)
            && card.rect().contains(world)
        {
            let apt = Self::world_to_artboard(card, world);
            self.hovered_card = Some(card.id.clone());
            self.hovered_handle = self.selected_element.as_ref().and_then(|el| {
                Self::hit_test_handle_rect(
                    Self::element_world_rect(card, el.rect),
                    world,
                    self.camera.z,
                )
            });
            cmds.push(AppCommand::InspectArtboardHover {
                card_id: card.id.clone(),
                artboard_pt: apt,
            });
            return;
        }
        self.hovered_element = None;
        self.hovered_card = self
            .hit_test_card_or_header(board, world)
            .map(|card| card.id.clone());
        self.hovered_handle = match (self.tool, self.selected_cards.as_slice()) {
            (ToolMode::Select, [only]) if self.active_artboard_id.is_none() => board
                .card(only)
                .filter(|card| card.kind != CardKind::Ink)
                .and_then(|card| Self::hit_test_resize_handle(card, world, self.camera.z)),
            _ => None,
        };
    }

    /// Primary button released at `screen_pt`.
    pub fn on_pointer_up(
        &mut self,
        screen_pt: Point,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let mut cmds = Vec::new();
        let world = to_world(self.camera, screen_pt);
        let press = self.press.take();
        let moved = press
            .as_ref()
            .is_some_and(|press| press.moved || dist(press.screen, screen_pt) >= DRAG_THRESHOLD);

        match self.drag.take() {
            Some(DragAction::Pan { .. }) => {
                let fresh = self
                    .last_pan_move
                    .is_some_and(|t| t.elapsed() <= MOMENTUM_STALE);
                if !fresh {
                    self.velocity = Point::default();
                }
            }
            Some(DragAction::MoveCards { .. }) => {
                if self.commit_board_change(history) {
                    cmds.push(AppCommand::SaveBoard);
                } else if let Some(press) = &press
                    && let Some(id) = &press.card_id
                    && press.was_selected
                    && !press.additive
                    && self.selected_cards.len() > 1
                {
                    // A click on one card of a multi-selection narrows to that card.
                    self.selected_cards = vec![id.clone()];
                }
            }
            Some(DragAction::ResizeCard { .. }) => {
                if self.commit_board_change(history) {
                    cmds.push(AppCommand::SaveBoard);
                }
            }
            Some(DragAction::Marquee { .. }) => self.marquee_base.clear(),
            Some(DragAction::CreateArea { start_world, .. }) => {
                let rect = rect_between(start_world, world);
                if rect.w >= MIN_AREA_SIZE.0 && rect.h >= MIN_AREA_SIZE.1 {
                    let number = board
                        .cards
                        .iter()
                        .filter(|card| card.kind == CardKind::Area)
                        .count()
                        + 1;
                    let input = CardAddInput::new(CardKind::Area)
                        .at(rect.x.round(), rect.y.round())
                        .sized(rect.w.round(), rect.h.round())
                        .exact()
                        .titled(format!("Area {number}"));
                    self.create_card(board, history, input, &mut cmds);
                    self.tool = ToolMode::Select;
                }
            }
            Some(DragAction::CreateShape {
                start_world,
                figure,
                ..
            }) => {
                let end = if self.shift_held {
                    constrain(start_world, world, figure)
                } else {
                    world
                };
                let dragged = dist(
                    canvas_model::to_screen(self.camera, start_world),
                    canvas_model::to_screen(self.camera, end),
                ) > SHAPE_DRAG_MIN;
                if dragged {
                    let input = shape_input(start_world, end, figure, self.ink_color);
                    self.create_card(board, history, input, &mut cmds);
                    self.tool = ToolMode::Select;
                } else {
                    self.selected_cards = Self::hit_test_card(board, world)
                        .map(|card| vec![card.id.clone()])
                        .unwrap_or_default();
                }
            }
            Some(DragAction::Erase { .. }) => {
                if self.commit_board_change(history) {
                    cmds.push(AppCommand::SaveBoard);
                }
            }
            Some(DragAction::DrawInk { mut points, style }) => {
                if points
                    .last()
                    .is_some_and(|last| dist(*last, world) * self.camera.z >= INK_MIN_STEP)
                {
                    points.push(world);
                }
                if points.len() >= 2 {
                    let color = match style {
                        InkStyle::Pen => self.ink_color,
                        InkStyle::Marker => self.marker_color,
                    };
                    let input = ink_input(&points, style, color);
                    let before_board = board.clone();
                    if board.add_card(input, None).is_ok() {
                        history.push(before_board);
                        self.last_nudge = None;
                        cmds.push(AppCommand::SaveBoard);
                    }
                }
            }
            Some(DragAction::WireConnect { from_card_id, .. }) => {
                self.hovered_card = None;
                let target = Self::hit_test_card(board, world)
                    .filter(|card| card.id != from_card_id && is_connectable(card))
                    .map(|card| card.id.clone());
                if let Some(to) = target {
                    let before_board = board.clone();
                    let edges = board.edges.len();
                    if board.connect(&from_card_id, &to).is_ok() && board.edges.len() > edges {
                        history.push(before_board);
                        self.last_nudge = None;
                        cmds.push(AppCommand::SaveBoard);
                    }
                }
            }
            Some(DragAction::NudgeElement {
                card_id,
                selector,
                accum_dx,
                accum_dy,
                ..
            }) => {
                if moved && (accum_dx != 0.0 || accum_dy != 0.0) {
                    cmds.push(AppCommand::PushUndo);
                    cmds.push(AppCommand::PatchElementNudge {
                        card_id,
                        selector,
                        dx: accum_dx,
                        dy: accum_dy,
                    });
                    if let Some(el) = &mut self.selected_element {
                        el.rect.x += accum_dx;
                        el.rect.y += accum_dy;
                    }
                }
            }
            Some(DragAction::ResizeElement {
                card_id,
                selector,
                handle,
                start_artboard_pt,
                orig,
            }) => {
                let current = board
                    .card(&card_id)
                    .map(|card| Self::world_to_artboard(card, world))
                    .or(self.element_drag_pt)
                    .unwrap_or(start_artboard_pt);
                self.element_drag_pt = None;
                let rect = round_rect(resized_rect(
                    orig,
                    handle,
                    current.x - start_artboard_pt.x,
                    current.y - start_artboard_pt.y,
                    self.shift_held,
                    (1.0, 1.0),
                ));
                let horizontal = handle.moves_left() || handle.moves_right();
                let vertical = handle.moves_top() || handle.moves_bottom();
                let w = (horizontal || self.shift_held).then_some(rect.w);
                let h = (vertical || self.shift_held).then_some(rect.h);
                let resized = w.is_some_and(|w| w != orig.w.round())
                    || h.is_some_and(|h| h != orig.h.round());
                if moved && resized {
                    cmds.push(AppCommand::PushUndo);
                    cmds.push(AppCommand::PatchElementResize {
                        card_id: card_id.clone(),
                        selector: selector.clone(),
                        w,
                        h,
                    });
                    // Left/top grips keep the opposite edge where it was.
                    let (dx, dy) = (rect.x - orig.x.round(), rect.y - orig.y.round());
                    if dx != 0.0 || dy != 0.0 {
                        cmds.push(AppCommand::PatchElementNudge {
                            card_id,
                            selector,
                            dx,
                            dy,
                        });
                    }
                    if let Some(el) = &mut self.selected_element {
                        el.rect = rect;
                    }
                }
            }
            None => {
                if let Some(press) = &press
                    && matches!(press.tool, ToolMode::Note | ToolMode::Idea)
                    && self.tool == press.tool
                    && self.active_artboard_id.is_none()
                {
                    let (kind, w) = if press.tool == ToolMode::Idea {
                        (CardKind::Idea, 220.0)
                    } else {
                        (CardKind::Note, 240.0)
                    };
                    let input = CardAddInput::new(kind)
                        .at((world.x - w / 2.0).round(), (world.y - 20.0).round())
                        .sized(w, 160.0)
                        .exact();
                    self.tool = ToolMode::Select;
                    // A new note is typed into straight away.
                    if let Some(id) = self.create_card(board, history, input, &mut cmds) {
                        self.begin_card_text(id, &mut cmds);
                    }
                } else if let Some(press) = &press
                    && press.tool == ToolMode::Text
                    && self.tool == ToolMode::Text
                    && self.active_artboard_id.is_none()
                {
                    // Text starts 18 px tall on screen whatever the zoom, so it can be read
                    // where it is typed. The card is one empty line until the app fits it.
                    let size = (TEXT_SCREEN_SIZE / self.camera.z.max(1e-6))
                        .round()
                        .clamp(6.0, 400.0);
                    let line = size * TEXT_LINE;
                    let mut input = CardAddInput::new(CardKind::Text)
                        .at(world.x.round(), (world.y - line / 2.0).round())
                        .sized(size * 0.4, line)
                        .exact();
                    input.color = Some(self.ink_color);
                    self.tool = ToolMode::Select;
                    if let Some(id) = self.create_card(board, history, input, &mut cmds) {
                        self.begin_card_text(id, &mut cmds);
                    }
                }
            }
        }
        self.finish(cmds, before)
    }

    /// Abandons the drag in progress, putting moved/resized cards back.
    pub fn cancel_drag(&mut self, board: &mut Board) -> Vec<AppCommand> {
        let before = self.selection_signature();
        let cmds = self.cancel_drag_inner(board);
        self.finish(cmds, before)
    }

    fn cancel_drag_inner(&mut self, board: &mut Board) -> Vec<AppCommand> {
        match self.drag.take() {
            Some(DragAction::MoveCards {
                origins,
                area_members,
                ..
            }) => {
                for (id, origin) in origins.iter().chain(area_members.iter()) {
                    if let Some(card) = board.card_mut(id) {
                        card.x = origin.x;
                        card.y = origin.y;
                    }
                }
            }
            Some(DragAction::ResizeCard { card_id, orig, .. }) => {
                if let Some(card) = board.card_mut(&card_id) {
                    card.x = orig.x;
                    card.y = orig.y;
                    card.w = orig.w;
                    card.h = orig.h;
                }
            }
            Some(DragAction::Marquee { .. }) => {
                self.selected_cards = std::mem::take(&mut self.marquee_base);
            }
            Some(DragAction::Erase { .. }) => {
                // What was rubbed out so far comes back.
                if let Some(before) = self.pending_undo.take() {
                    *board = before;
                }
            }
            _ => {}
        }
        self.pending_undo = None;
        self.press = None;
        self.element_drag_pt = None;
        self.hovered_card = None;
        Vec::new()
    }

    // -- keyboard ---------------------------------------------------------------------------

    /// A key press with its modifiers. `key` is the logical key: a character (`"v"`, `"!"`,
    /// Cyrillic `"м"`…) or a named key (`"Escape"`, `"Enter"`, `"Backspace"`, `"Delete"`,
    /// `"ArrowLeft"`, `"Digit1"`…), any case. `viewport` is the window size in logical points.
    ///
    /// While [`Self::wants_text_input`] only `Escape` (commit; `Shift+Escape` discards) and
    /// `Cmd+Enter` (commit) are handled; route other keys to the inline editor.
    #[allow(clippy::too_many_arguments)]
    pub fn on_shortcut(
        &mut self,
        key: &str,
        cmd: bool,
        shift: bool,
        alt: bool,
        board: &mut Board,
        viewport: (f64, f64),
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        self.set_modifiers(shift, cmd, alt);
        let before = self.selection_signature();
        let mut cmds = Vec::new();
        let key = normalize_key(key);
        let k = key.as_str();

        if k == "escape" {
            self.escape(board, shift, &mut cmds);
            return self.finish(cmds, before);
        }
        if self.editing_card.is_some() {
            if cmd && k == "enter" {
                self.end_card_text(&mut cmds);
            }
            return self.finish(cmds, before);
        }
        if self.inline_editing {
            if cmd && k == "enter" {
                self.inline_editing = false;
                cmds.push(AppCommand::CommitInlineTextEdit);
            }
            return self.finish(cmds, before);
        }
        let editing_artboard = self.active_artboard_id.is_some();

        if cmd {
            match (k, shift) {
                ("z", false) => self.undo(board, history, &mut cmds),
                ("z", true) | ("y", _) => self.redo(board, history, &mut cmds),
                ("e", false) => cmds.push(AppCommand::ExportPdf),
                ("l", true) => cmds.push(AppCommand::ToggleTheme),
                ("c", true) => {
                    if let Some(pin) = self.selected_element_pin(board) {
                        cmds.push(AppCommand::CopyElementRef(pin));
                    }
                }
                ("h", true) => {
                    if editing_artboard && self.selected_element.is_some() {
                        cmds.push(AppCommand::PushUndo);
                        cmds.push(AppCommand::HideSelectedElement);
                    }
                }
                ("a", false) => {
                    if !editing_artboard {
                        self.selected_cards =
                            board.cards.iter().map(|card| card.id.clone()).collect();
                    }
                }
                ("b", false) => self.toggle_style(board, "font-weight", &mut cmds),
                ("i", false) => self.toggle_style(board, "font-style", &mut cmds),
                ("0", _) => {
                    self.reset_zoom(board, viewport);
                    cmds.push(AppCommand::ResetZoom);
                }
                ("=" | "+", _) => self.zoom_by(KEY_ZOOM_STEP, viewport),
                ("-", _) => self.zoom_by(1.0 / KEY_ZOOM_STEP, viewport),
                _ => {}
            }
            return self.finish(cmds, before);
        }
        if alt {
            return self.finish(cmds, before);
        }
        if shift {
            match k {
                "1" => {
                    self.fit_all(board, viewport);
                    cmds.push(AppCommand::FitAll);
                    return self.finish(cmds, before);
                }
                "2" => {
                    self.fit_selection(board, viewport);
                    cmds.push(AppCommand::FitSelection);
                    return self.finish(cmds, before);
                }
                "0" => {
                    self.reset_zoom(board, viewport);
                    cmds.push(AppCommand::ResetZoom);
                    return self.finish(cmds, before);
                }
                _ => {}
            }
        }

        let step = if shift { NUDGE_STEP_LARGE } else { NUDGE_STEP };
        match k {
            "enter" => self.enter_key(board, &mut cmds),
            "delete" | "backspace" => self.delete_selection(board, history, &mut cmds),
            "arrowleft" => self.nudge(-step, 0.0, board, history, &mut cmds),
            "arrowright" => self.nudge(step, 0.0, board, history, &mut cmds),
            "arrowup" => self.nudge(0.0, -step, board, history, &mut cmds),
            "arrowdown" => self.nudge(0.0, step, board, history, &mut cmds),
            "=" | "+" => self.zoom_by(KEY_ZOOM_STEP, viewport),
            "-" => self.zoom_by(1.0 / KEY_ZOOM_STEP, viewport),
            "m" => match self.selected_element_pin(board) {
                Some(pin) => cmds.push(AppCommand::PinAgentMention(pin)),
                None if !editing_artboard => cmds.extend(self.set_tool_inner(ToolMode::Marker)),
                None => {}
            },
            other => {
                if let Some(tool) = tool_for_key(other) {
                    cmds.extend(self.set_tool_inner(tool));
                }
            }
        }
        self.finish(cmds, before)
    }

    /// Esc steps out one level: drag → inline edit → element selection → Artboard Edit mode →
    /// card selection → tool.
    fn escape(&mut self, board: &mut Board, discard: bool, cmds: &mut Vec<AppCommand>) {
        if self.drag.is_some() {
            cmds.extend(self.cancel_drag_inner(board));
        } else if self.editing_card.take().is_some() {
            cmds.push(if discard {
                AppCommand::CancelCardTextEdit
            } else {
                AppCommand::CommitCardTextEdit
            });
        } else if self.inline_editing {
            self.inline_editing = false;
            cmds.push(if discard {
                AppCommand::CancelInlineTextEdit
            } else {
                AppCommand::CommitInlineTextEdit
            });
        } else if self.selected_element.is_some() {
            self.selected_element = None;
            self.hovered_handle = None;
        } else if self.active_artboard_id.is_some() {
            cmds.extend(self.exit_artboard_edit_inner());
        } else if !self.selected_cards.is_empty() {
            self.selected_cards.clear();
            self.hovered_handle = None;
        } else {
            self.tool = ToolMode::Select;
        }
    }

    fn enter_key(&mut self, board: &Board, cmds: &mut Vec<AppCommand>) {
        if let Some(card_id) = self.active_artboard_id.clone() {
            if let Some(el) = self.selected_element.clone()
                && el.editable_text
            {
                self.inline_editing = true;
                cmds.push(AppCommand::BeginInlineTextEdit {
                    card_id,
                    element: el,
                });
            }
            return;
        }
        if let [only] = self.selected_cards.as_slice() {
            let id = only.clone();
            cmds.extend(self.enter_artboard_edit_inner(board, &id));
        }
    }

    fn delete_selection(
        &mut self,
        board: &mut Board,
        history: &mut History<Board>,
        cmds: &mut Vec<AppCommand>,
    ) {
        if self.active_artboard_id.is_some() {
            if self.selected_element.take().is_some() {
                self.hovered_element = None;
                self.hovered_handle = None;
                self.drag = None;
                self.pending_undo = None;
                cmds.push(AppCommand::PushUndo);
                cmds.push(AppCommand::DeleteSelectedElement);
            }
            return;
        }
        if self.selected_cards.is_empty() {
            return;
        }
        let before_board = board.clone();
        let gone = board.delete_cards(&self.selected_cards, None);
        if !gone.is_empty() {
            history.push(before_board);
            self.last_nudge = None;
            cmds.push(AppCommand::SaveBoard);
        }
        self.drag = None;
        self.pending_undo = None;
        self.selected_cards.clear();
        self.hovered_card = None;
        self.hovered_handle = None;
    }

    fn nudge(
        &mut self,
        dx: f64,
        dy: f64,
        board: &mut Board,
        history: &mut History<Board>,
        cmds: &mut Vec<AppCommand>,
    ) {
        if let Some(card_id) = self.active_artboard_id.clone() {
            if let Some(el) = &mut self.selected_element {
                el.rect.x += dx;
                el.rect.y += dy;
                cmds.push(AppCommand::PushUndo);
                cmds.push(AppCommand::PatchElementNudge {
                    card_id,
                    selector: el.selector.clone(),
                    dx,
                    dy,
                });
            }
            return;
        }
        if self.selected_cards.is_empty() {
            return;
        }
        let moving = self.moving_ids(board);
        if moving.is_empty() {
            return;
        }
        let ids = self.selected_cards.clone();
        let coalesce = self
            .last_nudge
            .as_ref()
            .is_some_and(|(prev, at)| *prev == ids && at.elapsed() < NUDGE_COALESCE);
        if !coalesce {
            history.push(board.clone());
        }
        self.last_nudge = Some((ids, Instant::now()));
        for id in &moving {
            if let Some(card) = board.card_mut(id) {
                card.x += dx;
                card.y += dy;
            }
        }
        cmds.push(AppCommand::SaveBoard);
    }

    fn undo(
        &mut self,
        board: &mut Board,
        history: &mut History<Board>,
        cmds: &mut Vec<AppCommand>,
    ) {
        if self.active_artboard_id.is_some() {
            cmds.push(AppCommand::Undo);
            return;
        }
        if let Some(previous) = history.undo(board) {
            *board = previous;
            self.after_history_jump(board);
            cmds.push(AppCommand::SaveBoard);
        } else {
            cmds.push(AppCommand::Undo);
        }
    }

    fn redo(
        &mut self,
        board: &mut Board,
        history: &mut History<Board>,
        cmds: &mut Vec<AppCommand>,
    ) {
        if self.active_artboard_id.is_some() {
            cmds.push(AppCommand::Redo);
            return;
        }
        if let Some(next) = history.redo(board) {
            *board = next;
            self.after_history_jump(board);
            cmds.push(AppCommand::SaveBoard);
        } else {
            cmds.push(AppCommand::Redo);
        }
    }

    fn after_history_jump(&mut self, board: &Board) {
        self.last_nudge = None;
        self.drag = None;
        self.pending_undo = None;
        self.selected_cards
            .retain(|id| board.cards.iter().any(|card| card.id == *id));
        if self
            .hovered_card
            .as_ref()
            .is_some_and(|id| board.card(id).is_none())
        {
            self.hovered_card = None;
        }
    }

    /// Cmd+B / Cmd+I on the selected element: flips bold / italic as an inline style.
    fn toggle_style(&mut self, board: &Board, prop: &str, cmds: &mut Vec<AppCommand>) {
        let Some(card) = self.active_card(board) else {
            return;
        };
        let card_id = card.id.clone();
        let Some(el) = &mut self.selected_element else {
            return;
        };
        let current = el.styles.get(prop).map(|v| v.trim().to_ascii_lowercase());
        let value = match prop {
            "font-weight" => {
                let bold = current.as_deref().is_some_and(|v| {
                    v == "bold" || v == "bolder" || v.parse::<f64>().is_ok_and(|w| w >= 600.0)
                });
                if bold { "400" } else { "700" }
            }
            _ => {
                let italic = current
                    .as_deref()
                    .is_some_and(|v| v.starts_with("italic") || v.starts_with("oblique"));
                if italic { "normal" } else { "italic" }
            }
        };
        el.styles.insert(prop.to_string(), value.to_string());
        cmds.push(AppCommand::PushUndo);
        cmds.push(AppCommand::PatchElementStyle {
            card_id,
            selector: el.selector.clone(),
            prop: prop.to_string(),
            value: Some(value.to_string()),
        });
    }

    // -- queries for the renderer -----------------------------------------------------------

    /// The selected element as a pin (for `Cmd+Shift+C`, `M`, and server selection sync).
    pub fn selected_element_pin(&self, board: &Board) -> Option<ElementPin> {
        let card = self.active_card(board)?;
        let el = self.selected_element.as_ref()?;
        Some(ElementPin {
            artboard_id: card.id.clone(),
            file: card.html_path.clone().unwrap_or_default(),
            selector: el.selector.clone(),
            tag: el.tag.clone(),
            line: el.line,
            byte_span: el.byte_span,
            text_span: el.text_span,
            rect: el.rect,
        })
    }

    /// World-space rubber band of a marquee or Area-tool drag.
    pub fn marquee_rect(&self) -> Option<Rect> {
        match &self.drag {
            Some(
                DragAction::Marquee {
                    start_world,
                    current_world,
                }
                | DragAction::CreateArea {
                    start_world,
                    current_world,
                },
            ) => Some(rect_between(*start_world, *current_world)),
            _ => None,
        }
    }

    /// Live box (artboard CSS px) of the element being dragged or resized, for the overlay.
    pub fn element_drag_preview(&self) -> Option<Rect> {
        match &self.drag {
            Some(DragAction::NudgeElement {
                accum_dx, accum_dy, ..
            }) => self.selected_element.as_ref().map(|el| {
                Rect::new(
                    el.rect.x + accum_dx,
                    el.rect.y + accum_dy,
                    el.rect.w,
                    el.rect.h,
                )
            }),
            Some(DragAction::ResizeElement {
                handle,
                start_artboard_pt,
                orig,
                ..
            }) => {
                let current = self.element_drag_pt.unwrap_or(*start_artboard_pt);
                Some(round_rect(resized_rect(
                    *orig,
                    *handle,
                    current.x - start_artboard_pt.x,
                    current.y - start_artboard_pt.y,
                    self.shift_held,
                    (1.0, 1.0),
                )))
            }
            _ => None,
        }
    }

    /// Cursor to show for the current state.
    pub fn cursor_hint(&self) -> CursorHint {
        match &self.drag {
            Some(DragAction::Pan { .. }) => CursorHint::Grabbing,
            Some(DragAction::MoveCards { .. } | DragAction::NudgeElement { .. }) => {
                CursorHint::Move
            }
            Some(
                DragAction::ResizeCard { handle, .. } | DragAction::ResizeElement { handle, .. },
            ) => CursorHint::Resize(*handle),
            Some(_) => CursorHint::Crosshair,
            None if self.space_held || self.tool == ToolMode::Hand => CursorHint::Grab,
            None if self.inline_editing => CursorHint::Text,
            None => match (self.hovered_handle, self.tool) {
                (Some(handle), _) => CursorHint::Resize(handle),
                (
                    None,
                    ToolMode::Pen
                    | ToolMode::Marker
                    | ToolMode::Eraser
                    | ToolMode::Shape
                    | ToolMode::Area
                    | ToolMode::Note
                    | ToolMode::Idea,
                ) => CursorHint::Crosshair,
                (None, ToolMode::Text) => CursorHint::Text,
                (None, ToolMode::Connect) if self.hovered_card.is_some() => CursorHint::Pointer,
                (None, ToolMode::Connect) => CursorHint::Crosshair,
                _ => CursorHint::Default,
            },
        }
    }

    // -- geometry -----------------------------------------------------------------------------

    /// World point → CSS px inside `card`'s HTML viewport.
    pub fn world_to_artboard(card: &Card, world_pt: Point) -> Point {
        let [vw, vh] = card.viewport_or_default();
        let sx = if card.w > 0.0 {
            f64::from(vw) / card.w
        } else {
            1.0
        };
        let sy = if card.h > 0.0 {
            f64::from(vh) / card.h
        } else {
            1.0
        };
        Point::new((world_pt.x - card.x) * sx, (world_pt.y - card.y) * sy)
    }

    /// CSS px inside `card`'s HTML viewport → world point.
    pub fn artboard_to_world(card: &Card, artboard_pt: Point) -> Point {
        let [vw, vh] = card.viewport_or_default();
        let sx = card.w / f64::from(vw.max(1));
        let sy = card.h / f64::from(vh.max(1));
        Point::new(card.x + artboard_pt.x * sx, card.y + artboard_pt.y * sy)
    }

    /// An element box (artboard CSS px) in world space.
    pub fn element_world_rect(card: &Card, rect: Rect) -> Rect {
        let [vw, vh] = card.viewport_or_default();
        let sx = card.w / f64::from(vw.max(1));
        let sy = card.h / f64::from(vh.max(1));
        Rect::new(
            card.x + rect.x * sx,
            card.y + rect.y * sy,
            rect.w * sx,
            rect.h * sy,
        )
    }

    /// Topmost card under a world point. Drawings (ink, shapes, text) are painted over the
    /// cards, so one whose stroke, outline or text is under the point comes first. Then the
    /// cards (artboards, images, notes, ideas), then a drawing whose bounds merely contain
    /// the point, then areas; within a layer later cards are on top. Areas are grabbed by
    /// their name tab above the box (the inside belongs to the marquee), the innermost tab
    /// winning when areas nest.
    pub fn hit_test_card<'a>(board: &'a Board, world_pt: Point) -> Option<&'a Card> {
        board
            .cards
            .iter()
            .rev()
            .find(|card| is_drawing(card) && card_touched(card, world_pt, DRAWING_SLACK))
            .or_else(|| {
                board
                    .cards
                    .iter()
                    .rev()
                    .find(|card| !card.kind.is_floating() && card.rect().contains(world_pt))
            })
            .or_else(|| {
                board
                    .cards
                    .iter()
                    .rev()
                    .find(|card| is_drawing(card) && drawing_rect(card).contains(world_pt))
            })
            .or_else(|| {
                board
                    .cards
                    .iter()
                    .filter(|card| {
                        card.kind == CardKind::Area && area_tab_rect(card).contains(world_pt)
                    })
                    .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
            })
    }

    /// The resize grip of `card` under `world_pt`, if any (`zoom` sizes the grab radius).
    ///
    /// Text has corner grips only, and smaller ones on small text: it resizes in proportion,
    /// so its edges do nothing, and its middle has to stay free to grab and double-click
    /// however small it is on screen.
    pub fn hit_test_resize_handle(card: &Card, world_pt: Point, zoom: f64) -> Option<ResizeHandle> {
        if card.kind != CardKind::Text {
            return Self::hit_test_handle_rect(card.rect(), world_pt, zoom);
        }
        let rect = card.rect();
        let tol = (HANDLE_HIT_RADIUS / zoom.max(1e-6)).min(rect.w.min(rect.h) / 4.0);
        ResizeHandle::ALL.into_iter().find(|handle| {
            let at = handle.position(rect);
            handle.is_corner()
                && (world_pt.x - at.x).abs() <= tol
                && (world_pt.y - at.y).abs() <= tol
        })
    }

    /// The resize grip of a world rect under `world_pt`: corners first, then anywhere along an
    /// edge, within [`HANDLE_HIT_RADIUS`] screen points.
    pub fn hit_test_handle_rect(rect: Rect, world_pt: Point, zoom: f64) -> Option<ResizeHandle> {
        let tol = HANDLE_HIT_RADIUS / zoom.max(1e-6);
        let near = |a: f64, b: f64| (a - b).abs() <= tol;
        let within_x = world_pt.x >= rect.x - tol && world_pt.x <= rect.right() + tol;
        let within_y = world_pt.y >= rect.y - tol && world_pt.y <= rect.bottom() + tol;
        for handle in ResizeHandle::ALL {
            let at = handle.position(rect);
            let hit = if handle.is_corner() {
                near(world_pt.x, at.x) && near(world_pt.y, at.y)
            } else if handle.moves_top() || handle.moves_bottom() {
                near(world_pt.y, at.y) && within_x
            } else {
                near(world_pt.x, at.x) && within_y
            };
            if hit {
                return Some(handle);
            }
        }
        None
    }

    // -- internals ----------------------------------------------------------------------------

    fn active_card<'a>(&self, board: &'a Board) -> Option<&'a Card> {
        board.card(self.active_artboard_id.as_deref()?)
    }

    /// [`Self::hit_test_card`], plus the 24 screen-px title strip drawn above each artboard card
    /// (matching `scene.rs` `draw_artboard_header`, visible when the card is at least 56 px wide).
    fn hit_test_card_or_header<'a>(&self, board: &'a Board, world: Point) -> Option<&'a Card> {
        Self::hit_test_card(board, world).or_else(|| {
            let z = self.camera.z;
            if !z.is_finite() || z <= 0.0 {
                return None;
            }
            let header_h = 24.0 / z;
            board.cards.iter().rev().find(|card| {
                card.kind == CardKind::Artboard
                    && card.w * z >= 56.0
                    && Rect::new(card.x, card.y - header_h, card.w, header_h).contains(world)
            })
        })
    }

    /// [`Self::hit_test_card_or_header`], except a selected drawing stays grabbable over a card beneath.
    fn pick_card<'a>(&self, board: &'a Board, world: Point) -> Option<&'a Card> {
        board
            .cards
            .iter()
            .rev()
            .find(|card| {
                is_drawing(card)
                    && self.selected_cards.contains(&card.id)
                    && drawing_rect(card).contains(world)
            })
            .or_else(|| self.hit_test_card_or_header(board, world))
    }

    /// The selected cards plus every card sitting in a selected area, without repeats.
    fn moving_ids(&self, board: &Board) -> Vec<String> {
        let (origins, members) = self.moving_sets(board);
        origins
            .into_iter()
            .chain(members)
            .map(|(id, _)| id)
            .collect()
    }

    fn moving_sets(&self, board: &Board) -> (Vec<(String, Point)>, Vec<(String, Point)>) {
        let origins: Vec<(String, Point)> = board
            .cards
            .iter()
            .filter(|card| self.selected_cards.contains(&card.id))
            .map(|card| (card.id.clone(), Point::new(card.x, card.y)))
            .collect();
        let mut held: HashSet<String> = origins.iter().map(|(id, _)| id.clone()).collect();
        let mut members = Vec::new();
        for info in areas(board) {
            if !held.contains(&info.id) || !self.selected_cards.contains(&info.id) {
                continue;
            }
            for id in info.cards {
                if held.insert(id.clone())
                    && let Some(card) = board.card(&id)
                {
                    members.push((id, Point::new(card.x, card.y)));
                }
            }
        }
        (origins, members)
    }

    fn move_drag(&self, board: &Board, world: Point) -> DragAction {
        let (origins, area_members) = self.moving_sets(board);
        DragAction::MoveCards {
            start_world: world,
            origins,
            area_members,
        }
    }

    fn register_click(&mut self, screen: Point, key: Option<String>, now: Instant) -> bool {
        let double = self.last_click.as_ref().is_some_and(|(at, when, prev)| {
            *prev == key
                && now.saturating_duration_since(*when) <= DOUBLE_CLICK_INTERVAL
                && dist(*at, screen) <= DOUBLE_CLICK_SLOP
        });
        self.last_click = if double {
            None
        } else {
            Some((screen, now, key))
        };
        double
    }

    fn begin_board_change(&mut self, board: &Board) {
        if self.pending_undo.is_none() {
            self.pending_undo = Some(board.clone());
        }
    }

    fn commit_board_change(&mut self, history: &mut History<Board>) -> bool {
        match self.pending_undo.take() {
            Some(before) => {
                history.push(before);
                self.last_nudge = None;
                true
            }
            None => false,
        }
    }

    fn create_card(
        &mut self,
        board: &mut Board,
        history: &mut History<Board>,
        input: CardAddInput,
        cmds: &mut Vec<AppCommand>,
    ) -> Option<String> {
        let before = board.clone();
        let card = board.add_card(input, None).ok()?;
        history.push(before);
        self.last_nudge = None;
        self.selected_cards = vec![card.id.clone()];
        cmds.push(AppCommand::SaveBoard);
        Some(card.id)
    }

    fn selection_signature(&self) -> SelectionSignature {
        (
            self.selected_cards.clone(),
            self.active_artboard_id.clone(),
            self.selected_element
                .as_ref()
                .map(|el| (el.node_id, el.selector.clone())),
        )
    }

    /// Appends [`AppCommand::SyncSelectionToServer`] when the selection changed.
    fn finish(&self, mut cmds: Vec<AppCommand>, before: SelectionSignature) -> Vec<AppCommand> {
        if self.selection_signature() != before
            && !cmds
                .iter()
                .any(|cmd| matches!(cmd, AppCommand::SyncSelectionToServer))
        {
            cmds.push(AppCommand::SyncSelectionToServer);
        }
        cmds
    }
}

/// `orig` resized by dragging `handle` by (`dx`, `dy`), never below `min`; the opposite edge
/// stays put. `keep_aspect` locks the width/height ratio (corners follow the larger change).
pub fn resized_rect(
    orig: Rect,
    handle: ResizeHandle,
    dx: f64,
    dy: f64,
    keep_aspect: bool,
    min: (f64, f64),
) -> Rect {
    let horizontal = handle.moves_left() || handle.moves_right();
    let vertical = handle.moves_top() || handle.moves_bottom();
    let mut w = if handle.moves_left() {
        orig.w - dx
    } else if handle.moves_right() {
        orig.w + dx
    } else {
        orig.w
    };
    let mut h = if handle.moves_top() {
        orig.h - dy
    } else if handle.moves_bottom() {
        orig.h + dy
    } else {
        orig.h
    };
    w = w.max(min.0);
    h = h.max(min.1);
    if keep_aspect && orig.w > 0.0 && orig.h > 0.0 {
        let ratio = orig.w / orig.h;
        let by_width = if horizontal && vertical {
            (w / orig.w - 1.0).abs() >= (h / orig.h - 1.0).abs()
        } else {
            horizontal
        };
        if by_width {
            h = w / ratio;
        } else {
            w = h * ratio;
        }
        if w < min.0 {
            w = min.0;
            h = w / ratio;
        }
        if h < min.1 {
            h = min.1;
            w = h * ratio;
        }
    }
    let x = if handle.moves_left() {
        orig.right() - w
    } else {
        orig.x
    };
    let y = if handle.moves_top() {
        orig.bottom() - h
    } else {
        orig.y
    };
    Rect::new(x, y, w, h)
}

/// Board tool for a plain (lower-case, Latin) shortcut key.
fn tool_for_key(key: &str) -> Option<ToolMode> {
    Some(match key {
        "v" => ToolMode::Select,
        "h" => ToolMode::Hand,
        "a" => ToolMode::Area,
        "n" => ToolMode::Note,
        "i" => ToolMode::Idea,
        "t" => ToolMode::Text,
        "c" => ToolMode::Connect,
        "p" => ToolMode::Pen,
        "e" => ToolMode::Eraser,
        "s" => ToolMode::Shape,
        _ => return None,
    })
}

/// Lower-cases a logical key, folds aliases (`Esc`, `Return`, `Left`, `Digit1`, Shift-digit
/// symbols) and maps the Russian ЙЦУКЕН layout onto the QWERTY keys it shares.
fn normalize_key(key: &str) -> String {
    let lower = key.to_lowercase();
    let named = match lower.as_str() {
        "esc" | "escape" => "escape",
        "return" | "enter" | "numpadenter" | "\r" | "\n" => "enter",
        "del" | "delete" | "forwarddelete" => "delete",
        "backspace" | "\u{8}" => "backspace",
        "left" | "arrowleft" => "arrowleft",
        "right" | "arrowright" => "arrowright",
        "up" | "arrowup" => "arrowup",
        "down" | "arrowdown" => "arrowdown",
        "digit0" | ")" => "0",
        "digit1" | "!" => "1",
        "digit2" | "@" | "\"" => "2",
        "equal" | "plus" => "=",
        "minus" => "-",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && let Some(latin) = cyrillic_to_qwerty(c)
    {
        return latin.to_string();
    }
    lower
}

fn cyrillic_to_qwerty(c: char) -> Option<char> {
    Some(match c {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        _ => return None,
    })
}

fn dist(a: Point, b: Point) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

fn rect_between(a: Point, b: Point) -> Rect {
    Rect::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (a.x - b.x).abs(),
        (a.y - b.y).abs(),
    )
}

fn round_rect(r: Rect) -> Rect {
    Rect::new(r.x.round(), r.y.round(), r.w.round(), r.h.round())
}

fn encloses(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

fn same_element(a: &ElementHit, b: &ElementHit) -> bool {
    a.node_id == b.node_id && a.selector == b.selector
}

/// Cards that are marks on the board, not boxes: picked by their own bounds, under the boxes.
fn is_drawing(card: &Card) -> bool {
    matches!(card.kind, CardKind::Ink | CardKind::Shape | CardKind::Text)
}

fn is_connectable(card: &Card) -> bool {
    !matches!(card.kind, CardKind::Ink | CardKind::Area)
}

/// Whether a pointer at `at`, reaching `reach` world units around itself, is on `card` as it
/// is drawn. Strokes and outlines are tested as the lines they are, not by their bounding
/// box, so a point beside a diagonal stroke or inside an empty frame is not on it. Artboards,
/// images and areas never count: this is for the marks and notes laid over them.
fn card_touched(card: &Card, at: Point, reach: f64) -> bool {
    let rect = card.rect();
    let world = |pair: &[f64]| Point::new(card.x + pair[0], card.y + pair[1]);
    let near_path = |points: &[Point], closed: bool, slack: f64| {
        let n = points.len();
        match n {
            0 => false,
            1 => dist(points[0], at) <= slack,
            _ => (0..if closed { n } else { n - 1 })
                .any(|i| dist_to_segment(at, points[i], points[(i + 1) % n]) <= slack),
        }
    };
    match card.kind {
        CardKind::Note | CardKind::Idea | CardKind::Text => rect.contains(at),
        CardKind::Ink => {
            let half_width = if card.ink == Some(InkStyle::Marker) {
                7.0
            } else {
                1.5
            };
            let points: Vec<Point> = card
                .points
                .as_deref()
                .unwrap_or_default()
                .chunks_exact(2)
                .map(world)
                .collect();
            near_path(&points, false, reach + half_width)
        }
        CardKind::Shape => {
            let figure = card.figure.unwrap_or(Figure::Rect);
            if card.fill == Some(true) && !matches!(figure, Figure::Line | Figure::Arrow) {
                return rect.contains(at);
            }
            let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            let outline: Vec<Point> = match figure {
                Figure::Line | Figure::Arrow => match card.points.as_deref() {
                    Some(p) if p.len() >= 4 => vec![world(&p[..2]), world(&p[p.len() - 2..])],
                    _ => vec![
                        Point::new(rect.x, rect.y),
                        Point::new(rect.right(), rect.bottom()),
                    ],
                },
                Figure::Rect => vec![
                    Point::new(rect.x, rect.y),
                    Point::new(rect.right(), rect.y),
                    Point::new(rect.right(), rect.bottom()),
                    Point::new(rect.x, rect.bottom()),
                ],
                Figure::Triangle => vec![
                    Point::new(cx, rect.y),
                    Point::new(rect.right(), rect.bottom()),
                    Point::new(rect.x, rect.bottom()),
                ],
                Figure::Diamond => vec![
                    Point::new(cx, rect.y),
                    Point::new(rect.right(), cy),
                    Point::new(cx, rect.bottom()),
                    Point::new(rect.x, cy),
                ],
                // The ellipse as 48 chords, and the star as the renderer draws it.
                Figure::Ellipse => (0..48)
                    .map(|k| {
                        let a = f64::from(k) * std::f64::consts::TAU / 48.0;
                        Point::new(cx + a.cos() * rect.w / 2.0, cy + a.sin() * rect.h / 2.0)
                    })
                    .collect(),
                Figure::Star => (0..10)
                    .map(|k| {
                        let a = -std::f64::consts::FRAC_PI_2
                            + f64::from(k) * std::f64::consts::PI / 5.0;
                        let r = if k % 2 == 0 { 1.0 } else { 0.42 };
                        Point::new(
                            cx + a.cos() * rect.w / 2.0 * r,
                            cy + a.sin() * rect.h / 2.0 * r + rect.h / 2.0 * 0.06,
                        )
                    })
                    .collect(),
            };
            let closed = !matches!(figure, Figure::Line | Figure::Arrow);
            near_path(&outline, closed, reach + 1.5)
        }
        CardKind::Artboard | CardKind::Image | CardKind::Area => false,
    }
}

/// Distance from `p` to the segment `a`–`b`.
fn dist_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 <= f64::EPSILON {
        return dist(p, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    dist(p, Point::new(a.x + dx * t, a.y + dy * t))
}

/// A drawing's grab box: its bounds with a little slack so thin strokes stay clickable.
fn drawing_rect(card: &Card) -> Rect {
    let r = card.rect();
    Rect::new(
        r.x - DRAWING_SLACK,
        r.y - DRAWING_SLACK,
        r.w + DRAWING_SLACK * 2.0,
        r.h + DRAWING_SLACK * 2.0,
    )
}

/// The name tab above an area's box.
fn area_tab_rect(area: &Card) -> Rect {
    Rect::new(area.x, area.y - AREA_TAB, area.w, AREA_TAB)
}

/// What a card occupies on screen for framing (areas include their tab).
fn fit_rect(card: &Card) -> Rect {
    if card.kind == CardKind::Area {
        Rect::new(card.x, card.y - AREA_TAB, card.w, card.h + AREA_TAB)
    } else {
        card.rect()
    }
}

/// Smallest size a card of `kind` resizes down to (world px).
fn min_card_size(kind: CardKind) -> (f64, f64) {
    match kind {
        CardKind::Area => MIN_AREA_SIZE,
        CardKind::Shape | CardKind::Ink => (12.0, 12.0),
        CardKind::Text => (4.0, 8.0),
        CardKind::Note | CardKind::Idea => (140.0, 48.0),
        CardKind::Artboard | CardKind::Image => (80.0, 45.0),
    }
}

fn clamp_speed(v: Point) -> Point {
    let speed = v.x.hypot(v.y);
    if speed > MOMENTUM_MAX_SPEED {
        let k = MOMENTUM_MAX_SPEED / speed;
        Point::new(v.x * k, v.y * k)
    } else {
        v
    }
}

/// Shift-drag constraint: square boxes, and 45° steps for lines and arrows.
fn constrain(start: Point, end: Point, figure: Figure) -> Point {
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    if matches!(figure, Figure::Line | Figure::Arrow) {
        let length = dx.hypot(dy);
        let step = std::f64::consts::FRAC_PI_4;
        let angle = (dy.atan2(dx) / step).round() * step;
        return Point::new(
            start.x + length * angle.cos(),
            start.y + length * angle.sin(),
        );
    }
    let side = dx.abs().max(dy.abs());
    Point::new(
        start.x + side * if dx < 0.0 { -1.0 } else { 1.0 },
        start.y + side * if dy < 0.0 { -1.0 } else { 1.0 },
    )
}

/// A new shape card spanning `start`→`end`; lines and arrows keep their direction as points
/// relative to the card's top-left.
fn shape_input(start: Point, end: Point, figure: Figure, color: InkColor) -> CardAddInput {
    let rect = rect_between(start, end);
    let (x, y) = (rect.x.round(), rect.y.round());
    let mut input = CardAddInput::new(CardKind::Shape)
        .at(x, y)
        .sized(rect.w.round().max(1.0), rect.h.round().max(1.0))
        .exact();
    input.figure = Some(figure);
    input.color = Some(color);
    input.fill = Some(false);
    if matches!(figure, Figure::Line | Figure::Arrow) {
        input.points = Some(vec![
            (start.x - x).round(),
            (start.y - y).round(),
            (end.x - x).round(),
            (end.y - y).round(),
        ]);
    }
    input
}

/// A new ink card holding `points` (world) as a polyline relative to its top-left, padded by
/// half the stroke so the card's bounds cover the drawn ink.
fn ink_input(points: &[Point], style: InkStyle, color: InkColor) -> CardAddInput {
    let pad = match style {
        InkStyle::Pen => 3.0,
        InkStyle::Marker => 8.0,
    };
    let (mut left, mut top) = (f64::INFINITY, f64::INFINITY);
    let (mut right, mut bottom) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in points {
        left = left.min(p.x);
        top = top.min(p.y);
        right = right.max(p.x);
        bottom = bottom.max(p.y);
    }
    let (x, y) = ((left - pad).floor(), (top - pad).floor());
    let (w, h) = ((right + pad).ceil() - x, (bottom + pad).ceil() - y);
    let relative = points
        .iter()
        .flat_map(|p| {
            [
                ((p.x - x) * 10.0).round() / 10.0,
                ((p.y - y) * 10.0).round() / 10.0,
            ]
        })
        .collect();
    let mut input = CardAddInput::new(CardKind::Ink)
        .at(x, y)
        .sized(w, h)
        .exact();
    input.points = Some(relative);
    input.ink = Some(style);
    input.color = Some(color);
    input
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use canvas_model::geometry::to_screen;
    use canvas_model::{ByteSpan, ElementHit};

    use super::*;

    const VIEWPORT: (f64, f64) = (1200.0, 800.0);

    fn card(id: &str, kind: CardKind, x: f64, y: f64, w: f64, h: f64) -> Card {
        let mut card = Card::new(kind, Rect::new(x, y, w, h));
        card.id = id.to_string();
        card
    }

    fn artboard(id: &str, x: f64, y: f64) -> Card {
        let mut card = card(id, CardKind::Artboard, x, y, 480.0, 270.0);
        card.viewport = Some([1920, 1080]);
        card.html_path = Some("slides/01-title.html".into());
        card
    }

    fn board(cards: Vec<Card>) -> Board {
        Board {
            cards,
            edges: Vec::new(),
            ..Board::default()
        }
    }

    /// Camera where screen == world.
    fn identity() -> CanvasInteraction {
        CanvasInteraction::with_camera(Camera {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        })
    }

    fn element(selector: &str, rect: Rect, editable: bool) -> ElementHit {
        ElementHit {
            node_id: 7,
            tag: "h1".into(),
            id_attr: None,
            classes: Vec::new(),
            selector: selector.into(),
            rect,
            text: Some("Hello".into()),
            byte_span: ByteSpan::new(120, 160),
            text_span: Some(ByteSpan::new(124, 129)),
            style_attr_span: None,
            open_tag_insert_pos: 123,
            line: 3,
            styles: BTreeMap::new(),
            editable_text: editable,
        }
    }

    fn click(
        it: &mut CanvasInteraction,
        at: Point,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        let mut cmds = it.on_pointer_down(at, board, history);
        cmds.extend(it.on_pointer_up(at, board, history));
        cmds
    }

    fn drag(
        it: &mut CanvasInteraction,
        from: Point,
        to: Point,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        let mut cmds = it.on_pointer_down(from, board, history);
        let mid = Point::new((from.x + to.x) / 2.0, (from.y + to.y) / 2.0);
        cmds.extend(it.on_pointer_move(mid, board));
        cmds.extend(it.on_pointer_move(to, board));
        cmds.extend(it.on_pointer_up(to, board, history));
        cmds
    }

    fn key(
        it: &mut CanvasInteraction,
        k: &str,
        cmd: bool,
        shift: bool,
        board: &mut Board,
        history: &mut History<Board>,
    ) -> Vec<AppCommand> {
        it.on_shortcut(k, cmd, shift, false, board, VIEWPORT, history)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    /// Artboard `art` at (100, 100), 480×270 for a 1920×1080 viewport (4 CSS px per world px),
    /// in Artboard Edit mode with `h1` (CSS 200,100 800×160 → world 150,125 200×40) selected.
    fn editing_with_element() -> (CanvasInteraction, Board, History<Board>, ElementHit) {
        let mut board = board(vec![artboard("art", 100.0, 100.0)]);
        let mut history = History::default();
        let mut it = identity();
        let el = element("body > h1", Rect::new(200.0, 100.0, 800.0, 160.0), true);
        it.enter_artboard_edit(&board, "art");
        it.set_hovered_element(Some(el.clone()));
        click(&mut it, Point::new(200.0, 140.0), &mut board, &mut history);
        it.last_click = None;
        assert_eq!(it.selected_element.as_ref(), Some(&el));
        (it, board, history, el)
    }

    // -- camera --------------------------------------------------------------------------------

    #[test]
    fn trackpad_two_finger_scroll_pans() {
        let mut it = CanvasInteraction::new();
        let start = it.camera;
        it.on_wheel(30.0, -20.0, Point::new(400.0, 300.0), false);
        assert!(close(it.camera.x, start.x + 30.0));
        assert!(close(it.camera.y, start.y - 20.0));
        assert!(close(it.camera.z, start.z));

        // Shift turns a plain vertical mouse wheel sideways.
        it.shift_held = true;
        it.on_wheel(0.0, 15.0, Point::new(400.0, 300.0), false);
        assert!(close(it.camera.x, start.x + 45.0));
        assert!(close(it.camera.y, start.y - 20.0));
    }

    #[test]
    fn cmd_scroll_zooms_about_the_cursor() {
        let mut it = CanvasInteraction::new();
        let cursor = Point::new(640.0, 360.0);
        let anchor = it.screen_to_world(cursor);
        let z = it.camera.z;
        it.on_wheel(0.0, 10.0, cursor, true);
        assert!(close(it.camera.z, z * 0.1f64.exp()));
        let after = it.screen_to_world(cursor);
        assert!(close(after.x, anchor.x) && close(after.y, anchor.y));

        // Scrolling the other way zooms out; huge deltas are capped per event.
        it.on_wheel(0.0, -10_000.0, cursor, true);
        assert!(close(
            it.camera.z,
            z * 0.1f64.exp() * (-WHEEL_ZOOM_MAX_STEP).exp()
        ));
    }

    #[test]
    fn pinch_zooms_at_cursor_and_clamps() {
        let mut it = CanvasInteraction::new();
        let cursor = Point::new(300.0, 200.0);
        let anchor = it.screen_to_world(cursor);
        it.on_pinch(0.5, cursor);
        assert!(close(it.camera.z, 0.45 * 1.5));
        let after = it.screen_to_world(cursor);
        assert!(close(after.x, anchor.x) && close(after.y, anchor.y));

        for _ in 0..40 {
            it.on_pinch(0.5, cursor);
        }
        assert!(close(it.camera.z, MAX_ZOOM));
        let after = it.screen_to_world(cursor);
        assert!(close(after.x, anchor.x) && close(after.y, anchor.y));
    }

    #[test]
    fn hand_drag_pans_then_flings_with_decaying_momentum() {
        let mut board = board(Vec::new());
        let mut history = History::default();
        let mut it = identity();
        it.tool = ToolMode::Hand;
        it.on_pointer_down(Point::new(100.0, 100.0), &mut board, &mut history);
        assert_eq!(it.cursor_hint(), CursorHint::Grabbing);
        it.on_pointer_move(Point::new(150.0, 130.0), &mut board);
        // Released right after the last move (pinned so a slow test machine can't go stale).
        it.last_pan_move = Some(Instant::now());
        it.on_pointer_up(Point::new(150.0, 130.0), &mut board, &mut history);
        assert!(close(it.camera.x, 50.0) && close(it.camera.y, 30.0));
        assert!(it.is_animating());

        // A pan that came to rest before release does not fling.
        let mut still = identity();
        still.tool = ToolMode::Hand;
        still.on_pointer_down(Point::new(0.0, 0.0), &mut board, &mut history);
        still.on_pointer_move(Point::new(40.0, 0.0), &mut board);
        still.last_pan_move = Some(Instant::now() - Duration::from_millis(200));
        still.on_pointer_up(Point::new(40.0, 0.0), &mut board, &mut history);
        assert!(!still.is_animating());

        let mut frames = 0;
        let mut last_speed = f64::INFINITY;
        while it.tick_momentum(1.0 / 120.0) {
            let speed = it.velocity.x.hypot(it.velocity.y);
            assert!(speed < last_speed);
            last_speed = speed;
            frames += 1;
            assert!(frames < 1000, "momentum never settled");
        }
        assert!(it.camera.x > 50.0 && it.camera.y > 30.0);
        assert!(!it.is_animating());
    }

    #[test]
    fn space_drag_pans_with_any_tool() {
        let mut board = board(vec![card("n", CardKind::Note, 0.0, 0.0, 200.0, 200.0)]);
        let mut history = History::default();
        let mut it = identity();
        it.tool = ToolMode::Pen;
        it.set_space_held(true);
        drag(
            &mut it,
            Point::new(50.0, 50.0),
            Point::new(80.0, 10.0),
            &mut board,
            &mut history,
        );
        assert!(close(it.camera.x, 30.0) && close(it.camera.y, -40.0));
        assert_eq!(board.cards.len(), 1, "no ink drawn while space-panning");
        assert_eq!(board.cards[0].x, 0.0, "cards stay put while panning");
    }

    #[test]
    fn shift_1_fits_everything_on_screen() {
        let mut board = board(vec![
            card("a", CardKind::Note, -500.0, -300.0, 200.0, 100.0),
            card("b", CardKind::Note, 2500.0, 1400.0, 200.0, 100.0),
        ]);
        let mut history = History::default();
        let mut it = CanvasInteraction::new();
        let cmds = key(&mut it, "!", false, true, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::FitAll]);
        assert!(it.camera.z <= FIT_ALL_MAX_ZOOM);
        for card in &board.cards {
            let tl = to_screen(it.camera, Point::new(card.x, card.y));
            let br = to_screen(it.camera, Point::new(card.x + card.w, card.y + card.h));
            assert!(tl.x >= FIT_PADDING - 1e-6 && tl.y >= FIT_PADDING - 1e-6);
            assert!(br.x <= VIEWPORT.0 - FIT_PADDING + 1e-6);
            assert!(br.y <= VIEWPORT.1 - FIT_PADDING + 1e-6);
        }
        // "Digit1" works too, and a tiny board is not blown up past 100%.
        let mut small = Board {
            cards: vec![card("c", CardKind::Note, 0.0, 0.0, 100.0, 50.0)],
            edges: Vec::new(),
            ..Board::default()
        };
        key(&mut it, "Digit1", false, true, &mut small, &mut history);
        assert!(close(it.camera.z, 1.0));
    }

    #[test]
    fn shift_2_fits_the_selection_and_falls_back_to_all() {
        let mut board = board(vec![
            card("a", CardKind::Note, 0.0, 0.0, 200.0, 100.0),
            card("b", CardKind::Note, 4000.0, 3000.0, 400.0, 200.0),
        ]);
        let mut history = History::default();
        let mut it = CanvasInteraction::new();
        it.selected_cards = vec!["b".into()];
        let cmds = key(&mut it, "@", false, true, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::FitSelection]);
        let expected = ((VIEWPORT.0 - 2.0 * FIT_PADDING) / 400.0)
            .min((VIEWPORT.1 - 2.0 * FIT_PADDING) / 200.0)
            .min(FIT_SELECTION_MAX_ZOOM);
        assert!(close(it.camera.z, expected));
        let centre = to_screen(it.camera, Point::new(4200.0, 3100.0));
        assert!(close(centre.x, VIEWPORT.0 / 2.0) && close(centre.y, VIEWPORT.1 / 2.0));

        it.selected_cards.clear();
        key(&mut it, "2", false, true, &mut board, &mut history);
        let mut all = CanvasInteraction::new();
        all.fit_all(&board, VIEWPORT);
        assert_eq!(it.camera, all.camera);
    }

    #[test]
    fn shift_0_resets_to_100_percent_about_the_centre() {
        let mut board = board(vec![artboard("art", 0.0, 0.0)]);
        let mut history = History::default();
        let mut it = CanvasInteraction::new();
        let centre = Point::new(VIEWPORT.0 / 2.0, VIEWPORT.1 / 2.0);
        let anchor = it.screen_to_world(centre);
        let cmds = key(&mut it, ")", false, true, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::ResetZoom]);
        assert!(close(it.camera.z, 1.0));
        let after = it.screen_to_world(centre);
        assert!(close(after.x, anchor.x) && close(after.y, anchor.y));

        // In Artboard Edit mode 100% is one CSS pixel per screen point.
        it.enter_artboard_edit(&board, "art");
        key(&mut it, "0", false, true, &mut board, &mut history);
        assert!(close(it.camera.z, 4.0));
    }

    // -- hit testing --------------------------------------------------------------------------

    #[test]
    fn hit_test_puts_cards_above_drawings_above_areas() {
        let board = board(vec![
            card("area", CardKind::Area, 0.0, 0.0, 1000.0, 1000.0),
            artboard("art", 100.0, 100.0),
            card("ink", CardKind::Ink, 150.0, 150.0, 50.0, 50.0),
            card("shape", CardKind::Shape, 690.0, 690.0, 30.0, 30.0),
            card("inner", CardKind::Area, 600.0, 600.0, 300.0, 300.0),
        ]);
        let hit = |x, y| {
            CanvasInteraction::hit_test_card(&board, Point::new(x, y)).map(|c| c.id.as_str())
        };
        assert_eq!(
            hit(160.0, 160.0),
            Some("art"),
            "artboard above ink drawn over it"
        );
        assert_eq!(hit(700.0, 700.0), Some("shape"));
        assert_eq!(
            hit(500.0, 500.0),
            None,
            "an area's inside belongs to the marquee"
        );
        assert_eq!(
            hit(10.0, -10.0),
            Some("area"),
            "areas are grabbed by their tab"
        );
        assert_eq!(
            hit(650.0, 590.0),
            Some("inner"),
            "inner area's tab wins when nested"
        );
        assert_eq!(hit(2000.0, 2000.0), None);
    }

    #[test]
    fn resize_handles_hit_corners_then_edges_scaled_by_zoom() {
        let c = card("c", CardKind::Note, 0.0, 0.0, 100.0, 100.0);
        let at = |x, y, z| CanvasInteraction::hit_test_resize_handle(&c, Point::new(x, y), z);
        assert_eq!(at(0.0, 0.0, 1.0), Some(ResizeHandle::TopLeft));
        assert_eq!(at(104.0, 103.0, 1.0), Some(ResizeHandle::BottomRight));
        assert_eq!(at(50.0, 0.0, 1.0), Some(ResizeHandle::Top));
        assert_eq!(at(100.0, 50.0, 1.0), Some(ResizeHandle::Right));
        assert_eq!(at(30.0, 102.0, 1.0), Some(ResizeHandle::Bottom));
        assert_eq!(at(50.0, 50.0, 1.0), None);
        assert_eq!(at(-10.0, 50.0, 1.0), None);
        // At 50% zoom the grab radius doubles in world units.
        assert_eq!(at(-10.0, 50.0, 0.5), Some(ResizeHandle::Left));
    }

    #[test]
    fn world_to_artboard_maps_into_css_pixels() {
        let art = artboard("art", 100.0, 100.0);
        let p = CanvasInteraction::world_to_artboard(&art, Point::new(220.0, 167.5));
        assert!(close(p.x, 480.0) && close(p.y, 270.0));
        let back = CanvasInteraction::artboard_to_world(&art, p);
        assert!(close(back.x, 220.0) && close(back.y, 167.5));
        let r = CanvasInteraction::element_world_rect(&art, Rect::new(200.0, 100.0, 800.0, 160.0));
        assert_eq!(r, Rect::new(150.0, 125.0, 200.0, 40.0));
    }

    // -- board gestures -------------------------------------------------------------------------

    #[test]
    fn double_click_artboard_enters_artboard_edit_mode() {
        let mut board = board(vec![artboard("art", 100.0, 100.0)]);
        let mut history = History::default();
        let mut it = identity();
        let at = Point::new(300.0, 200.0);
        let first = click(&mut it, at, &mut board, &mut history);
        assert_eq!(first, vec![AppCommand::SyncSelectionToServer]);
        assert_eq!(it.selected_cards, vec!["art".to_string()]);
        assert!(it.active_artboard_id.is_none());

        let second = click(&mut it, Point::new(302.0, 201.0), &mut board, &mut history);
        assert_eq!(
            second,
            vec![
                AppCommand::EnterArtboardEdit("art".into()),
                AppCommand::SyncSelectionToServer
            ]
        );
        assert_eq!(it.active_artboard_id.as_deref(), Some("art"));
        assert!(it.drag.is_none());
        assert_eq!(
            board.cards[0].x, 100.0,
            "the double-click did not move the card"
        );
        assert_eq!(history.undo_len(), 0);
    }

    #[test]
    fn slow_second_click_or_other_card_is_not_a_double_click() {
        let mut board = board(vec![artboard("a", 0.0, 0.0), artboard("b", 600.0, 0.0)]);
        let mut history = History::default();
        let mut it = identity();
        click(&mut it, Point::new(100.0, 100.0), &mut board, &mut history);
        let (at, when, id) = it.last_click.clone().unwrap();
        it.last_click = Some((at, when - Duration::from_millis(800), id));
        click(&mut it, Point::new(100.0, 100.0), &mut board, &mut history);
        assert!(it.active_artboard_id.is_none());

        click(&mut it, Point::new(700.0, 100.0), &mut board, &mut history);
        assert!(
            it.active_artboard_id.is_none(),
            "different card, no double-click"
        );
    }

    #[test]
    fn marquee_selects_touching_cards_and_only_enclosed_areas() {
        let mut board = board(vec![
            card("area", CardKind::Area, 50.0, 50.0, 500.0, 300.0),
            card("a", CardKind::Note, 100.0, 100.0, 100.0, 80.0),
            card("b", CardKind::Note, 300.0, 100.0, 100.0, 80.0),
            card("c", CardKind::Note, 600.0, 400.0, 100.0, 80.0),
            card("small", CardKind::Area, 420.0, 120.0, 40.0, 40.0),
        ]);
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["c".into()];
        let cmds = drag(
            &mut it,
            Point::new(80.0, 80.0),
            Point::new(480.0, 200.0),
            &mut board,
            &mut history,
        );
        assert_eq!(it.selected_cards, vec!["a", "b", "small"]);
        assert!(cmds.contains(&AppCommand::SyncSelectionToServer));
        assert!(it.marquee_rect().is_none());

        // Shift adds to the selection.
        it.shift_held = true;
        drag(
            &mut it,
            Point::new(580.0, 380.0),
            Point::new(620.0, 420.0),
            &mut board,
            &mut history,
        );
        assert_eq!(it.selected_cards, vec!["a", "b", "small", "c"]);

        // A plain click on the wall clears it.
        it.shift_held = false;
        click(&mut it, Point::new(900.0, 900.0), &mut board, &mut history);
        assert!(it.selected_cards.is_empty());
        assert_eq!(history.undo_len(), 0);
    }

    #[test]
    fn dragging_a_card_moves_the_selection_with_one_undo_step() {
        let mut board = board(vec![
            card("a", CardKind::Note, 0.0, 0.0, 100.0, 80.0),
            card("b", CardKind::Note, 200.0, 0.0, 100.0, 80.0),
        ]);
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["a".into(), "b".into()];
        let cmds = drag(
            &mut it,
            Point::new(50.0, 40.0),
            Point::new(80.0, 100.0),
            &mut board,
            &mut history,
        );
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        assert_eq!((board.cards[0].x, board.cards[0].y), (30.0, 60.0));
        assert_eq!((board.cards[1].x, board.cards[1].y), (230.0, 60.0));
        assert_eq!(history.undo_len(), 1);

        // Clicking one card of a multi-selection without moving narrows to it.
        let cmds = click(&mut it, Point::new(260.0, 90.0), &mut board, &mut history);
        assert_eq!(it.selected_cards, vec!["b".to_string()]);
        assert_eq!(cmds, vec![AppCommand::SyncSelectionToServer]);
        assert_eq!(history.undo_len(), 1);
    }

    #[test]
    fn moving_an_area_carries_the_cards_inside_it() {
        let mut board = board(vec![
            card("area", CardKind::Area, 0.0, 0.0, 600.0, 400.0),
            card("in1", CardKind::Note, 50.0, 50.0, 100.0, 80.0),
            artboard("in2", 100.0, 100.0),
            card("out", CardKind::Note, 800.0, 50.0, 100.0, 80.0),
        ]);
        let mut history = History::default();
        let mut it = identity();
        // Grab the area by its name tab above the box.
        let cmds = drag(
            &mut it,
            Point::new(300.0, -10.0),
            Point::new(350.0, 30.0),
            &mut board,
            &mut history,
        );
        assert_eq!(
            cmds,
            vec![AppCommand::SyncSelectionToServer, AppCommand::SaveBoard]
        );
        assert_eq!(it.selected_cards, vec!["area".to_string()]);
        fn pos(board: &Board, id: &str) -> (f64, f64) {
            let c = board.card(id).unwrap();
            (c.x, c.y)
        }
        assert_eq!(pos(&board, "area"), (50.0, 40.0));
        assert_eq!(pos(&board, "in1"), (100.0, 90.0));
        assert_eq!(pos(&board, "in2"), (150.0, 140.0));
        assert_eq!(pos(&board, "out"), (800.0, 50.0));
        assert_eq!(history.undo_len(), 1);

        // Undo puts all of them back at once.
        let cmds = key(&mut it, "z", true, false, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        assert_eq!(pos(&board, "area"), (0.0, 0.0));
        assert_eq!(pos(&board, "in1"), (50.0, 50.0));
        assert_eq!(pos(&board, "in2"), (100.0, 100.0));
        key(&mut it, "z", true, true, &mut board, &mut history);
        assert_eq!(pos(&board, "in1"), (100.0, 90.0));
    }

    #[test]
    fn a_placed_note_is_typed_into_at_once_and_a_press_elsewhere_keeps_the_text() {
        let mut board = board(Vec::new());
        let mut history = History::default();
        let mut it = identity();
        it.set_tool(ToolMode::Note);
        it.on_pointer_down(Point::new(300.0, 200.0), &mut board, &mut history);
        let cmds = it.on_pointer_up(Point::new(300.0, 200.0), &mut board, &mut history);
        let id = board.cards[0].id.clone();
        assert!(cmds.contains(&AppCommand::BeginCardTextEdit(id.clone())));
        assert_eq!(it.editing_card.as_deref(), Some(id.as_str()));
        assert!(it.wants_text_input() && it.tool == ToolMode::Select);

        // A press in the note moves the caret; dragging from there selects text.
        let inside = Point::new(300.0, 230.0);
        let cmds = it.on_pointer_down(inside, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![AppCommand::PlaceCardCaret {
                at: inside,
                extend: false
            }]
        );
        let cmds = it.on_pointer_move(Point::new(340.0, 230.0), &mut board);
        assert_eq!(
            cmds,
            vec![AppCommand::PlaceCardCaret {
                at: Point::new(340.0, 230.0),
                extend: true
            }]
        );
        it.on_pointer_up(Point::new(340.0, 230.0), &mut board, &mut history);
        assert_eq!(board.cards.len(), 1, "the note did not move or multiply");
        assert_eq!((board.cards[0].x, board.cards[0].y), (180.0, 180.0));

        // A press on empty board finishes the edit.
        let cmds = it.on_pointer_down(Point::new(900.0, 700.0), &mut board, &mut history);
        assert!(cmds.contains(&AppCommand::CommitCardTextEdit));
        assert!(it.editing_card.is_none());
    }

    #[test]
    fn double_click_edits_a_note_and_escape_keeps_or_drops_the_text() {
        let mut board = board(vec![card("n", CardKind::Idea, 0.0, 0.0, 200.0, 120.0)]);
        let mut history = History::default();
        let mut it = identity();
        let at = Point::new(50.0, 40.0);
        it.on_pointer_down(at, &mut board, &mut history);
        it.on_pointer_up(at, &mut board, &mut history);
        let cmds = it.on_pointer_down(at, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::BeginCardTextEdit("n".into()),
                AppCommand::PlaceCardCaret { at, extend: false }
            ]
        );
        it.on_pointer_up(at, &mut board, &mut history);
        assert_eq!(it.editing_card.as_deref(), Some("n"));

        // Typing keys are not shortcuts while the editor is open.
        let cmds = key(&mut it, "Backspace", false, false, &mut board, &mut history);
        assert!(cmds.is_empty() && board.cards.len() == 1);

        let cmds = key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::CommitCardTextEdit]);
        assert!(it.editing_card.is_none());
        assert_eq!(it.selected_cards, vec!["n".to_string()]);

        it.editing_card = Some("n".into());
        let cmds = key(&mut it, "Escape", false, true, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::CancelCardTextEdit]);

        // Picking another tool finishes the edit too.
        it.editing_card = Some("n".into());
        assert!(
            it.set_tool(ToolMode::Pen)
                .contains(&AppCommand::CommitCardTextEdit)
        );
    }

    #[test]
    fn each_drawing_tool_draws_in_its_own_colour_and_the_picked_figure() {
        let mut board = board(Vec::new());
        let mut history = History::default();
        let mut it = identity();
        // The marker starts yellow and keeps its colour apart from the pen's.
        it.set_tool(ToolMode::Marker);
        assert_eq!(it.tool_color(), InkColor::Yellow);
        it.set_tool(ToolMode::Pen);
        it.set_tool_color(InkColor::Green);
        let (a, b) = (Point::new(10.0, 10.0), Point::new(200.0, 60.0));
        drag(&mut it, a, b, &mut board, &mut history);
        it.set_tool(ToolMode::Marker);
        drag(&mut it, a, b, &mut board, &mut history);
        let colors: Vec<_> = board.cards.iter().map(|c| (c.ink, c.color)).collect();
        assert_eq!(
            colors,
            vec![
                (Some(InkStyle::Pen), Some(InkColor::Green)),
                (Some(InkStyle::Marker), Some(InkColor::Yellow)),
            ]
        );

        it.set_tool(ToolMode::Shape);
        it.shape_figure = Figure::Arrow;
        it.set_tool_color(InkColor::Red);
        drag(&mut it, a, b, &mut board, &mut history);
        let shape = board.cards.last().unwrap();
        assert_eq!(shape.figure, Some(Figure::Arrow));
        assert_eq!(shape.color, Some(InkColor::Red));
        assert_eq!(shape.points, Some(vec![0.0, 0.0, 190.0, 50.0]));
    }

    #[test]
    fn the_text_tool_places_text_to_type_into_and_text_is_edited_by_double_click() {
        let mut board = board(Vec::new());
        let mut history = History::default();
        let mut it = CanvasInteraction::with_camera(Camera {
            x: 0.0,
            y: 0.0,
            z: 0.5,
        });
        key(&mut it, "t", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Text);
        it.set_tool_color(InkColor::Blue);
        let cmds = click(&mut it, Point::new(100.0, 100.0), &mut board, &mut history);
        let text = board.cards[0].clone();
        assert_eq!(text.kind, CardKind::Text);
        assert_eq!(text.color, Some(InkColor::Blue));
        // 18 px on screen at 50% zoom is 36 world units of type, one line of it tall.
        assert!(close(text.h, 36.0 * 1.38));
        assert_eq!((text.x, text.y), (200.0, (200.0 - text.h / 2.0).round()));
        assert!(cmds.contains(&AppCommand::BeginCardTextEdit(text.id.clone())));
        assert_eq!(it.tool, ToolMode::Select);
        key(&mut it, "Escape", false, false, &mut board, &mut history);

        // Small on screen, the whole of it still takes a double-click: only the corners resize.
        board.cards[0].w = 120.0;
        let middle = Point::new(130.0, 100.0);
        click(&mut it, middle, &mut board, &mut history);
        let cmds = it.on_pointer_down(middle, &mut board, &mut history);
        assert!(cmds.contains(&AppCommand::BeginCardTextEdit(text.id.clone())));
        it.on_pointer_up(middle, &mut board, &mut history);
        key(&mut it, "Escape", false, false, &mut board, &mut history);
        let card = &board.cards[0];
        let grip = |x, y| CanvasInteraction::hit_test_resize_handle(card, Point::new(x, y), 0.5);
        assert_eq!(grip(card.x + 60.0, card.y), None, "no edge grips");
        assert_eq!(
            grip(card.x + card.w, card.y + card.h),
            Some(ResizeHandle::BottomRight)
        );

        // Dragging a corner keeps the card's shape, so the type scales evenly.
        it.selected_cards = vec![card.id.clone()];
        let (corner, ratio) = (
            Point::new(card.x + card.w, card.y + card.h),
            card.w / card.h,
        );
        let from = Point::new(corner.x * 0.5, corner.y * 0.5);
        drag(
            &mut it,
            from,
            Point::new(from.x + 60.0, from.y + 10.0),
            &mut board,
            &mut history,
        );
        let card = &board.cards[0];
        // Sizes land on whole units, so the shape is kept to within one of them.
        assert!(
            card.w > 200.0 && (card.w / card.h - ratio).abs() < 0.05,
            "{} x {} against a ratio of {ratio}",
            card.w,
            card.h
        );
    }

    #[test]
    fn marks_on_a_slide_are_picked_before_the_slide_and_text_there_can_be_edited() {
        let mut text = card("t", CardKind::Text, 200.0, 200.0, 120.0, 28.0);
        text.text = Some("On the slide".into());
        let mut frame = card("frame", CardKind::Shape, 150.0, 120.0, 300.0, 200.0);
        frame.figure = Some(Figure::Rect);
        let mut stroke = card("ink", CardKind::Ink, 300.0, 150.0, 100.0, 100.0);
        stroke.points = Some(vec![0.0, 0.0, 100.0, 100.0]);
        let mut board = board(vec![artboard("art", 100.0, 100.0), frame, stroke, text]);
        let hit = |board: &Board, x, y| {
            CanvasInteraction::hit_test_card(board, Point::new(x, y)).map(|c| c.id.clone())
        };
        assert_eq!(hit(&board, 230.0, 214.0).as_deref(), Some("t"));
        assert_eq!(
            hit(&board, 151.0, 180.0).as_deref(),
            Some("frame"),
            "on its outline"
        );
        assert_eq!(
            hit(&board, 350.0, 201.0).as_deref(),
            Some("ink"),
            "on the stroke"
        );
        // Inside the empty frame, and inside the stroke's bounds but off the stroke: the slide.
        assert_eq!(hit(&board, 250.0, 280.0).as_deref(), Some("art"));
        assert_eq!(hit(&board, 390.0, 160.0).as_deref(), Some("art"));

        let mut history = History::default();
        let mut it = identity();
        let on_text = Point::new(230.0, 214.0);
        click(&mut it, on_text, &mut board, &mut history);
        assert_eq!(it.selected_cards, vec!["t".to_string()]);
        let cmds = it.on_pointer_down(on_text, &mut board, &mut history);
        assert!(cmds.contains(&AppCommand::BeginCardTextEdit("t".into())));
        assert!(
            it.active_artboard_id.is_none(),
            "the slide was not opened instead"
        );
    }

    #[test]
    fn the_eraser_rubs_out_marks_and_notes_but_never_slides() {
        let mut stroke = card("ink", CardKind::Ink, 300.0, 150.0, 100.0, 100.0);
        stroke.points = Some(vec![0.0, 0.0, 100.0, 100.0]);
        let mut frame = card("frame", CardKind::Shape, 150.0, 120.0, 100.0, 80.0);
        frame.figure = Some(Figure::Rect);
        let note = card("note", CardKind::Note, 700.0, 100.0, 200.0, 120.0);
        let mut board = board(vec![artboard("art", 100.0, 100.0), frame, stroke, note]);
        let mut history = History::default();
        let mut it = identity();
        key(&mut it, "e", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Eraser);

        // Rubbing inside the frame and beside the stroke takes nothing, not even the slide.
        for (from, to) in [
            ((190.0, 150.0), (220.0, 170.0)),
            ((385.0, 160.0), (395.0, 170.0)),
        ] {
            let cmds = drag(
                &mut it,
                Point::new(from.0, from.1),
                Point::new(to.0, to.1),
                &mut board,
                &mut history,
            );
            assert!(cmds.is_empty() && board.cards.len() == 4 && history.undo_len() == 0);
        }

        // One rub across the stroke and on to the note takes both, as one undo step.
        it.on_pointer_down(Point::new(330.0, 220.0), &mut board, &mut history);
        it.on_pointer_move(Point::new(370.0, 180.0), &mut board);
        let ids = |board: &Board| board.cards.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(
            ids(&board),
            ["art", "frame", "note"],
            "gone while still rubbing"
        );
        it.on_pointer_move(Point::new(750.0, 150.0), &mut board);
        let cmds = it.on_pointer_up(Point::new(750.0, 150.0), &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        assert_eq!(ids(&board), ["art", "frame"]);
        assert_eq!(history.undo_len(), 1);
        assert_eq!(it.tool, ToolMode::Eraser, "the eraser stays in hand");

        // Escape in the middle of a rub puts everything back.
        it.on_pointer_down(Point::new(150.0, 160.0), &mut board, &mut history);
        assert_eq!(ids(&board), ["art"]);
        key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(ids(&board), ["art", "frame"]);
        it.on_pointer_up(Point::new(150.0, 160.0), &mut board, &mut history);
        assert_eq!(history.undo_len(), 1);
    }

    #[test]
    fn a_swatch_recolours_the_selected_drawings_as_one_undo_step() {
        let mut frame = card("frame", CardKind::Shape, 0.0, 0.0, 100.0, 80.0);
        frame.figure = Some(Figure::Rect);
        let text = card("t", CardKind::Text, 200.0, 0.0, 100.0, 28.0);
        let note = card("note", CardKind::Note, 400.0, 0.0, 200.0, 120.0);
        let mut board = board(vec![frame, text, note]);
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["frame".into(), "t".into(), "note".into()];
        let cmds = it.recolor_selection(InkColor::Red, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        let colors: Vec<_> = board.cards.iter().map(|c| c.color).collect();
        assert_eq!(colors, [Some(InkColor::Red), Some(InkColor::Red), None]);
        assert_eq!(history.undo_len(), 1);
        // The colour they already have changes nothing.
        assert!(
            it.recolor_selection(InkColor::Red, &mut board, &mut history)
                .is_empty()
        );
        assert_eq!(history.undo_len(), 1);
    }

    #[test]
    fn escape_mid_drag_puts_cards_back() {
        let mut board = board(vec![card("a", CardKind::Note, 0.0, 0.0, 100.0, 80.0)]);
        let mut history = History::default();
        let mut it = identity();
        it.on_pointer_down(Point::new(50.0, 40.0), &mut board, &mut history);
        it.on_pointer_move(Point::new(150.0, 140.0), &mut board);
        assert_eq!(board.cards[0].x, 100.0);
        key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!((board.cards[0].x, board.cards[0].y), (0.0, 0.0));
        let cmds = it.on_pointer_up(Point::new(150.0, 140.0), &mut board, &mut history);
        assert!(cmds.is_empty());
        assert_eq!(history.undo_len(), 0);
    }

    #[test]
    fn resizing_an_artboard_keeps_its_aspect_ratio() {
        let mut board = board(vec![artboard("art", 100.0, 100.0)]);
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["art".into()];
        let cmds = drag(
            &mut it,
            Point::new(580.0, 370.0),
            Point::new(676.0, 380.0),
            &mut board,
            &mut history,
        );
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        let art = board.card("art").unwrap();
        assert_eq!((art.x, art.y, art.w, art.h), (100.0, 100.0, 576.0, 324.0));
        assert_eq!(history.undo_len(), 1);

        // A note resizes freely from its left edge, keeping its right edge.
        let mut board2 = Board {
            cards: vec![card("n", CardKind::Note, 0.0, 0.0, 200.0, 100.0)],
            edges: Vec::new(),
            ..Board::default()
        };
        it.selected_cards = vec!["n".into()];
        drag(
            &mut it,
            Point::new(0.0, 50.0),
            Point::new(-40.0, 90.0),
            &mut board2,
            &mut history,
        );
        let n = board2.card("n").unwrap();
        assert_eq!((n.x, n.y, n.w, n.h), (-40.0, 0.0, 240.0, 100.0));
    }

    #[test]
    fn arrow_keys_nudge_selected_cards() {
        let mut board = board(vec![
            card("area", CardKind::Area, 0.0, 0.0, 600.0, 400.0),
            card("in", CardKind::Note, 50.0, 50.0, 100.0, 80.0),
            card("other", CardKind::Note, 900.0, 0.0, 100.0, 80.0),
        ]);
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["area".into()];
        let cmds = key(
            &mut it,
            "ArrowRight",
            false,
            false,
            &mut board,
            &mut history,
        );
        assert_eq!(cmds, vec![AppCommand::SaveBoard]);
        key(&mut it, "ArrowDown", false, true, &mut board, &mut history);
        key(&mut it, "left", false, false, &mut board, &mut history);
        key(&mut it, "ArrowUp", false, true, &mut board, &mut history);
        key(&mut it, "ArrowDown", false, false, &mut board, &mut history);
        assert_eq!((board.cards[0].x, board.cards[0].y), (0.0, 1.0));
        assert_eq!((board.cards[1].x, board.cards[1].y), (50.0, 51.0));
        assert_eq!((board.cards[2].x, board.cards[2].y), (900.0, 0.0));
        assert_eq!(history.undo_len(), 1, "a burst of nudges is one undo step");

        key(&mut it, "ArrowRight", false, true, &mut board, &mut history);
        assert_eq!(board.cards[1].x, 60.0);
        key(&mut it, "z", true, false, &mut board, &mut history);
        assert_eq!((board.cards[1].x, board.cards[1].y), (50.0, 50.0));
    }

    #[test]
    fn delete_removes_selected_cards_and_their_wires() {
        let mut board = board(vec![
            card("a", CardKind::Note, 0.0, 0.0, 100.0, 80.0),
            card("b", CardKind::Note, 300.0, 0.0, 100.0, 80.0),
        ]);
        board.connect("a", "b").unwrap();
        let mut history = History::default();
        let mut it = identity();
        it.selected_cards = vec!["a".into()];
        let cmds = key(&mut it, "Backspace", false, false, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![AppCommand::SaveBoard, AppCommand::SyncSelectionToServer]
        );
        assert_eq!(board.cards.len(), 1);
        assert!(board.edges.is_empty());
        assert!(it.selected_cards.is_empty());
        key(&mut it, "z", true, false, &mut board, &mut history);
        assert_eq!((board.cards.len(), board.edges.len()), (2, 1));
    }

    #[test]
    fn tools_create_cards() {
        let mut board = board(vec![
            card("a", CardKind::Note, 0.0, 0.0, 100.0, 80.0),
            card("b", CardKind::Note, 300.0, 0.0, 100.0, 80.0),
        ]);
        let mut history = History::default();
        let mut it = identity();

        // Pen
        key(&mut it, "p", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Pen);
        it.on_pointer_down(Point::new(500.0, 500.0), &mut board, &mut history);
        it.on_pointer_move(Point::new(520.0, 510.0), &mut board);
        it.on_pointer_move(Point::new(521.0, 510.0), &mut board);
        it.on_pointer_move(Point::new(540.0, 530.0), &mut board);
        let cmds = it.on_pointer_up(Point::new(540.0, 530.0), &mut board, &mut history);
        assert!(cmds.contains(&AppCommand::SaveBoard));
        let ink = board.cards.last().unwrap();
        assert_eq!(ink.kind, CardKind::Ink);
        assert_eq!(ink.ink, Some(InkStyle::Pen));
        assert_eq!(
            ink.points.as_ref().unwrap().len(),
            6,
            "sub-2px moves are skipped"
        );
        assert!(ink.rect().contains(Point::new(500.0, 500.0)));
        assert!(ink.rect().contains(Point::new(540.0, 530.0)));
        assert_eq!(it.tool, ToolMode::Pen, "the pen stays armed");

        // Shape (Shift squares it)
        it.shape_figure = Figure::Ellipse;
        key(&mut it, "s", false, false, &mut board, &mut history);
        it.shift_held = true;
        drag(
            &mut it,
            Point::new(600.0, 600.0),
            Point::new(700.0, 650.0),
            &mut board,
            &mut history,
        );
        it.shift_held = false;
        let shape = board.cards.last().unwrap();
        assert_eq!(shape.kind, CardKind::Shape);
        assert_eq!(shape.figure, Some(Figure::Ellipse));
        assert_eq!(shape.rect(), Rect::new(600.0, 600.0, 100.0, 100.0));
        assert_eq!(it.tool, ToolMode::Select);
        assert_eq!(it.selected_cards, vec![shape.id.clone()]);

        // Area (too small is ignored)
        key(&mut it, "a", false, false, &mut board, &mut history);
        let count = board.cards.len();
        drag(
            &mut it,
            Point::new(0.0, 900.0),
            Point::new(30.0, 920.0),
            &mut board,
            &mut history,
        );
        assert_eq!(board.cards.len(), count);
        drag(
            &mut it,
            Point::new(0.0, 900.0),
            Point::new(300.0, 1100.0),
            &mut board,
            &mut history,
        );
        let area = board.cards.last().unwrap();
        assert_eq!(area.kind, CardKind::Area);
        assert_eq!(area.rect(), Rect::new(0.0, 900.0, 300.0, 200.0));
        assert_eq!(area.title.as_deref(), Some("Area 1"));

        // Note and idea land under the pointer.
        key(&mut it, "n", false, false, &mut board, &mut history);
        click(
            &mut it,
            Point::new(1000.0, 1000.0),
            &mut board,
            &mut history,
        );
        let note = board.cards.last().unwrap();
        assert_eq!(note.kind, CardKind::Note);
        assert_eq!((note.x, note.y), (880.0, 980.0));
        // The new note is being typed into, so letters are text until Escape.
        assert!(it.wants_text_input());
        key(&mut it, "Escape", false, false, &mut board, &mut history);
        key(&mut it, "i", false, false, &mut board, &mut history);
        click(
            &mut it,
            Point::new(1400.0, 1000.0),
            &mut board,
            &mut history,
        );
        assert_eq!(board.cards.last().unwrap().kind, CardKind::Idea);
        key(&mut it, "Escape", false, false, &mut board, &mut history);

        // Connect a → b
        key(&mut it, "c", false, false, &mut board, &mut history);
        let cmds = drag(
            &mut it,
            Point::new(50.0, 40.0),
            Point::new(350.0, 40.0),
            &mut board,
            &mut history,
        );
        assert!(cmds.contains(&AppCommand::SaveBoard));
        assert_eq!(board.edges.len(), 1);
        assert_eq!(
            (board.edges[0].from.as_str(), board.edges[0].to.as_str()),
            ("a", "b")
        );

        assert_eq!(history.undo_len(), 6);
    }

    #[test]
    fn keys_work_on_shifted_and_cyrillic_layouts() {
        let mut board = board(Vec::new());
        let mut history = History::default();
        let mut it = identity();
        key(&mut it, "р", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Hand);
        key(&mut it, "V", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Select);
        key(&mut it, "з", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Pen);
        key(&mut it, "м", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Select);
        key(&mut it, "m", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Marker);
        assert_eq!(
            key(&mut it, "e", true, false, &mut board, &mut history),
            vec![AppCommand::ExportPdf]
        );
        assert_eq!(
            key(&mut it, "L", true, true, &mut board, &mut history),
            vec![AppCommand::ToggleTheme]
        );
        key(&mut it, "Esc", false, false, &mut board, &mut history);
        assert_eq!(it.tool, ToolMode::Select);
    }

    // -- Artboard Edit mode ---------------------------------------------------------------------

    #[test]
    fn click_selects_element_and_double_click_edits_its_text() {
        let mut board = board(vec![artboard("art", 100.0, 100.0)]);
        let mut history = History::default();
        let mut it = identity();
        it.enter_artboard_edit(&board, "art");
        let el = element("body > h1", Rect::new(200.0, 100.0, 800.0, 160.0), true);

        let cmds = it.on_pointer_move(Point::new(200.0, 140.0), &mut board);
        assert_eq!(
            cmds,
            vec![AppCommand::InspectArtboardHover {
                card_id: "art".into(),
                artboard_pt: Point::new(400.0, 160.0),
            }]
        );
        it.set_hovered_element(Some(el.clone()));

        let cmds = click(&mut it, Point::new(200.0, 140.0), &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::SelectArtboardElement {
                    card_id: "art".into(),
                    artboard_pt: Point::new(400.0, 160.0),
                },
                AppCommand::SyncSelectionToServer,
            ]
        );
        assert_eq!(it.selected_element.as_ref(), Some(&el));
        assert!(
            it.set_selected_element(Some(el.clone())).is_empty(),
            "confirming is a no-op"
        );

        let cmds = click(&mut it, Point::new(201.0, 141.0), &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::BeginInlineTextEdit {
                    card_id: "art".into(),
                    element: el.clone(),
                },
                AppCommand::PlaceInlineCaret {
                    card_id: "art".into(),
                    artboard_pt: Point::new(404.0, 164.0),
                    extend: false,
                },
            ]
        );
        assert!(it.inline_editing && it.wants_text_input());
        assert_eq!(it.cursor_hint(), CursorHint::Text);

        // Clicking inside the text moves the caret; dragging extends the selection.
        let cmds = it.on_pointer_down(Point::new(160.0, 130.0), &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![AppCommand::PlaceInlineCaret {
                card_id: "art".into(),
                artboard_pt: Point::new(240.0, 120.0),
                extend: false,
            }]
        );
        let cmds = it.on_pointer_move(Point::new(170.0, 130.0), &mut board);
        assert!(matches!(
            cmds.as_slice(),
            [AppCommand::PlaceInlineCaret { extend: true, .. }]
        ));
        it.on_pointer_up(Point::new(170.0, 130.0), &mut board, &mut history);

        // Typing keys are left to the editor.
        assert!(key(&mut it, "Backspace", false, false, &mut board, &mut history).is_empty());
        assert!(it.inline_editing);
    }

    #[test]
    fn escape_steps_out_one_level_at_a_time() {
        let (mut it, mut board, mut history, el) = editing_with_element();
        it.on_pointer_down(Point::new(200.0, 140.0), &mut board, &mut history);
        it.on_pointer_up(Point::new(200.0, 140.0), &mut board, &mut history);
        let cmds = key(&mut it, "Enter", false, false, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![AppCommand::BeginInlineTextEdit {
                card_id: "art".into(),
                element: el,
            }]
        );
        assert!(it.inline_editing);

        // 1. inline edit → element selection (the edit is kept)
        let cmds = key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::CommitInlineTextEdit]);
        assert!(!it.inline_editing && it.selected_element.is_some());

        // 2. element selection → artboard edit
        let cmds = key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::SyncSelectionToServer]);
        assert!(it.selected_element.is_none());
        assert_eq!(it.active_artboard_id.as_deref(), Some("art"));

        // 3. artboard edit → board mode, artboard still selected
        let cmds = key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::ExitArtboardEdit,
                AppCommand::SyncSelectionToServer
            ]
        );
        assert!(it.active_artboard_id.is_none());
        assert_eq!(it.selected_cards, vec!["art".to_string()]);

        // 4. board selection → nothing selected
        let cmds = key(&mut it, "Escape", false, false, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::SyncSelectionToServer]);
        assert!(it.selected_cards.is_empty());
        assert!(key(&mut it, "Escape", false, false, &mut board, &mut history).is_empty());
    }

    #[test]
    fn shift_escape_discards_the_inline_edit() {
        let (mut it, mut board, mut history, el) = editing_with_element();
        it.set_selected_element(Some(el));
        key(&mut it, "Enter", false, false, &mut board, &mut history);
        let cmds = key(&mut it, "Escape", false, true, &mut board, &mut history);
        assert_eq!(cmds, vec![AppCommand::CancelInlineTextEdit]);
    }

    #[test]
    fn dragging_an_element_nudges_it_in_css_pixels() {
        let (mut it, mut board, mut history, _) = editing_with_element();
        it.on_pointer_down(Point::new(200.0, 140.0), &mut board, &mut history);
        it.on_pointer_move(Point::new(205.0, 142.0), &mut board);
        it.on_pointer_move(Point::new(210.0, 145.0), &mut board);
        assert_eq!(
            it.element_drag_preview(),
            Some(Rect::new(240.0, 120.0, 800.0, 160.0))
        );
        let cmds = it.on_pointer_up(Point::new(210.0, 145.0), &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementNudge {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    dx: 40.0,
                    dy: 20.0,
                },
            ]
        );
        assert_eq!(it.selected_element.as_ref().unwrap().rect.x, 240.0);
        assert_eq!(
            board.cards[0].x, 100.0,
            "the artboard card itself did not move"
        );
        assert_eq!(
            history.undo_len(),
            0,
            "element edits go through the app's undo"
        );
    }

    #[test]
    fn element_grips_resize_and_left_grip_keeps_right_edge() {
        let (mut it, mut board, mut history, _) = editing_with_element();
        // Right edge of the element sits at world x = 350.
        let cmds = drag(
            &mut it,
            Point::new(350.0, 145.0),
            Point::new(375.0, 150.0),
            &mut board,
            &mut history,
        );
        assert_eq!(
            cmds,
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementResize {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    w: Some(900.0),
                    h: None,
                },
            ]
        );
        // Now 900 CSS px wide: left edge at world 150. Dragging it right 10 world px
        // shrinks by 40 CSS px and shifts by the same amount.
        let cmds = drag(
            &mut it,
            Point::new(150.0, 145.0),
            Point::new(160.0, 145.0),
            &mut board,
            &mut history,
        );
        assert_eq!(
            cmds,
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementResize {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    w: Some(860.0),
                    h: None,
                },
                AppCommand::PatchElementNudge {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    dx: 40.0,
                    dy: 0.0,
                },
            ]
        );
    }

    #[test]
    fn arrow_keys_nudge_the_selected_element() {
        let (mut it, mut board, mut history, _) = editing_with_element();
        let cmds = key(&mut it, "ArrowLeft", false, false, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementNudge {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    dx: -1.0,
                    dy: 0.0,
                },
            ]
        );
        let cmds = key(&mut it, "ArrowDown", false, true, &mut board, &mut history);
        assert_eq!(
            cmds[1],
            AppCommand::PatchElementNudge {
                card_id: "art".into(),
                selector: "body > h1".into(),
                dx: 0.0,
                dy: 10.0,
            }
        );
        assert_eq!(board.cards[0].x, 100.0, "the artboard card is not nudged");
    }

    #[test]
    fn element_shortcuts_copy_pin_hide_delete_and_undo() {
        let (mut it, mut board, mut history, el) = editing_with_element();
        let pin = ElementPin {
            artboard_id: "art".into(),
            file: "slides/01-title.html".into(),
            selector: el.selector.clone(),
            tag: "h1".into(),
            line: 3,
            byte_span: el.byte_span,
            text_span: el.text_span,
            rect: el.rect,
        };
        assert_eq!(
            key(&mut it, "c", true, true, &mut board, &mut history),
            vec![AppCommand::CopyElementRef(pin.clone())]
        );
        assert_eq!(
            key(&mut it, "m", false, false, &mut board, &mut history),
            vec![AppCommand::PinAgentMention(pin)]
        );
        assert_eq!(
            key(&mut it, "z", true, false, &mut board, &mut history),
            vec![AppCommand::Undo]
        );
        assert_eq!(
            key(&mut it, "z", true, true, &mut board, &mut history),
            vec![AppCommand::Redo]
        );
        assert_eq!(
            key(&mut it, "b", true, false, &mut board, &mut history),
            vec![
                AppCommand::PushUndo,
                AppCommand::PatchElementStyle {
                    card_id: "art".into(),
                    selector: "body > h1".into(),
                    prop: "font-weight".into(),
                    value: Some("700".into()),
                },
            ]
        );
        assert_eq!(
            key(&mut it, "h", true, true, &mut board, &mut history),
            vec![AppCommand::PushUndo, AppCommand::HideSelectedElement]
        );
        assert_eq!(
            key(&mut it, "Delete", false, false, &mut board, &mut history),
            vec![
                AppCommand::PushUndo,
                AppCommand::DeleteSelectedElement,
                AppCommand::SyncSelectionToServer
            ]
        );
        assert_eq!(
            board.cards.len(),
            1,
            "Delete never removes the artboard card here"
        );
        assert_eq!(it.tool, ToolMode::Select);
    }

    #[test]
    fn clicking_outside_the_artboard_leaves_edit_mode() {
        let (mut it, mut board, mut history, _) = editing_with_element();
        board
            .cards
            .push(card("note", CardKind::Note, 800.0, 100.0, 100.0, 80.0));
        it.set_inline_editing(true);
        let cmds = it.on_pointer_down(Point::new(850.0, 140.0), &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::CommitInlineTextEdit,
                AppCommand::ExitArtboardEdit,
                AppCommand::SyncSelectionToServer,
            ]
        );
        assert!(it.active_artboard_id.is_none());
        assert_eq!(it.selected_cards, vec!["note".to_string()]);
        // The same press can drag the note straight away.
        it.on_pointer_move(Point::new(900.0, 140.0), &mut board);
        it.on_pointer_up(Point::new(900.0, 140.0), &mut board, &mut history);
        assert_eq!(board.card("note").unwrap().x, 850.0);
    }

    #[test]
    fn drawing_tools_leave_artboard_edit_mode() {
        let (mut it, mut board, mut history, _) = editing_with_element();
        let cmds = key(&mut it, "p", false, false, &mut board, &mut history);
        assert_eq!(
            cmds,
            vec![
                AppCommand::ExitArtboardEdit,
                AppCommand::SyncSelectionToServer
            ]
        );
        assert_eq!(it.tool, ToolMode::Pen);
        assert!(it.active_artboard_id.is_none());
    }

    #[test]
    fn resized_rect_respects_minimums_and_aspect() {
        let orig = Rect::new(0.0, 0.0, 160.0, 90.0);
        let r = resized_rect(orig, ResizeHandle::TopLeft, 200.0, 0.0, true, (80.0, 45.0));
        assert_eq!(r, Rect::new(80.0, 45.0, 80.0, 45.0));
        let r = resized_rect(orig, ResizeHandle::Bottom, 0.0, 90.0, true, (1.0, 1.0));
        assert_eq!(r, Rect::new(0.0, 0.0, 320.0, 180.0));
        let r = resized_rect(orig, ResizeHandle::Right, 40.0, 999.0, false, (1.0, 1.0));
        assert_eq!(r, Rect::new(0.0, 0.0, 200.0, 90.0));
    }

    #[test]
    fn artboard_header_is_selectable_and_delete_cancels_active_drag() {
        let mut board = Board::default();
        let mut ab = Card::new(CardKind::Artboard, Rect::new(100.0, 100.0, 480.0, 270.0));
        ab.id = "ab1".into();
        ab.html_path = Some("/deck/01.html".into());
        board.cards.push(ab);

        let mut it = CanvasInteraction::new();
        it.camera = Camera {
            x: 0.0,
            y: 0.0,
            z: 0.5,
        };
        // At zoom 0.5, the 24 screen-px header sits at world y in [52, 100].
        assert_eq!(
            it.hit_test_card_or_header(&board, Point::new(180.0, 65.0))
                .map(|c| c.id.as_str()),
            Some("ab1")
        );
        // Above the header (y = 40) still misses.
        assert!(
            it.hit_test_card_or_header(&board, Point::new(180.0, 40.0))
                .is_none()
        );

        // Start a card move drag, then press Backspace mid-drag; pointer_up must not push stale undo.
        it.selected_cards = vec!["ab1".into()];
        it.pending_undo = Some(board.clone());
        it.drag = Some(DragAction::MoveCards {
            start_world: Point::new(150.0, 150.0),
            origins: vec![("ab1".into(), Point::new(100.0, 100.0))],
            area_members: Vec::new(),
        });
        let mut history = History::new(16);
        let cmds = key(&mut it, "Backspace", false, false, &mut board, &mut history);
        assert!(cmds.contains(&AppCommand::SaveBoard));
        assert!(board.card("ab1").is_none());
        assert_eq!(board.excluded_artboards, ["/deck/01.html"]);
        assert!(it.drag.is_none());
        assert!(it.pending_undo.is_none());
        assert!(history.can_undo());
        // Undoing once restores ab1 cleanly (no duplicate stale snapshot left behind).
        let _ = key(&mut it, "z", true, false, &mut board, &mut history);
        assert!(board.card("ab1").is_some());
        assert!(board.excluded_artboards.is_empty());
        assert!(!history.can_undo());
    }
}
