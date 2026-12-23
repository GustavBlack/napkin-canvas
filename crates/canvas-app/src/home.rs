//! The home screen: the boards on this machine's list, one card each.
//!
//! [`Shelf`] is the part with no window in it: the boards, the name filter and which card the
//! keyboard is on. [`Home`] adds the window, the pointer, the card menu and the New board
//! dialog, and asks the [`crate::shell`] to open what the person picks. Folders are only looked
//! at by the [`Loader`] thread: a slow disk, or macOS asking for permission to read Documents,
//! must not hold up the window.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use canvas_html::InlineTextEditor;
use canvas_model::boards::{self, BoardList, BoardRecord, BoardSummary, DATA_DIR_NAME};
use canvas_model::{Point, now_ms};
use canvas_render::home::{
    HOME_BACK, HOME_CARD_PREFIX, HOME_CONNECT_PREFIX, HOME_DIALOG_CANCEL, HOME_DIALOG_CREATE,
    HOME_DIALOG_PLACE, HOME_EXAMPLE, HOME_MENU, HOME_MENU_COPY, HOME_MENU_REMOVE, HOME_MENU_REVEAL,
    HOME_MENU_WINDOW, HOME_MORE_PREFIX, HOME_NEW, HOME_OPEN_FOLDER, HOME_SCRIM,
};
use canvas_render::{
    CARET_BLINK_MS, HUD_THEME_TOGGLE, HUD_TOAST, HomeCard, HomeConnect, HomeDialog, HomeField,
    HomeLayout, HomeView, HudHitTarget, Theme, ThemeMode, draw_home, hud_hit_test,
    reset_caret_blink,
};
use skia_safe::Image;
use winit::cursor::{Cursor, CursorIcon};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{
    ButtonSource, ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, PointerSource,
    WindowEvent,
};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData, Window};

use crate::app::{LINE_SCROLL_POINTS, TOAST_DURATION, macos_window_number, reap, shortcut_key};
use crate::boards_menu;
use crate::metal::{MetalError, MetalSurface};
use crate::previews::{Previews, Update};
use crate::shell::Stage;
use crate::text_keys;

/// What a new board is called until it is given a name.
const NEW_NAME: &str = "Untitled";

// ---------------------------------------------------------------------------------------------
// The boards shown
// ---------------------------------------------------------------------------------------------

/// The picture on a card.
#[derive(Debug, Clone, Default)]
enum Picture {
    /// Not made or not loaded yet.
    #[default]
    Waiting,
    /// There is nothing to show.
    Blank,
    Ready(Image),
}

/// A board on the list, with what the loader has found out about it so far.
#[derive(Debug, Clone)]
struct Entry {
    record: BoardRecord,
    name: String,
    summary: Option<BoardSummary>,
    picture: Picture,
}

/// The boards, which of them the filter lets through, and which one the keyboard is on.
#[derive(Debug, Default)]
struct Shelf {
    entries: Vec<Entry>,
    filter: String,
    /// Folder of the board the keyboard is on. By folder, so that it stays on the same board
    /// when the list is read again.
    selected: Option<PathBuf>,
}

/// Whether a board's `name` matches what was typed: every word of it, in any order and case.
fn matches(name: &str, filter: &str) -> bool {
    let name = name.to_lowercase();
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|word| name.contains(word))
}

impl Shelf {
    /// Takes a freshly read list, keeping what is known about the boards still on it.
    fn set_records(&mut self, records: Vec<BoardRecord>) {
        let mut old = std::mem::take(&mut self.entries);
        self.entries = records
            .into_iter()
            .map(|record| {
                let known = old
                    .iter()
                    .position(|e| e.record.folder == record.folder)
                    .map(|at| old.swap_remove(at));
                let (summary, picture) = known.map_or_else(Default::default, |e| {
                    // The time it was opened comes from the list, not from the last look.
                    let summary = e.summary.map(|s| BoardSummary {
                        record: record.clone(),
                        ..s
                    });
                    (summary, e.picture)
                });
                Entry {
                    name: record.name(),
                    record,
                    summary,
                    picture,
                }
            })
            .collect();
        self.keep_selection_visible();
    }

    fn set_filter(&mut self, filter: &str) {
        if self.filter != filter {
            self.filter = filter.to_owned();
            // The best match for what is being typed is the first one.
            self.selected = None;
            self.keep_selection_visible();
        }
    }

    fn visible(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|e| matches(&e.name, &self.filter))
    }

    fn get(&self, index: usize) -> Option<&Entry> {
        self.visible().nth(index)
    }

    fn entry_mut(&mut self, folder: &Path) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.record.folder == folder)
    }

    fn selected_index(&self) -> Option<usize> {
        let folder = self.selected.as_ref()?;
        self.visible().position(|e| e.record.folder == *folder)
    }

    fn select(&mut self, index: usize) {
        self.selected = self.get(index).map(|e| e.record.folder.clone());
    }

    /// The first board is selected when the selected one is not shown.
    fn keep_selection_visible(&mut self) {
        if self.selected_index().is_none() {
            self.select(0);
        }
    }

    /// Moves the selection by whole cards or rows of `columns`. A step off the end of the
    /// boards goes no further than the last one; a step off the top stays.
    fn step(&mut self, columns: usize, dx: isize, dy: isize) {
        let count = self.visible().count();
        let Some(last) = count.checked_sub(1) else {
            return;
        };
        let Some(at) = self.selected_index() else {
            self.select(0);
            return;
        };
        let by = dx + dy * columns as isize;
        let to = at as isize + by;
        let to = if to < 0 {
            at
        } else if to as usize > last {
            // Down from a full row to a shorter last one goes to its end.
            if at / columns < last / columns {
                last
            } else {
                at
            }
        } else {
            to as usize
        };
        self.select(to);
    }
}

// ---------------------------------------------------------------------------------------------
// Looking at the folders
// ---------------------------------------------------------------------------------------------

enum Ask {
    /// Count what is in these boards. Replaces what was asked before.
    Look(Vec<BoardRecord>),
    /// Get pictures of these boards; `true` for one that already has a picture on screen and
    /// only needs it checked.
    Picture(Vec<(BoardRecord, bool)>),
}

enum Found {
    Summary(BoardSummary),
    Picture(PathBuf, Picture),
}

/// Reads boards and draws their pictures on a thread of its own.
struct Loader {
    asks: Sender<Ask>,
    found: Receiver<Found>,
}

impl Loader {
    fn start(previews: Option<Previews>, wake: impl Fn() + Send + 'static) -> Self {
        let (asks, ask_rx) = mpsc::channel();
        let (found_tx, found) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("canvas-home-loader".into())
            .spawn(move || run_loader(previews.as_ref(), &ask_rx, &found_tx, wake));
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot start the home screen's loader");
        }
        Self { asks, found }
    }

    fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }
}

