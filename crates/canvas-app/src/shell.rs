//! The event loop and the one window, and who has it: the home screen or a board.
//!
//! Opening a board from the home screen puts it in the same window. Going back to the home
//! screen leaves that board, with its agent server, running behind it, so agents do not lose
//! their connection while the person looks around; it is closed when another board takes its
//! place. The window and its Metal surface are handed from one side to the other as a
//! [`Stage`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use canvas_model::boards::{self, BoardList, BoardRecord};
use canvas_render::ThemeMode;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{Window, WindowAttributes, WindowId};

#[cfg(target_os = "macos")]
use crate::app::activate_macos_app;
use crate::app::{CanvasApp, WINDOW_SIZE};
use crate::home::{self, Home, Request};
use crate::metal::MetalSurface;
use crate::qa::QaDriver;
use crate::{AppConfig, AppError, HomeConfig};

/// The window with everything that belongs to it, on its way from one screen to the other.
pub(crate) struct Stage {
    pub window: Box<dyn Window>,
    pub metal: MetalSurface,
    /// The keys held right now; their release is reported to whoever has the window then.
    pub modifiers: ModifiersState,
}

/// Presses right after a board opens are the second half of a double click on its card.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

struct Shell {
    home: Home,
    board: Option<CanvasApp>,
    /// Whether the home screen has the window (once there is one).
    at_home: bool,
    /// Theme to start with; `None` follows the system.
    theme: Option<ThemeMode>,
    host: String,
    port: u16,
    proxy: EventLoopProxy,
    window_id: Option<WindowId>,
    ignore_presses_until: Option<Instant>,
    qa: Option<QaDriver>,
    /// Shared with [`run`], which returns it.
    fatal: std::rc::Rc<std::cell::RefCell<Option<AppError>>>,
}