fn run_loader(
    previews: Option<&Previews>,
    asks: &Receiver<Ask>,
    found: &Sender<Found>,
    wake: impl Fn(),
) {
    let mut look: VecDeque<BoardRecord> = VecDeque::new();
    let mut load: VecDeque<BoardRecord> = VecDeque::new();
    let mut check: VecDeque<BoardRecord> = VecDeque::new();
    let mut tidied = false;
    loop {
        let idle = look.is_empty() && load.is_empty() && check.is_empty();
        let ask = if idle {
            match asks.recv() {
                Ok(ask) => Some(ask),
                Err(_) => return,
            }
        } else {
            match asks.try_recv() {
                Ok(ask) => Some(ask),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        };
        match ask {
            Some(Ask::Look(records)) => {
                if !std::mem::replace(&mut tidied, true)
                    && let Some(previews) = previews
                {
                    previews.tidy(&records);
                }
                look = records.into();
                continue;
            }
            Some(Ask::Picture(records)) => {
                load = records
                    .iter()
                    .filter(|(_, shown)| !shown)
                    .map(|(record, _)| record.clone())
                    .collect();
                check = records.into_iter().map(|(record, _)| record).collect();
                continue;
            }
            None => {}
        }
        // Quick things first: the kept pictures, then the counts, then drawing.
        let result = if let Some(record) = load.pop_front() {
            previews
                .and_then(|previews| previews.cached(&record))
                .map(|image| Found::Picture(record.folder, Picture::Ready(image)))
        } else if let Some(record) = look.pop_front() {
            Some(Found::Summary(boards::summarize(record)))
        } else if let (Some(record), Some(previews)) = (check.pop_front(), previews) {
            let picture = match previews.update(&record) {
                Ok(Update::Same) => None,
                Ok(Update::New(image)) => Some(Picture::Ready(image)),
                Ok(Update::Blank) => Some(Picture::Blank),
                Err(error) => {
                    tracing::debug!(%error, folder = %record.folder.display(), "no board picture");
                    None
                }
            };
            picture.map(|picture| Found::Picture(record.folder, picture))
        } else {
            None
        };
        if let Some(result) = result {
            if found.send(result).is_err() {
                return;
            }
            wake();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Making boards
// ---------------------------------------------------------------------------------------------

/// The record a folder is opened with: the one on the list, or a plain board of its own.
pub(crate) fn record_for(list: Option<&BoardList>, folder: &Path) -> BoardRecord {
    list.map_or_else(Vec::new, BoardList::records)
        .into_iter()
        .find(|record| record.folder == folder)
        .unwrap_or_else(|| BoardRecord {
            folder: folder.to_path_buf(),
            data_dir: folder.join(DATA_DIR_NAME),
            project: "default".into(),
            opened_ms: 0,
            opens: 0,
        })
}

const EXAMPLE_NAME: &str = "Example deck";
/// The example deck, carried in the program so that it is there however it was installed.
const EXAMPLE: [(&str, &str); 5] = [
    (
        "01-cover.html",
        include_str!("../../../examples/demo-deck/01-cover.html"),
    ),
    (
        "02-overview.html",
        include_str!("../../../examples/demo-deck/02-overview.html"),
    ),
    (
        "03-agents.html",
        include_str!("../../../examples/demo-deck/03-agents.html"),
    ),
    (
        "04-features.html",
        include_str!("../../../examples/demo-deck/04-features.html"),
    ),
    (
        "tokens.css",
        include_str!("../../../examples/demo-deck/tokens.css"),
    ),
];

/// Puts a copy of the example deck in `place`, to be changed freely, and returns its folder.
/// One that is already there is left as it is.
fn write_example(place: &Path) -> std::io::Result<PathBuf> {
    let folder = place.join(EXAMPLE_NAME);
    if !folder.exists() {
        std::fs::create_dir_all(&folder)?;
        for (name, text) in EXAMPLE {
            std::fs::write(folder.join(name), text)?;
        }
    }
    Ok(folder)
}

/// What connects an agent to whichever board is open: one message that any agent can be given.
/// `program` is how a terminal finds this program.
pub(crate) fn connect_commands(program: &str, port: u16) -> Vec<HomeConnect> {
    let url = match port {
        0 | canvas_server::DEFAULT_PORT => String::new(),
        port => format!(" --url http://127.0.0.1:{port}"),
    };
    vec![HomeConnect {
        client: "Any agent",
        command: agent_message(program, &url),
    }]
}

/// The message a person pastes into an agent's chat. It names no agent: each one knows where
/// its own MCP settings are, and the bridge takes the agent's name from the client.
fn agent_message(program: &str, url: &str) -> String {
    let elsewhere = if url.is_empty() {
        String::new()
    } else {
        format!(" Add `{}` to each of them.", url.trim_start())
    };
    format!(
        "Connect to Napkin Canvas with this MCP server command: {program} mcp{url}\n\
         \n\
         Napkin Canvas is the board I look at your designs on. Add that command to your own MCP \
         settings as a local (stdio) server named napkin. If it only loads after a restart, tell \
         me. Then call its agent_join tool and follow the instructions the server gives you.\n\
         \n\
         If you cannot add MCP servers, use the shell instead: `{program} api OP JSON` runs any \
         operation (`{program} api artboard.list`), and `{program} shot`, `{program} inspect` \
         and `{program} patch` work on one file.{elsewhere}\n\
         \n\
         You design by writing ordinary .html files into the board's folder; each file appears \
         on the board as an artboard. `{program} boards` lists the folders, the one opened last \
         first. Look at a screenshot of your work before you tell me it is done."
    )
}

/// How a terminal can run this program: `napkin` when that is what the shell finds, else its
/// full path, quoted. An app started from the Dock has no `napkin` on its `PATH`.
pub(crate) fn program_for_terminal(exe: &Path, path_var: Option<&std::ffi::OsStr>) -> String {
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let on_path = path_var.is_some_and(|dirs| {
        std::env::split_paths(dirs)
            .map(|dir| dir.join("napkin"))
            .find(|candidate| candidate.is_file())
            .and_then(|found| std::fs::canonicalize(found).ok())
            .is_some_and(|found| found == real)
    });
    if on_path {
        return "napkin".to_owned();
    }
    let path = exe.display().to_string();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    if path.chars().all(plain) {
        path
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

// ---------------------------------------------------------------------------------------------
// The screen
// ---------------------------------------------------------------------------------------------

/// What the home screen wants the shell to do.
#[derive(Debug, Clone)]
pub(crate) enum Request {
    /// Show this board in the window.
    Open(BoardRecord),
    /// Go back to the board that is open behind.
    Back,
}

/// The New board dialog: what is typed, and the folder the board's folder goes in.
struct NewBoard {
    name: InlineTextEditor,
    place: PathBuf,
}

/// What the system's folder panel was opened for.
#[derive(Debug, Clone, Copy)]
enum Picking {
    BoardToOpen,
    PlaceForNew,
}

/// The home screen and, while it is the one in front, the window.
pub(crate) struct Home {
    list: Option<BoardList>,
    shelf: Shelf,
    loader: Loader,
    connect: Vec<HomeConnect>,
    theme: Theme,

    window: Option<Box<dyn Window>>,
    metal: Option<MetalSurface>,
    modifiers: ModifiersState,

    filter: InlineTextEditor,
    dialog: Option<NewBoard>,
    menu: Option<usize>,
    scroll: f64,
    cursor: Point,
    pressed: Option<String>,
    cursor_shown: CursorIcon,
    targets: Vec<HudHitTarget>,
    toast: Option<(String, Instant)>,
    /// The boards whose pictures are loaded, by folder.
    pictured: Vec<PathBuf>,
    /// Folder and name of the board open behind this screen.
    behind: Option<(PathBuf, String)>,
    request: Option<Request>,

    proxy: EventLoopProxy,
    picked_tx: Sender<(Picking, Option<PathBuf>)>,
    picked: Receiver<(Picking, Option<PathBuf>)>,
    /// The system's folder panel is open.
    picking: bool,
    clipboard: Option<arboard::Clipboard>,
}

impl Home {
    pub(crate) fn new(
        list: Option<BoardList>,
        connect: Vec<HomeConnect>,
        theme: ThemeMode,
        proxy: EventLoopProxy,
    ) -> Self {
        let previews = list
            .as_ref()
            .map(|list| Previews::at(list.home().join("previews")));
        let wake = proxy.clone();
        let (picked_tx, picked) = mpsc::channel();
        Self {
            loader: Loader::start(previews, move || wake.wake_up()),
            list,
            shelf: Shelf::default(),
            connect,
            theme: Theme::for_mode(theme),
            window: None,
            metal: None,
            modifiers: ModifiersState::empty(),
            filter: InlineTextEditor::plain("filter", ""),
            dialog: None,
            menu: None,
            scroll: 0.0,
            cursor: Point::default(),
            pressed: None,
            cursor_shown: CursorIcon::Default,
            targets: Vec::new(),
            toast: None,
            pictured: Vec::new(),
            behind: None,
            request: None,
            proxy,
            picked_tx,
            picked,
            picking: false,
            clipboard: None,
        }
    }

    pub(crate) fn theme_mode(&self) -> ThemeMode {
        self.theme.mode
    }

    pub(crate) fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    pub(crate) fn has_request(&self) -> bool {
        self.request.is_some()
    }

    /// The board behind is closed, and there is nothing to go back to.
    pub(crate) fn close_behind(&mut self) {
        self.behind = None;
        self.request_redraw();
    }

    pub(crate) fn show_toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
        self.request_redraw();
    }

    /// Takes the window and shows the boards as they are now. `behind` is the board that
    /// stays open meanwhile.
    pub(crate) fn enter(
        &mut self,
        stage: Stage,
        theme: ThemeMode,
        behind: Option<(PathBuf, String)>,
    ) {
        let Stage {
            window,
            metal,
            modifiers,
        } = stage;
        window.set_title("Napkin Canvas");
        window.set_cursor(Cursor::Icon(CursorIcon::Default));
        self.cursor_shown = CursorIcon::Default;
        self.window = Some(window);
        self.metal = Some(metal);
        self.modifiers = modifiers;
        self.theme = Theme::for_mode(theme);
        // Coming from a board, the keyboard starts on that board.
        self.shelf.selected = behind.as_ref().map(|(folder, _)| folder.clone());
        self.behind = behind;
        self.request = None;
        self.scroll = 0.0;
        self.set_ime(true);
        self.refresh();
        self.scroll_to_selection();
    }

    /// Hands the window over, leaving nothing typed or open for the next visit.
    pub(crate) fn leave(&mut self) -> Option<Stage> {
        self.set_ime(false);
        self.dialog = None;
        self.menu = None;
        self.pressed = None;
        self.toast = None;
        self.filter = InlineTextEditor::plain("filter", "");
        self.shelf.set_filter("");
        Some(Stage {
            window: self.window.take()?,
            metal: self.metal.take()?,
            modifiers: std::mem::take(&mut self.modifiers),
        })
    }

    /// Reads the list again and has the loader look at every board on it.
    fn refresh(&mut self) {
        let records = self.list.as_ref().map_or_else(Vec::new, BoardList::records);
        self.shelf.set_records(records.clone());
        self.loader.ask(Ask::Look(records));
        // Pictures already on screen are checked again too.
        self.pictured.clear();
        self.request_redraw();
    }

    // -- window --------------------------------------------------------------------------------

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn scale_factor(&self) -> f64 {
        self.window
            .as_ref()
            .map(|w| w.scale_factor())
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0)
    }

    fn viewport(&self) -> (f32, f32) {
        self.window.as_ref().map_or((0.0, 0.0), |window| {
            let size = window.surface_size();
            let scale = self.scale_factor();
            (
                (f64::from(size.width) / scale) as f32,
                (f64::from(size.height) / scale) as f32,
            )
        })
    }

    fn logical(&self, position: PhysicalPosition<f64>) -> Point {
        let p: LogicalPosition<f64> = position.to_logical(self.scale_factor());
        Point::new(p.x, p.y)
    }

    fn primary(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.modifiers.meta_key()
        } else {
            self.modifiers.control_key()
        }
    }

    fn layout(&self) -> HomeLayout {
        HomeLayout::new(self.viewport(), self.shelf.visible().count())
    }

    /// The input method is on for as long as the screen shows: typing always goes somewhere.
    fn set_ime(&self, on: bool) {
        let Some(window) = &self.window else {
            return;
        };
        let request = if on {
            let data = ImeRequestData::default().with_cursor_area(
                LogicalPosition::new(40.0, 40.0).into(),
                LogicalSize::new(240.0, 20.0).into(),
            );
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
    }

    // -- events --------------------------------------------------------------------------------

    /// Collects what the loader and the folder panel have to say.
    pub(crate) fn on_wake(&mut self) {
        let mut changed = false;
        while let Ok(found) = self.loader.found.try_recv() {
            changed = true;
            match found {
                Found::Summary(summary) => {
                    if let Some(entry) = self.shelf.entry_mut(&summary.record.folder) {
                        entry.summary = Some(summary);
                    }
                }
                Found::Picture(folder, picture) => {
                    // One scrolled away meanwhile is not kept in memory.
                    if self.pictured.contains(&folder)
                        && let Some(entry) = self.shelf.entry_mut(&folder)
                    {
                        entry.picture = picture;
                    }
                }
            }
        }
        while let Ok((picking, folder)) = self.picked.try_recv() {
            changed = true;
            self.picking = false;
            let Some(folder) = folder else {
                continue;
            };
            match picking {
                Picking::BoardToOpen => self.open_folder(&folder),
                Picking::PlaceForNew => {
                    if let Some(dialog) = &mut self.dialog {
                        dialog.place = folder;
                    }
                }
            }
        }
        if changed {
            self.request_redraw();
        }
    }

    pub(crate) fn on_window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::SurfaceResized(size) => {
                if let Some(metal) = &mut self.metal {
                    metal.resize(size.width, size.height);
                }
                self.menu = None;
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
                let at = self.logical(position);
                self.on_pointer_moved(at);
            }
            WindowEvent::PointerLeft { .. } => self.on_pointer_moved(Point::new(-1.0, -1.0)),
            WindowEvent::PointerButton {
                state,
                position,
                button,
                ..
            } if button.clone().mouse_button() == Some(MouseButton::Left) => {
                let at = self.logical(position);
                match state {
                    ElementState::Pressed => self.on_pointer_pressed(at),
                    ElementState::Released => self.on_pointer_released(at),
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y) * LINE_SCROLL_POINTS,
                    MouseScrollDelta::PixelDelta(p) => p.y / self.scale_factor(),
                    _ => return,
                };
                self.on_wheel(dy);
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. } => self.on_key_event(&event),
            WindowEvent::Ime(ime) => self.on_ime(ime),
            // Boards may have been opened, changed or deleted while the window was away.
            WindowEvent::Focused(true) => self.refresh(),
            WindowEvent::Focused(false) => {
                self.modifiers = ModifiersState::empty();
                self.pressed = None;
            }
            _ => {}
        }
    }

    fn target_at(&self, at: Point) -> Option<&str> {
        hud_hit_test(&self.targets, at).map(|t| t.id.as_str())
    }

    fn on_pointer_moved(&mut self, at: Point) {
        let before = self.target_at(self.cursor).map(str::to_owned);
        self.cursor = at;
        let now = self.target_at(at).map(str::to_owned);
        self.update_cursor();
        if before != now {
            self.request_redraw();
        }
    }

    fn update_cursor(&mut self) {
        use canvas_render::home::{HOME_DIALOG, HOME_DIALOG_NAME, HOME_FILTER};
        let icon = match self.target_at(self.cursor) {
            Some(HOME_FILTER | HOME_DIALOG_NAME) => CursorIcon::Text,
            Some(HOME_SCRIM | HOME_DIALOG | HOME_MENU) | None => CursorIcon::Default,
            Some(_) => CursorIcon::Pointer,
        };
        if icon != self.cursor_shown
            && let Some(window) = &self.window
        {
            window.set_cursor(Cursor::Icon(icon));
            self.cursor_shown = icon;
        }
    }

    fn on_pointer_pressed(&mut self, at: Point) {
        self.on_pointer_moved(at);
        self.pressed = self.target_at(at).map(str::to_owned);
        let in_menu = self
            .pressed
            .as_deref()
            .is_some_and(|id| id.starts_with(HOME_MENU));
        if self.menu.is_some() && !in_menu {
            // Pressing outside an open menu only closes it, except on another `⋯`.
            self.menu = None;
            let more = |id: &String| id.starts_with(HOME_MORE_PREFIX);
            self.pressed = self.pressed.take().filter(more);
            self.request_redraw();
        }
    }

    /// A button works when it is pressed and released on, so that a press can be taken back
    /// by moving away.
    fn on_pointer_released(&mut self, at: Point) {
        self.on_pointer_moved(at);
        let released = self.target_at(at).map(str::to_owned);
        if let Some(id) = self.pressed.take()
            && released.as_ref() == Some(&id)
        {
            self.on_click(&id);
        }
    }

    fn on_wheel(&mut self, dy: f64) {
        if self.dialog.is_some() {
            return;
        }
        self.menu = None;
        self.scroll = (self.scroll - dy).clamp(0.0, self.layout().max_scroll);
        self.request_redraw();
    }

    fn scroll_to_selection(&mut self) {
        if let Some(index) = self.shelf.selected_index() {
            self.scroll = self.layout().scroll_to_show(index, self.scroll);
        }
        self.request_redraw();
    }

    fn on_click(&mut self, id: &str) {
        self.request_redraw();
        let index = |prefix: &str| id.strip_prefix(prefix)?.parse::<usize>().ok();
        match id {
            HOME_BACK => self.request = Some(Request::Back),
            HOME_NEW => self.start_new_board(),
            HOME_OPEN_FOLDER => self.pick_folder(Picking::BoardToOpen),
            HOME_EXAMPLE => self.open_example(),
            HUD_THEME_TOGGLE => self.theme = Theme::for_mode(self.theme.mode.toggled()),
            HUD_TOAST => self.toast = None,
            HOME_DIALOG_CREATE => self.create_board(),
            HOME_DIALOG_CANCEL | HOME_SCRIM => self.dialog = None,
            HOME_DIALOG_PLACE => self.pick_folder(Picking::PlaceForNew),
            HOME_MENU_WINDOW | HOME_MENU_REVEAL | HOME_MENU_COPY | HOME_MENU_REMOVE => {
                if let Some(index) = self.menu.take() {
                    self.on_menu(id, index);
                }
            }
            _ => {
                if let Some(index) = index(HOME_CARD_PREFIX) {
                    self.shelf.select(index);
                    self.open_card(index, self.primary());
                } else if let Some(index) = index(HOME_MORE_PREFIX) {
                    self.shelf.select(index);
                    self.menu = Some(index);
                } else if let Some(index) = index(HOME_CONNECT_PREFIX) {
                    self.copy_connect(index);
                }
            }
        }
    }

    fn on_menu(&mut self, id: &str, index: usize) {
        let Some(entry) = self.shelf.get(index) else {
            return;
        };
        let (record, name) = (entry.record.clone(), entry.name.clone());
        match id {
            HOME_MENU_WINDOW => self.open_card(index, true),
            HOME_MENU_REVEAL => {
                let shown = boards_menu::reveal_command(&record.folder)
                    .spawn()
                    .and_then(reap);
                if let Err(error) = shown {
                    self.show_toast(format!("Could not show the folder: {error}"));
                }
            }
            HOME_MENU_COPY => {
                let path = record.folder.display().to_string();
                self.copy(path.clone(), format!("Copied {path}"));
            }
            HOME_MENU_REMOVE => {
                let removed = self.list.as_ref().map(|list| list.forget(&record.folder));
                match removed {
                    Some(Err(error)) => {
                        self.show_toast(format!("Could not change the list: {error}"));
                    }
                    _ => self.show_toast(format!(
                        "Removed {name} from the list. Its files are still in {}",
                        boards::display_path(&record.folder)
                    )),
                }
                self.refresh();
            }
            _ => {}
        }
    }

    fn open_card(&mut self, index: usize, new_window: bool) {
        let Some(entry) = self.shelf.get(index) else {
            return;
        };
        let (record, name) = (entry.record.clone(), entry.name.clone());
        if entry.summary.as_ref().is_some_and(|s| !s.exists) {
            self.show_toast(format!(
                "The folder of {name} is gone: {}. Its menu can take it off the list.",
                boards::display_path(&record.folder)
            ));
            return;
        }
        if !new_window {
            self.request = Some(Request::Open(record));
            return;
        }
        let opened = std::env::current_exe().and_then(|exe| {
            boards_menu::open_command(&exe, &record, self.theme.mode)
                .spawn()
                .and_then(reap)
        });
        match opened {
            Ok(()) => self.show_toast(format!("Opening {name} in a new window")),
            Err(error) => self.show_toast(format!("Could not open {name}: {error}")),
        }
    }

    /// Opens `folder` as a board, with what the list knows about it.
    pub(crate) fn open_folder(&mut self, folder: &Path) {
        match std::fs::canonicalize(folder) {
            Ok(folder) => {
                self.request = Some(Request::Open(record_for(self.list.as_ref(), &folder)));
            }
            Err(error) => self.show_toast(format!(
                "Cannot open {}: {error}",
                boards::display_path(folder)
            )),
        }
        self.request_redraw();
    }

    fn open_example(&mut self) {
        let Some(place) = boards::new_boards_dir() else {
            self.show_toast("There is no home folder to put the example in.");
            return;
        };
        match write_example(&place) {
            Ok(folder) => self.open_folder(&folder),
            Err(error) => self.show_toast(format!("Could not write the example deck: {error}")),
        }
    }

    // -- new board -----------------------------------------------------------------------------

    fn start_new_board(&mut self) {
        let Some(place) = boards::new_boards_dir() else {
            self.show_toast("There is no home folder. Use Open folder… instead.");
            return;
        };
        let mut name = InlineTextEditor::plain("name", boards::free_board_name(&place, NEW_NAME));
        name.select_all();
        self.menu = None;
        self.dialog = Some(NewBoard { name, place });
        reset_caret_blink();
        self.request_redraw();
    }

    fn create_board(&mut self) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        dialog.name.commit_preedit();
        let name = dialog.name.buffer.trim().to_owned();
        if boards::new_board_problem(&dialog.place, &name).is_some() {
            return; // The dialog says why.
        }
        let folder = dialog.place.join(&name);
        match std::fs::create_dir_all(&folder) {
            Ok(()) => {
                self.dialog = None;
                self.open_folder(&folder);
            }
            Err(error) => self.show_toast(format!("Could not make the folder: {error}")),
        }
    }

    /// Opens the system's folder panel on this window. The answer comes back through
    /// [`Self::on_wake`]: the panel must not run inside an event handler.
    fn pick_folder(&mut self, picking: Picking) {
        if self.picking {
            return;
        }
        let mut panel = rfd::AsyncFileDialog::new().set_title(match picking {
            Picking::BoardToOpen => "Open a folder of artboards",
            Picking::PlaceForNew => "Where to keep the new board",
        });
        if let Some(window) = &self.window {
            panel = panel.set_parent(window);
        }
        let start = match (&self.dialog, picking) {
            (Some(dialog), Picking::PlaceForNew) => Some(dialog.place.clone()),
            _ => None,
        };
        if let Some(start) = start.filter(|dir| dir.is_dir()).or_else(boards::home_dir) {
            panel = panel.set_directory(start);
        }
        let answer = panel.pick_folder();
        let (tx, proxy) = (self.picked_tx.clone(), self.proxy.clone());
        let waiting = std::thread::Builder::new()
            .name("canvas-folder-panel".into())
            .spawn(move || {
                let folder = block_on(answer).map(|picked| picked.path().to_path_buf());
                let _ = tx.send((picking, folder));
                proxy.wake_up();
            });
        self.picking = waiting.is_ok();
    }

    // -- keyboard ------------------------------------------------------------------------------

    fn on_key_event(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let (primary, modifiers) = (self.primary(), self.modifiers);
        let letter = shortcut_key(event);
        self.on_key(
            &event.logical_key,
            &letter,
            event.text.as_deref(),
            primary,
            modifiers.shift_key(),
            modifiers.alt_key(),
        );
    }

    /// `letter` is the key's Latin letter whatever the keyboard layout, for shortcuts.
    fn on_key(
        &mut self,
        key: &Key,
        letter: &str,
        text: Option<&str>,
        primary: bool,
        shift: bool,
        alt: bool,
    ) {
        self.request_redraw();
        let composing = self.editor().preedit.is_some();
        match key {
            Key::Named(NamedKey::Escape) => self.on_escape(),
            _ if composing => {}
            Key::Named(NamedKey::Enter) if self.dialog.is_some() => self.create_board(),
            Key::Named(NamedKey::Enter) => {
                self.menu = None;
                if let Some(index) = self.shelf.selected_index() {
                    self.open_card(index, primary);
                }
            }
            Key::Named(
                arrow @ (NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown),
            ) if self.dialog.is_none() => {
                self.menu = None;
                let (dx, dy) = match arrow {
                    NamedKey::ArrowLeft => (-1, 0),
                    NamedKey::ArrowRight => (1, 0),
                    NamedKey::ArrowUp => (0, -1),
                    _ => (0, 1),
                };
                self.shelf.step(self.layout().columns, dx, dy);
                self.scroll_to_selection();
            }
            Key::Named(named) if text_keys::is_edit_key(*named) => {
                let named = *named;
                self.edit(|e| text_keys::edit(e, named, primary, shift, alt));
            }
            _ if primary => self.on_shortcut(letter, shift),
            _ => {
                if let Some(text) =
                    text.filter(|t| !t.is_empty() && !t.chars().all(char::is_control))
                {
                    self.edit(|e| e.insert_text(text));
                }
            }
        }
    }

    /// Steps out one level: menu, dialog, filter, then back to the board behind.
    fn on_escape(&mut self) {
        if self.menu.take().is_some() || self.dialog.take().is_some() {
            return;
        }
        if self.filter.display_text().is_empty() {
            if self.behind.is_some() {
                self.request = Some(Request::Back);
            }
        } else {
            self.filter = InlineTextEditor::plain("filter", "");
            self.apply_filter();
        }
    }

    fn on_shortcut(&mut self, letter: &str, shift: bool) {
        match (letter, shift) {
            ("l", true) => self.theme = Theme::for_mode(self.theme.mode.toggled()),
            ("n", false) if self.dialog.is_none() => self.start_new_board(),
            ("o", false) if self.dialog.is_none() => self.pick_folder(Picking::BoardToOpen),
            ("a", false) => self.edit(InlineTextEditor::select_all),
            ("c", false) => {
                if let Some(text) = self.editor().selected_text().map(str::to_owned) {
                    self.copy(text, "Copied");
                }
            }
            ("x", false) => {
                let mut cut = None;
                self.edit(|e| cut = e.cut());
                if let Some(text) = cut {
                    self.copy(text, "Cut");
                }
            }
            ("v", false) => {
                if let Some(text) = self.clipboard().and_then(|c| c.get_text().ok()) {
                    self.edit(|e| e.insert_text(&text.replace(['\n', '\r'], " ")));
                }
            }
            ("z", _) => self.edit(|e| {
                if shift {
                    e.redo();
                } else {
                    e.undo();
                }
            }),
            _ => {}
        }
    }

    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Preedit(text, _) => {
                self.edit(|e| e.set_preedit((!text.is_empty()).then_some(text)));
            }
            Ime::Commit(text) => self.edit(|e| e.insert_text(&text)),
            _ => {}
        }
    }

    /// The field typing goes to: the dialog's name, or else the filter.
    fn editor(&self) -> &InlineTextEditor {
        self.dialog.as_ref().map_or(&self.filter, |d| &d.name)
    }

    fn edit(&mut self, edit: impl FnOnce(&mut InlineTextEditor)) {
        // The first-run screen has no filter to type into.
        if self.dialog.is_none() && self.shelf.entries.is_empty() {
            return;
        }
        edit(match &mut self.dialog {
            Some(dialog) => &mut dialog.name,
            None => &mut self.filter,
        });
        reset_caret_blink();
        if self.dialog.is_none() {
            self.menu = None;
            self.apply_filter();
        }
        self.request_redraw();
    }

    fn apply_filter(&mut self) {
        let text = self.filter.display_text();
        if text != self.shelf.filter {
            self.shelf.set_filter(&text);
            self.scroll = 0.0;
        }
    }

    // -- clipboard -----------------------------------------------------------------------------

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    fn copy(&mut self, text: String, done: impl Into<String>) {
        let copied = match self.clipboard() {
            Some(clipboard) => clipboard.set_text(text).map_err(|e| e.to_string()),
            None => Err("the clipboard is unavailable".to_owned()),
        };
        match copied {
            Ok(()) => self.show_toast(done),
            Err(error) => self.show_toast(format!("Copy failed: {error}")),
        }
    }

    fn copy_connect(&mut self, index: usize) {
        if let Some(connect) = self.connect.get(index).cloned() {
            self.copy(
                connect.command,
                "Copied. Paste it into your agent's chat and it connects itself.",
            );
        }
    }

    // -- frame ---------------------------------------------------------------------------------

    /// Asks for pictures of the boards on screen, and lets go of those scrolled far away.
    fn sync_pictures(&mut self) {
        let layout = self.layout();
        let count = self.shelf.visible().count();
        let near = layout.cards_near(self.scroll, count);
        let wanted: Vec<PathBuf> = self
            .shelf
            .visible()
            .skip(near.start)
            .take(near.len())
            .map(|e| e.record.folder.clone())
            .collect();
        if wanted == self.pictured {
            return;
        }
        let mut asks = Vec::new();
        for folder in &wanted {
            if let Some(entry) = self.shelf.entry_mut(folder) {
                let shown = !matches!(entry.picture, Picture::Waiting);
                asks.push((entry.record.clone(), shown));
            }
        }
        for entry in &mut self.shelf.entries {
            if !wanted.contains(&entry.record.folder) {
                entry.picture = Picture::Waiting;
            }
        }
        self.pictured = wanted;
        self.loader.ask(Ask::Picture(asks));
    }

    pub(crate) fn redraw(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= TOAST_DURATION)
        {
            self.toast = None;
        }
        self.scroll = self.scroll.clamp(0.0, self.layout().max_scroll);
        self.sync_pictures();

        let now = now_ms();
        let opening = match &self.request {
            Some(Request::Open(record)) => Some(record.folder.clone()),
            _ => None,
        };
        // Texts made for this frame, then the cards that borrow them.
        let texts: Vec<(String, String)> = self
            .shelf
            .visible()
            .map(|e| {
                let detail = if opening.as_ref() == Some(&e.record.folder) {
                    "Opening…".to_owned()
                } else {
                    e.summary
                        .as_ref()
                        .map_or_else(String::new, |s| s.detail(now))
                };
                (boards::display_path(&e.record.folder), detail)
            })
            .collect();
        let behind = self.behind.as_ref().map(|(folder, _)| folder);
        let cards: Vec<HomeCard<'_>> = self
            .shelf
            .visible()
            .zip(&texts)
            .map(|(entry, (folder, detail))| HomeCard {
                name: &entry.name,
                folder,
                detail,
                missing: entry.summary.as_ref().is_some_and(|s| !s.exists),
                blank: matches!(entry.picture, Picture::Blank),
                open_now: behind == Some(&entry.record.folder),
                preview: match &entry.picture {
                    Picture::Ready(image) => Some(image),
                    _ => None,
                },
            })
            .collect();
        let filter_text = self.filter.display_text();
        let dialog_text = self.dialog.as_ref().map(|d| {
            let name = d.name.display_text();
            let folder = boards::display_path(&d.place.join(name.trim()));
            let problem = boards::new_board_problem(&d.place, &name);
            (name, folder, problem)
        });
        let hovered = self.target_at(self.cursor).map(str::to_owned);
        let view = HomeView {
            viewport: self.viewport(),
            theme: &self.theme,
            cards: &cards,
            any_boards: !self.shelf.entries.is_empty(),
            filter: field(&self.filter, &filter_text),
            selected: self.shelf.selected_index(),
            hovered: hovered.as_deref(),
            scroll: self.scroll as f32,
            menu: self.menu,
            dialog: self.dialog.as_ref().zip(dialog_text.as_ref()).map(
                |(dialog, (name, folder, problem))| HomeDialog {
                    name: field(&dialog.name, name),
                    folder,
                    problem: problem.as_deref(),
                },
            ),
            back: self.behind.as_ref().map(|(_, name)| name.as_str()),
            connect: &self.connect,
            toast: self.toast.as_ref().map(|(text, _)| text.as_str()),
        };
        let scale = self
            .window
            .as_ref()
            .map_or(1.0, |window| window.scale_factor()) as f32;
        let Some(metal) = self.metal.as_mut() else {
            return;
        };
        let mut targets = Vec::new();
        let drawn = metal.draw_frame(scale, |canvas| {
            targets = draw_home(canvas, &view);
        });
        match drawn {
            Ok(()) => self.targets = targets,
            Err(MetalError::NoDrawable) => self.request_redraw(),
            Err(error) => tracing::warn!(%error, "frame dropped"),
        }
        // What is under the pointer may have changed with the frame.
        if self.target_at(self.cursor) != hovered.as_deref() {
            self.request_redraw();
        }
        self.update_cursor();
    }

    /// Asks for the frames that are due, and returns when the next one is.
    pub(crate) fn before_wait(&mut self, now: Instant) -> Option<Instant> {
        let toast_ends = self.toast.as_ref().map(|(_, at)| *at + TOAST_DURATION);
        if toast_ends.is_some_and(|at| at <= now) {
            self.request_redraw();
        }
        if self.shelf.entries.is_empty() && self.dialog.is_none() {
            return toast_ends;
        }
        // The caret of the field with the keyboard blinks.
        let blink = Duration::from_millis(u64::try_from(CARET_BLINK_MS).unwrap_or(530));
        let next = now + blink;
        Some(toast_ends.map_or(next, |at| at.min(next)))
    }

    // -- QA ------------------------------------------------------------------------------------

    /// The home screen's side of the QA driver (see [`crate::qa`]).
    pub(crate) fn handle_qa_command(&mut self, cmd: &serde_json::Value) -> serde_json::Value {
        let text = |key: &str| cmd.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let flag = |key: &str| cmd.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
        let number = |key: &str| cmd.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        self.on_wake();
        let at = Point::new(number("x"), number("y"));
        match text("op") {
            "state" | "redraw" => {}
            "move" => self.qa_move(at),
            "click" => self.qa_click(at),
            "wheel" => self.on_wheel(number("dy")),
            "click_hud" => {
                let id = text("id");
                self.redraw();
                let Some(rect) = self
                    .targets
                    .iter()
                    .rev()
                    .find(|t| t.id == id)
                    .map(|t| t.rect)
                else {
                    return serde_json::json!({
                        "ok": false,
                        "error": format!("hud target not found: {id}"),
                        "available": self.targets.iter().map(|t| &t.id).collect::<Vec<_>>(),
                    });
                };
                self.qa_click(rect.center());
            }
            "shortcut" | "editor_key" => {
                let name = text("key");
                let key = match name {
                    "Enter" => Key::Named(NamedKey::Enter),
                    "Escape" => Key::Named(NamedKey::Escape),
                    "Backspace" => Key::Named(NamedKey::Backspace),
                    "Delete" => Key::Named(NamedKey::Delete),
                    "ArrowLeft" => Key::Named(NamedKey::ArrowLeft),
                    "ArrowRight" => Key::Named(NamedKey::ArrowRight),
                    "ArrowUp" => Key::Named(NamedKey::ArrowUp),
                    "ArrowDown" => Key::Named(NamedKey::ArrowDown),
                    other => Key::Character(other.into()),
                };
                let typed = matches!(key, Key::Character(_)).then_some(name);
                let letter = name.to_lowercase();
                self.on_key(
                    &key,
                    &letter,
                    typed,
                    flag("primary"),
                    flag("shift"),
                    flag("alt"),
                );
            }
            "ime_commit" => self.on_ime(Ime::Commit(text("text").to_owned())),
            "open_folder" => self.open_folder(Path::new(text("path"))),
            other => {
                return serde_json::json!({
                    "ok": false,
                    "error": format!("unknown op on the home screen: {other}"),
                });
            }
        }
        self.redraw();
        self.qa_state_json()
    }

    /// The window's own events for the pointer at `at`, so that QA goes the way a mouse does.
    fn qa_move(&mut self, at: Point) {
        let position = LogicalPosition::new(at.x, at.y).to_physical(self.scale_factor());
        self.on_window_event(WindowEvent::PointerMoved {
            device_id: None,
            position,
            primary: true,
            source: PointerSource::Mouse,
        });
    }

    fn qa_click(&mut self, at: Point) {
        self.qa_move(at);
        let position = LogicalPosition::new(at.x, at.y).to_physical(self.scale_factor());
        for state in [ElementState::Pressed, ElementState::Released] {
            self.on_window_event(WindowEvent::PointerButton {
                device_id: None,
                state,
                position,
                primary: true,
                button: ButtonSource::Mouse(MouseButton::Left),
                is_macos_activation_click: false,
            });
        }
    }

    fn qa_state_json(&self) -> serde_json::Value {
        let boards: Vec<serde_json::Value> = self
            .shelf
            .visible()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "folder": e.record.folder,
                    "detail": e.summary.as_ref().map(|s| s.detail(now_ms())),
                    "exists": e.summary.as_ref().map(|s| s.exists),
                    "picture": match e.picture {
                        Picture::Waiting => "waiting",
                        Picture::Blank => "blank",
                        Picture::Ready(_) => "ready",
                    },
                })
            })
            .collect();
        serde_json::json!({
            "ok": true,
            "screen": "home",
            "window_id": self.window.as_deref().and_then(macos_window_number),
            "viewport": self.viewport(),
            "scale_factor": self.scale_factor(),
            "theme": if self.theme.is_dark() { "dark" } else { "light" },
            "boards": boards,
            "total": self.shelf.entries.len(),
            "filter": self.filter.display_text(),
            "selected": self.shelf.selected_index(),
            "scroll": self.scroll,
            "menu": self.menu,
            "dialog": self.dialog.as_ref().map(|d| serde_json::json!({
                "name": d.name.display_text(),
                "place": d.place,
                "problem": boards::new_board_problem(&d.place, &d.name.display_text()),
            })),
            "behind": self.behind.as_ref().map(|(folder, _)| folder),
            "connect": self.connect.iter().map(|c| &c.command).collect::<Vec<_>>(),
            "picking": self.picking,
            "toast": self.toast.as_ref().map(|(t, _)| t),
            "hud_targets": self.targets.iter().map(|t| serde_json::json!({
                "id": t.id,
                "x": t.rect.x,
                "y": t.rect.y,
                "w": t.rect.w,
                "h": t.rect.h,
            })).collect::<Vec<_>>(),
        })
    }
}

/// An editor as drawn. `text` is its [`InlineTextEditor::display_text`].
fn field<'a>(editor: &InlineTextEditor, text: &'a str) -> HomeField<'a> {
    HomeField {
        text,
        caret: editor.display_cursor(),
        selection: editor.selected_range().or(editor.preedit_range()),
    }
}

/// Waits for `future` on this thread.
fn block_on<T>(future: impl Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::sync::Arc::new(Unpark(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => return value,
            std::task::Poll::Pending => std::thread::park(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::previews::tests::Scratch;

    fn record(name: &str) -> BoardRecord {
        BoardRecord {
            folder: PathBuf::from("/boards").join(name),
            data_dir: PathBuf::from("/boards").join(name).join(".canvas-data"),
            project: "default".into(),
            opened_ms: 1,
            opens: 1,
        }
    }

    fn shelf(names: &[&str]) -> Shelf {
        let mut shelf = Shelf::default();
        shelf.set_records(names.iter().map(|n| record(n)).collect());
        shelf
    }

    fn shown(shelf: &Shelf) -> Vec<&str> {
        shelf.visible().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn typing_filters_by_name_and_selects_the_first_match() {
        let mut shelf = shelf(&["Pitch deck", "Осенний Каталог", "deck draft", "roadmap"]);
        assert_eq!(shelf.selected_index(), Some(0));
        shelf.select(3);
        shelf.set_filter("deck");
        assert_eq!(shown(&shelf), ["Pitch deck", "deck draft"]);
        assert_eq!(shelf.selected_index(), Some(0));
        shelf.set_filter("draft de");
        assert_eq!(shown(&shelf), ["deck draft"]);
        shelf.set_filter("каталог");
        assert_eq!(shown(&shelf), ["Осенний Каталог"]);
        shelf.set_filter("nothing like it");
        assert_eq!((shown(&shelf).len(), shelf.selected_index()), (0, None));
        shelf.step(4, 1, 0);
        assert_eq!(shelf.selected_index(), None);
        shelf.set_filter("  ");
        assert_eq!(shown(&shelf).len(), 4);
        assert_eq!(shelf.selected_index(), Some(0));
        // The folder's path is not its name.
        shelf.set_filter("boards");
        assert_eq!(shown(&shelf).len(), 0);
    }

    #[test]
    fn arrows_move_over_the_rows_and_stop_at_the_ends() {
        let names: Vec<String> = (0..10).map(|i| format!("b{i}")).collect();
        let mut shelf = shelf(&names.iter().map(String::as_str).collect::<Vec<_>>());
        // Rows of four: 0-3, 4-7, 8-9.
        for (dx, dy, at) in [
            (-1, 0, 0),
            (0, -1, 0),
            (1, 0, 1),
            (1, 0, 2),
            (1, 0, 3),
            (1, 0, 4),
            (0, 1, 8),
            (0, 1, 8),
            (0, -1, 4),
            (1, 0, 5),
            (1, 0, 6),
            (0, 1, 9),
            (1, 0, 9),
            (0, -1, 5),
        ] {
            shelf.step(4, dx, dy);
            assert_eq!(shelf.selected_index(), Some(at), "after ({dx}, {dy})");
        }
    }

    #[test]
    fn reading_the_list_again_keeps_the_selection_and_what_was_known() {
        let mut shelf = shelf(&["a", "b", "c"]);
        shelf.select(2);
        let summary = boards::summarize(record("c"));
        shelf.entry_mut(Path::new("/boards/c")).unwrap().summary = Some(summary);
        let mut newer = record("c");
        newer.opened_ms = 99;
        shelf.set_records(vec![newer, record("new"), record("a")]);
        assert_eq!(shelf.selected_index(), Some(0));
        let kept = shelf.get(0).unwrap().summary.as_ref().unwrap();
        assert_eq!(kept.record.opened_ms, 99);
        assert!(shelf.get(1).unwrap().summary.is_none());
        // The selected board leaves the list: the first one takes over.
        shelf.set_records(vec![record("new"), record("a")]);
        assert_eq!(shelf.selected_index(), Some(0));
        shelf.set_records(Vec::new());
        assert_eq!(shelf.selected_index(), None);
    }

    #[test]
    fn the_loader_reports_counts_and_pictures_and_shows_kept_ones_first() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let (deck, empty) = (scratch.deck("deck", 2), scratch.deck("empty", 0));
        previews.update(&deck).unwrap();
        // Changed since: the kept picture is shown, then a new one.
        std::fs::write(deck.folder.join("tokens.css"), "body { color: red }").unwrap();

        let loader = Loader::start(Some(previews), || {});
        loader.ask(Ask::Look(vec![deck.clone(), empty.clone()]));
        loader.ask(Ask::Picture(vec![
            (deck.clone(), false),
            (empty.clone(), false),
        ]));
        let (mut counts, mut pictures) = (Vec::new(), Vec::new());
        while counts.len() < 2 || pictures.len() < 3 {
            match loader.found.recv_timeout(Duration::from_secs(60)).unwrap() {
                Found::Summary(s) => counts.push((s.name, s.artboards)),
                Found::Picture(folder, picture) => {
                    let name = folder.file_name().unwrap().to_string_lossy().into_owned();
                    pictures.push((name, matches!(picture, Picture::Ready(_))));
                }
            }
        }
        assert_eq!(counts, [("deck".to_owned(), 2), ("empty".to_owned(), 0)]);
        assert_eq!(
            pictures,
            [
                ("deck".to_owned(), true),
                ("deck".to_owned(), true),
                ("empty".to_owned(), false)
            ]
        );
    }

    #[test]
    fn a_folder_is_opened_the_way_it_was_last_time() {
        let scratch = Scratch::new();
        let list = BoardList::at(scratch.0.join("home"));
        let folder = scratch.0.join("deck");
        list.note_opened(&folder, Path::new("/data/deck"), "draft")
            .unwrap();
        let known = record_for(Some(&list), &folder);
        assert_eq!(known.data_dir, Path::new("/data/deck"));
        assert_eq!(known.project, "draft");
        let other = record_for(Some(&list), Path::new("/elsewhere"));
        assert_eq!(other.data_dir, Path::new("/elsewhere/.canvas-data"));
        assert_eq!(other.project, "default");
    }

    #[test]
    fn the_example_is_a_whole_deck_and_is_never_written_over() {
        let scratch = Scratch::new();
        let folder = write_example(&scratch.0.join("Napkin")).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        let mut bundled = 0;
        for entry in std::fs::read_dir(source).unwrap().flatten() {
            if entry.path().is_file() {
                bundled += 1;
                assert_eq!(
                    std::fs::read(entry.path()).unwrap(),
                    std::fs::read(folder.join(entry.file_name())).unwrap()
                );
            }
        }
        assert_eq!(bundled, EXAMPLE.len());
        let cover = folder.join("01-cover.html");
        std::fs::write(&cover, "mine").unwrap();
        assert_eq!(write_example(&scratch.0.join("Napkin")).unwrap(), folder);
        assert_eq!(std::fs::read_to_string(cover).unwrap(), "mine");
    }

    #[test]
    fn the_connect_command_runs_from_any_terminal() {
        let scratch = Scratch::new();
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("napkin");
        std::fs::write(&exe, "").unwrap();
        let dirs = std::env::join_paths([Path::new("/nowhere"), &bin]).unwrap();
        assert_eq!(program_for_terminal(&exe, Some(&dirs)), "napkin");
        // Started from the Dock: not on the PATH, and the path has a space in it.
        let app = Path::new("/Applications/Napkin Canvas.app/Contents/MacOS/napkin");
        assert_eq!(
            program_for_terminal(app, Some(&dirs)),
            "'/Applications/Napkin Canvas.app/Contents/MacOS/napkin'"
        );
        assert_eq!(
            program_for_terminal(Path::new("/a/it's"), None),
            r"'/a/it'\''s'"
        );

        let commands = connect_commands("napkin", canvas_server::DEFAULT_PORT);
        // First the message for any agent: it names none, and its first line, which is what
        // the row shows, carries the command.
        assert_eq!((commands.len(), commands[0].client), (1, "Any agent"));
        assert_eq!(
            commands[0].command.lines().next(),
            Some("Connect to Napkin Canvas with this MCP server command: napkin mcp")
        );
        for name in ["Claude", "Codex", "--agent", "--url"] {
            assert!(!commands[0].command.contains(name), "{name}");
        }
        let elsewhere = connect_commands("napkin", 4420);
        assert!(
            elsewhere[0]
                .command
                .starts_with("Connect to Napkin Canvas with this MCP server command: napkin mcp --url http://127.0.0.1:4420\n")
        );
        assert!(
            elsewhere[0]
                .command
                .contains("Add `--url http://127.0.0.1:4420` to each of them.")
        );
    }
}