/// Runs the app until its window closes: on the board `open`, or on the home screen.
pub(crate) fn run(config: HomeConfig, open: Option<AppConfig>) -> Result<(), AppError> {
    let event_loop = EventLoop::new()?;
    let proxy = event_loop.create_proxy();
    let theme = open.as_ref().map(|open| open.theme).or(config.theme);
    let board = open
        .map(|open| CanvasApp::new(open, proxy.clone()))
        .transpose()?;
    // Kept until the event loop ends: the application only holds it weakly.
    #[cfg(target_os = "macos")]
    let _delegate = crate::mac_open::listen(proxy.clone());

    let program = std::env::current_exe().map_or_else(
        |_| "napkin".to_owned(),
        |exe| home::program_for_terminal(&exe, std::env::var_os("PATH").as_deref()),
    );
    let connect = home::connect_commands(&program, config.port);
    let fatal = std::rc::Rc::default();
    let shell = Shell {
        home: Home::new(
            BoardList::for_user(),
            connect,
            theme.unwrap_or_default(),
            proxy.clone(),
        ),
        at_home: board.is_none(),
        board,
        theme,
        host: config.host,
        port: config.port,
        qa: QaDriver::from_env(proxy.clone()),
        proxy,
        window_id: None,
        ignore_presses_until: None,
        fatal: std::rc::Rc::clone(&fatal),
    };
    event_loop.run_app(Box::new(shell))?;
    let error = fatal.borrow_mut().take();
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Whether a server can listen on `port`. Asked before a board is loaded, so that a port taken
/// by another window sends this one to a free port instead of failing.
fn port_is_free(host: &str, port: u16) -> bool {
    port == 0 || std::net::TcpListener::bind((host, port)).is_ok()
}

impl Shell {
    fn fail(&self, event_loop: &dyn ActiveEventLoop, error: AppError) {
        tracing::error!(%error, "canvas cannot continue");
        *self.fatal.borrow_mut() = Some(error);
        event_loop.exit();
    }

    /// Does what the screen in front asked for during the last event.
    fn follow_up(&mut self) {
        if self.at_home {
            match self.home.take_request() {
                Some(Request::Back) => self.show_board(false),
                Some(Request::Open(record)) => self.open(record),
                None => {}
            }
        } else if self.board.as_mut().is_some_and(CanvasApp::take_wants_home) {
            self.show_home();
        }
    }

    fn show_home(&mut self) {
        let Some(board) = &mut self.board else {
            return;
        };
        let theme = board.theme_mode();
        let behind = (
            board.workspace().to_path_buf(),
            board.board_name().to_owned(),
        );
        let Some(stage) = board.leave() else {
            return;
        };
        self.at_home = true;
        self.home.enter(stage, theme, Some(behind));
    }

    /// Puts the open board in the window; `first` when it has only just been opened.
    fn show_board(&mut self, first: bool) {
        let Some(board) = &mut self.board else {
            return;
        };
        let theme = self.home.theme_mode();
        let Some(stage) = self.home.leave() else {
            return;
        };
        self.at_home = false;
        self.ignore_presses_until = Some(Instant::now() + DOUBLE_CLICK);
        board.enter(stage, theme, first);
    }

    /// Opens `record` in the window, in place of the board that is open now.
    fn open(&mut self, record: BoardRecord) {
        let name = record.name();
        if let Some(board) = &self.board
            && board.shows(&record.folder, &record.data_dir, &record.project)
        {
            self.show_board(false);
            return;
        }
        // Looked at first, so that a folder that cannot be opened costs nobody the board
        // they have.
        if let Err(error) = std::fs::read_dir(&record.folder) {
            self.home.show_toast(format!("Cannot open {name}: {error}"));
            return;
        }
        // Closed before the next one starts: both want the same port.
        self.board = None;
        let port = if port_is_free(&self.host, self.port) {
            self.port
        } else {
            0
        };
        let opened = CanvasApp::new(
            AppConfig {
                workspace_dir: record.folder.clone(),
                data_dir: record.data_dir.clone(),
                project: record.project.clone(),
                host: self.host.clone(),
                port,
                theme: self.home.theme_mode(),
            },
            self.proxy.clone(),
        );
        match opened {
            Ok(mut board) => {
                note_opened(&record);
                if port != self.port {
                    board.show_toast(format!(
                        "Port {} is taken by another window. Agents reach this board at {}",
                        self.port,
                        board.server_url()
                    ));
                } else if board.is_empty() {
                    board.show_toast(format!(
                        "Empty so far. Your agent's .html files go in {}",
                        boards::display_path(&record.folder)
                    ));
                }
                self.board = Some(board);
                self.show_board(true);
            }
            Err(error) => {
                self.home.close_behind();
                self.home.show_toast(format!("Cannot open {name}: {error}"));
            }
        }
    }

    /// Opens a folder the system handed over: dropped on the Dock icon, or `Open With`.
    fn open_from_system(&mut self, path: &Path) {
        let folder: PathBuf = if path.is_file() {
            path.parent().unwrap_or(path).to_path_buf()
        } else {
            path.to_path_buf()
        };
        if !self.at_home {
            self.show_home();
        }
        self.home.open_folder(&folder);
    }

    /// Processes queued QA commands (`NAPKIN_QA_SOCK`). Each reply describes the screen in
    /// front once everything the command set off has happened and a frame of it is drawn.
    fn drain_qa(&mut self, event_loop: &dyn ActiveEventLoop) {
        while let Some(request) = self.qa.as_ref().and_then(QaDriver::try_recv) {
            let command = &request.payload;
            if command.get("op").and_then(|op| op.as_str()) == Some("quit") {
                let _ = request.reply.send(serde_json::json!({ "ok": true }));
                self.close(event_loop);
                return;
            }
            let was_home = self.at_home;
            let mut reply = self.qa_in_front(command);
            self.follow_up();
            if self.at_home != was_home {
                reply = self.qa_in_front(&serde_json::json!({ "op": "state" }));
            }
            let _ = request.reply.send(reply);
        }
    }

    fn qa_in_front(&mut self, command: &serde_json::Value) -> serde_json::Value {
        match &mut self.board {
            Some(board) if !self.at_home => board.handle_qa_command(command),
            _ => self.home.handle_qa_command(command),
        }
    }

    fn close(&mut self, event_loop: &dyn ActiveEventLoop) {
        if let Some(board) = &mut self.board {
            board.shutdown();
        }
        event_loop.exit();
    }
}

/// Puts a board that was just opened first on the list. It works the same without that, so a
/// list that cannot be written is only logged.
fn note_opened(record: &BoardRecord) {
    let Some(list) = BoardList::for_user() else {
        return;
    };
    if let Err(error) = list.note_opened(&record.folder, &record.data_dir, &record.project) {
        tracing::debug!(%error, file = %list.file().display(), "board not added to the list");
    }
}

impl ApplicationHandler for Shell {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window_id.is_some() {
            return;
        }
        let attributes = WindowAttributes::default()
            .with_title("Napkin Canvas")
            .with_surface_size(LogicalSize::new(WINDOW_SIZE.0, WINDOW_SIZE.1))
            .with_resizable(true);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => window,
            Err(error) => {
                self.fail(event_loop, AppError::Window(error.to_string()));
                return;
            }
        };
        let size = window.surface_size();
        let metal = match MetalSurface::new(window.as_ref(), size.width, size.height) {
            Ok(metal) => metal,
            Err(error) => {
                self.fail(event_loop, error.into());
                return;
            }
        };
        #[cfg(target_os = "macos")]
        activate_macos_app(window.as_ref());
        window.focus_window();
        self.window_id = Some(window.id());
        let theme = self.theme.unwrap_or_else(|| match window.theme() {
            Some(winit::window::Theme::Light) => ThemeMode::Light,
            _ => ThemeMode::Dark,
        });
        let stage = Stage {
            window,
            metal,
            modifiers: ModifiersState::empty(),
        };
        match &mut self.board {
            Some(board) => board.enter(stage, theme, true),
            None => self.home.enter(stage, theme, None),
        }
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        // The board behind the home screen goes on receiving what agents do to it.
        if let Some(board) = &mut self.board {
            board.on_wake();
        }
        self.home.on_wake();
        self.drain_qa(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.close(event_loop);
            return;
        }
        match &mut self.board {
            Some(board) if !self.at_home => {
                if matches!(&event, WindowEvent::PointerButton { .. })
                    && self
                        .ignore_presses_until
                        .is_some_and(|until| Instant::now() < until)
                {
                    return;
                }
                board.on_window_event(event);
            }
            _ => self.home.on_window_event(event),
        }
        // Opening a board can take a moment, and waits for a frame that says so (see
        // `about_to_wait`); everything else happens at once.
        if !self.at_home {
            self.follow_up();
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.drain_qa(event_loop);
        if event_loop.exiting() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.window_id.is_some()
            && let Some(path) = crate::mac_open::take_path()
        {
            self.open_from_system(&path);
        }
        if self.at_home && self.home.has_request() {
            self.home.redraw();
            self.follow_up();
        }
        let now = Instant::now();
        let next = match &mut self.board {
            Some(board) if !self.at_home => board.before_wait(now),
            _ => self.home.before_wait(now),
        };
        event_loop.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_port_is_noticed_before_a_board_is_loaded() {
        let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        assert!(!port_is_free("127.0.0.1", port));
        assert!(port_is_free("127.0.0.1", 0));
        drop(taken);
        assert!(port_is_free("127.0.0.1", port));
    }
}
