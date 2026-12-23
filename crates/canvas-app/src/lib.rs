//! Native macOS 120fps Metal/Skia infinite HTML design canvas (winit + trackpad gestures +
//! lossless direct HTML editing + embedded multi-agent server).
//!
//! - [`metal`]: the window's `CAMetalLayer` + Skia Ganesh surface.
//! - [`input`]: the pointer/keyboard interaction state machine ([`input::CanvasInteraction`]).
//! - [`edit_mode`]: live artboard documents, display-list cache and lossless source editing
//!   ([`edit_mode::ArtboardManager`]).
//! - [`app`]: one open board, with its embedded `canvas-server`.
//! - `boards_menu`: the menu under the board's name: where it is saved, and the other boards.
//! - `home`: the home screen, every board as a card; `previews`: the pictures on the cards.
//! - `shell`: the event loop and the window, lent to the home screen or to a board.
//!
//! Entry points: [`run_app`] (a board) and [`run_home`] (the home screen).

pub mod app;
mod boards_menu;
pub mod edit_mode;
mod home;
pub mod input;
#[cfg(target_os = "macos")]
mod mac_open;
pub mod metal;
mod previews;
pub(crate) mod qa;
mod shell;
mod text_keys;

use std::path::PathBuf;

pub use app::CanvasApp;
pub use edit_mode::ArtboardManager;

/// How the native canvas starts.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Folder of `.html` artboards to show, watch and edit.
    pub workspace_dir: PathBuf,
    /// Holds `projects/<project>/board.json`, media and exports.
    pub data_dir: PathBuf,
    /// Project mirrored onto the workspace.
    pub project: String,
    /// Address the embedded agent server listens on.
    pub host: String,
    /// Port of the embedded agent server (`0` picks a free one).
    pub port: u16,
    /// Initial light/dark chrome.
    pub theme: canvas_render::ThemeMode,
}

/// How the home screen starts, and how it opens boards.
#[derive(Debug, Clone)]
pub struct HomeConfig {
    /// Address the agent server of an open board listens on.
    pub host: String,
    /// Port of that server; a free one is picked when it is taken, or when it is `0`.
    pub port: u16,
    /// Light or dark to start with; `None` follows the system.
    pub theme: Option<canvas_render::ThemeMode>,
}

/// Everything that can stop the app or fail an edit.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The embedded server could not start (bad workspace, port in use, ...).
    #[error("canvas server: {0}")]
    Server(#[from] canvas_server::ServerError),
    /// The Tokio runtime for the embedded server could not be built.
    #[error("cannot start the server runtime: {0}")]
    Runtime(#[source] std::io::Error),
    /// The `winit` event loop failed.
    #[error("event loop: {0}")]
    EventLoop(#[from] winit::error::EventLoopError),
    /// The window could not be created.
    #[error("cannot create the window: {0}")]
    Window(String),
    /// The Metal/Skia surface could not be created.
    #[error("Metal surface: {0}")]
    Metal(#[from] crate::metal::MetalError),
    /// Loading or laying out an artboard failed.
    #[error(transparent)]
    Html(#[from] canvas_html::HtmlError),
    /// A source patch was rejected (stale element, invalid value, ...).
    #[error(transparent)]
    Patch(#[from] canvas_html::PatchError),
    /// Painting, rasterising or exporting failed.
    #[error(transparent)]
    Render(#[from] canvas_render::RenderError),
    /// A board operation failed.
    #[error(transparent)]
    Model(#[from] canvas_model::ModelError),
    /// Reading or writing a file failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The card has no loaded HTML artboard.
    #[error("card {0} has no loaded HTML artboard")]
    NoArtboard(String),
    /// The system clipboard is unavailable.
    #[error("clipboard: {0}")]
    Clipboard(String),
}

/// Opens the native canvas window for `config.workspace_dir`, with the agent server embedded
/// at `http://{host}:{port}`, and runs until the window closes. Must be called on the main
/// thread (AppKit requirement).
pub fn run_app(config: AppConfig) -> Result<(), AppError> {
    let home = HomeConfig {
        host: config.host.clone(),
        port: config.port,
        theme: Some(config.theme),
    };
    shell::run(home, Some(config))
}

/// Opens the window on the home screen: the boards on this machine's list, to open one or make
/// a new one. Runs until the window closes. Must be called on the main thread.
pub fn run_home(config: HomeConfig) -> Result<(), AppError> {
    shell::run(config, None)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use canvas_html::{StylePatch, inspect_elements};
    use canvas_model::{Board, Card, CardKind, ElementHit, Point, Rect};
    use canvas_watch::SelfWriteGuard;

    use super::*;
    use crate::edit_mode::{
        THUMBNAIL_SCALE, deck_order, parse_css_px, resolve_source_path, stepped_font_size,
    };

    const SLIDES: [&str; 4] = [
        "01-cover.html",
        "02-overview.html",
        "03-agents.html",
        "04-features.html",
    ];

    fn deck_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck")
    }

    /// A private copy of the demo deck (slides + shared `tokens.css`), removed on drop.
    struct TempDeck(PathBuf);

    impl TempDeck {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("canvas-app-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            for entry in std::fs::read_dir(deck_dir()).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
                }
            }
            Self(std::fs::canonicalize(&dir).unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDeck {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn artboard_card(id: &str, html: &Path, x: f64, y: f64, order: Option<u32>) -> Card {
        let mut card = Card::new(CardKind::Artboard, Rect::new(x, y, 480.0, 270.0));
        card.id = id.to_string();
        card.html_path = Some(html.to_string_lossy().into_owned());
        card.viewport = Some([1920, 1080]);
        card.order = order;
        card
    }

    fn deck_board(dir: &Path) -> Board {
        Board {
            cards: SLIDES
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    artboard_card(
                        &format!("slide-{}", i + 1),
                        &dir.join(name),
                        i as f64 * 520.0,
                        0.0,
                        Some(i as u32 + 1),
                    )
                })
                .collect(),
            edges: Vec::new(),
            ..Board::default()
        }
    }

    /// The first element with editable text whose class list contains `class`.
    fn element_with_class(manager: &ArtboardManager, card_id: &str, class: &str) -> ElementHit {
        inspect_elements(manager.doc(card_id).expect("doc loaded"))
            .into_iter()
            .find(|el| el.editable_text && el.classes.iter().any(|c| c == class))
            .unwrap_or_else(|| panic!("no editable .{class} in {card_id}"))
    }

    fn center(rect: Rect) -> Point {
        Point::new(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)
    }

    #[test]
    fn manager_loads_the_demo_deck_and_compiles_pictures_and_thumbnails() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();

        assert_eq!(manager.sync_board_cards(&board, &dir), 4);
        assert_eq!(manager.doc_count(), 4);
        for card in &board.cards {
            let picture = manager.pictures().get(&card.id).expect("picture compiled");
            let cull = picture.cull_rect();
            assert!((cull.width() - 1920.0).abs() < 1.0, "{cull:?}");
            assert!((cull.height() - 1080.0).abs() < 1.0, "{cull:?}");
            let thumb = manager
                .thumbnails()
                .get(&card.id)
                .expect("thumbnail cached");
            assert_eq!(thumb.width(), (1920.0 * THUMBNAIL_SCALE) as i32);
            assert_eq!(thumb.height(), (1080.0 * THUMBNAIL_SCALE) as i32);
            assert!(manager.load_error(&card.id).is_none());
        }

        // Unchanged cards are skipped on the next sync.
        assert_eq!(manager.sync_board_cards(&board, &dir), 0);

        // Cards leaving the board drop their documents and display lists.
        let mut smaller = board.clone();
        smaller.cards.truncate(2);
        assert_eq!(manager.sync_board_cards(&smaller, &dir), 0);
        assert_eq!(manager.doc_count(), 2);
        assert!(!manager.pictures().contains_key("slide-3"));
        assert!(!manager.thumbnails().contains_key("slide-4"));
    }

    #[test]
    fn manager_hit_tests_artboard_elements() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();
        manager.sync_board_cards(&board, &dir);

        let title = element_with_class(&manager, "slide-1", "hero-title");
        let hit = manager
            .hit_test("slide-1", center(title.rect))
            .expect("an element under the title");
        assert!(
            hit.selector == title.selector || hit.selector.starts_with(&title.selector),
            "{} vs {}",
            hit.selector,
            title.selector
        );
        assert!(hit.rect.w > 0.0 && hit.rect.h > 0.0);
        assert!(hit.line > 0);
        assert!(
            manager
                .hit_test("missing", Point::new(10.0, 10.0))
                .is_none()
        );
        assert_eq!(
            manager
                .find_element("slide-1", &title.selector)
                .map(|el| el.selector),
            Some(title.selector)
        );
    }

    #[test]
    fn inline_text_edit_is_surgical_and_round_trips_through_undo_redo() {
        let deck = TempDeck::new();
        let board = deck_board(&deck.0);
        let mut manager = ArtboardManager::new();
        manager.sync_board_cards(&board, &deck.0);
        let path = deck.path("01-cover.html");
        let original = std::fs::read_to_string(&path).unwrap();
        let guard = SelfWriteGuard::new();

        let title = element_with_class(&manager, "slide-1", "hero-title");
        assert!(manager.begin_inline_edit("slide-1", &title));
        assert!(manager.inline_editor().is_some());

        // Type over the title: Cyrillic plus an IME composition that is still open at commit.
        assert!(manager.edit_inline(|editor| {
            editor.select_all();
            editor.insert_text("Привет, мир");
            editor.set_preedit(Some("!".to_string()));
        }));
        assert!(manager.inline_preview_dirty());
        assert!(manager.refresh_inline_preview());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "preview never writes"
        );

        let (card_id, revision) = manager
            .commit_inline_edit(Some(&guard))
            .unwrap()
            .expect("the title changed");
        assert_eq!(card_id, "slide-1");
        assert!(manager.inline_editor().is_none());
        let edited = std::fs::read_to_string(&path).unwrap();
        assert!(edited.contains("Привет, мир!"));
        assert_eq!(canvas_html::content_revision(&edited), revision);
        assert!(guard.is_self_write(&path, &revision));
        assert_eq!(manager.doc("slide-1").unwrap().revision, revision);

        // Only the text run changed: everything before and after it is byte-identical.
        let prefix = original
            .bytes()
            .zip(edited.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = original
            .bytes()
            .rev()
            .zip(edited.bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = suffix.min(original.len().min(edited.len()) - prefix);
        let changed_old = &original.as_bytes()[prefix..original.len() - suffix];
        let changed_new = &edited.as_bytes()[prefix..edited.len() - suffix];
        assert!(!changed_old.contains(&b'<') && !changed_old.contains(&b'>'));
        assert!(!changed_new.contains(&b'<') && !changed_new.contains(&b'>'));
        assert_eq!(original.lines().count(), edited.lines().count());

        // Undo restores the exact original bytes; redo brings the edit back.
        assert!(manager.can_undo("slide-1"));
        assert!(manager.undo_html("slide-1", Some(&guard)).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.doc("slide-1").unwrap().revision,
            canvas_html::content_revision(&original)
        );
        assert!(manager.redo_html("slide-1", Some(&guard)).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        assert!(!manager.redo_html("slide-1", Some(&guard)).unwrap());

        // A grouped nudge + resize is one undo step.
        let title = manager
            .find_element("slide-1", &title.selector)
            .expect("title still there");
        manager.begin_undo_group("slide-1");
        let nudge = StylePatch {
            selector: Some(title.selector.clone()),
            nudge: Some([12.0, -4.0]),
            ..StylePatch::default()
        };
        let (_, moved) = manager
            .apply_patch("slide-1", &nudge, Some(&guard))
            .unwrap()
            .expect("nudged");
        assert_eq!(moved.selector, title.selector);
        let resize = StylePatch {
            selector: Some(title.selector.clone()),
            resize: Some([Some(900.0), None]),
            ..StylePatch::default()
        };
        let (patched_revision, _) = manager
            .apply_patch("slide-1", &resize, Some(&guard))
            .unwrap()
            .expect("resized");
        manager.end_undo_group();
        let patched = std::fs::read_to_string(&path).unwrap();
        assert!(patched.contains("translate("), "{patched}");
        assert!(patched.contains("width"), "{patched}");
        assert!(guard.is_self_write(&path, &patched_revision));
        assert!(manager.undo_html("slide-1", Some(&guard)).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);

        // Font size steps and a cancelled edit leave the file alone until committed.
        let title = manager.find_element("slide-1", &title.selector).unwrap();
        assert!(manager.begin_inline_edit("slide-1", &title));
        manager.edit_inline(|editor| editor.insert_text(" draft"));
        manager.refresh_inline_preview();
        manager.cancel_inline_edit();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        assert_eq!(
            manager.doc("slide-1").unwrap().html,
            edited,
            "cancel reverts the preview"
        );
    }

    #[test]
    fn reload_path_picks_up_external_and_stylesheet_changes() {
        let deck = TempDeck::new();
        let board = deck_board(&deck.0);
        let mut manager = ArtboardManager::new();
        manager.sync_board_cards(&board, &deck.0);

        // An agent rewrites a slide behind our back.
        let path = deck.path("02-overview.html");
        let html = std::fs::read_to_string(&path).unwrap();
        let before = manager.doc("slide-2").unwrap().revision.clone();
        std::fs::write(&path, html.replacen("</body>", "<p>agent</p></body>", 1)).unwrap();
        assert_eq!(manager.reload_path(&path, &board), 1);
        assert_ne!(manager.doc("slide-2").unwrap().revision, before);

        // The shared stylesheet changes: every slide linking it reloads.
        let tokens = deck.path("tokens.css");
        let css = std::fs::read_to_string(&tokens).unwrap();
        std::fs::write(
            &tokens,
            format!("{css}\n.slide {{ outline: 1px solid red; }}\n"),
        )
        .unwrap();
        let linked = board
            .cards
            .iter()
            .filter(|c| {
                manager
                    .doc(&c.id)
                    .is_some_and(|doc| doc.depends_on(&tokens))
            })
            .count();
        assert!(linked >= 1);
        assert_eq!(manager.reload_path(&tokens, &board), linked);

        // Our own write's echo is recognised and skipped.
        let title = element_with_class(&manager, "slide-1", "hero-title");
        let patch = StylePatch {
            selector: Some(title.selector),
            nudge: Some([1.0, 0.0]),
            ..StylePatch::default()
        };
        manager
            .apply_patch("slide-1", &patch, None)
            .unwrap()
            .unwrap();
        assert_eq!(manager.reload_path(&deck.path("01-cover.html"), &board), 0);
    }

    #[test]
    fn export_deck_pdf_orders_slides_and_writes_a_vector_pdf() {
        let dir = deck_dir();
        let mut board = deck_board(&dir);
        // Unordered slides follow ordered ones, top-to-bottom then left-to-right.
        board.cards[0].order = None;
        board.cards[0].y = 400.0;
        board.cards[1].order = None;
        board.cards[1].y = 0.0;
        board.cards[2].order = Some(2);
        board.cards[3].order = Some(1);
        assert_eq!(
            deck_order(&board),
            ["slide-4", "slide-3", "slide-2", "slide-1"]
        );

        let mut manager = ArtboardManager::new();
        manager.sync_board_cards(&board, &dir);
        let out =
            std::env::temp_dir().join(format!("canvas-app-deck-{}.pdf", uuid::Uuid::new_v4()));
        let pages = manager.export_deck_pdf(&board, &out).unwrap();
        assert_eq!(pages, 4);
        let bytes = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert!(bytes.starts_with(b"%PDF"));
        assert!(bytes.len() > 1024);

        let empty = Board::default();
        assert!(matches!(
            manager.export_deck_pdf(&empty, &out),
            Err(AppError::Render(canvas_render::RenderError::EmptyDeck))
        ));
    }

    #[test]
    fn image_cards_load_and_missing_files_are_reported() {
        let deck = TempDeck::new();
        let svg = deck.path("logo.svg");
        std::fs::write(
            &svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#,
        )
        .unwrap();
        let mut image = Card::new(CardKind::Image, Rect::new(0.0, 0.0, 200.0, 100.0));
        image.id = "img".into();
        image.image = Some("logo.svg".into());
        let mut missing = artboard_card("ghost", Path::new("nope.html"), 0.0, 0.0, None);
        missing.id = "ghost".into();
        let board = Board {
            cards: vec![image, missing],
            edges: Vec::new(),
            ..Board::default()
        };
        let mut manager = ArtboardManager::new();
        assert_eq!(manager.sync_board_cards(&board, &deck.0), 1);
        assert!(manager.card_images().contains_key("img"));
        assert!(manager.load_error("ghost").is_some());
        // A failed card is not retried on every sync.
        assert_eq!(manager.sync_board_cards(&board, &deck.0), 0);
    }

    #[test]
    fn source_paths_and_font_steps() {
        let base = deck_dir();
        let resolved = resolve_source_path("01-cover.html", &base).unwrap();
        assert!(resolved.is_absolute() && resolved.ends_with("01-cover.html"));
        assert_eq!(
            resolve_source_path(&format!("file://{}", resolved.display()), Path::new("/")),
            Some(resolved.clone())
        );
        assert!(resolve_source_path("https://example.com/a.png", &base).is_none());
        assert!(resolve_source_path("  ", &base).is_none());

        assert_eq!(parse_css_px("86px"), Some(86.0));
        assert_eq!(parse_css_px("1.5rem"), Some(24.0));
        assert_eq!(parse_css_px("auto"), None);
        assert_eq!(stepped_font_size(Some("86px"), true), "95px");
        assert_eq!(stepped_font_size(Some("86px"), false), "78px");
        assert_eq!(stepped_font_size(Some("8px"), true), "9px");
        assert_eq!(stepped_font_size(Some("6px"), false), "6px");
        assert_eq!(stepped_font_size(None, true), "18px");
    }

    #[test]
    fn cyrillic_inline_preview_and_commit_keeps_source_map_synced() {
        let deck = TempDeck::new();
        let file = deck.path("cyrillic.html");
        let initial = "<!doctype html><html><head><meta charset=\"utf-8\"></head><body>\n\
            <div id=\"a93Z\">Как меняется погода осенью</div>\n\
            <div id=\"a963\">Чай с лимоном</div>\n\
            </body></html>\n";
        std::fs::write(&file, initial).unwrap();
        let board = Board {
            cards: vec![artboard_card("1B", &file, 0.0, 0.0, Some(1))],
            edges: Vec::new(),
            ..Board::default()
        };
        let mut manager = ArtboardManager::new();
        assert_eq!(manager.sync_board_cards(&board, &deck.0), 1);

        // Shorten the first Cyrillic heading by 3 chars (6 UTF-8 bytes), trigger the live in-place
        // preview, then commit. `source_map` must re-sync even though preview revision == disk.
        let heading = manager.find_element("1B", "#a93Z").unwrap();
        assert!(heading.editable_text && heading.line > 0);
        assert!(manager.begin_inline_edit("1B", &heading));
        manager.edit_inline(|e| {
            e.backspace();
            e.backspace();
            e.backspace();
        });
        assert!(manager.refresh_inline_preview());
        assert!(manager.commit_inline_edit(None).unwrap().is_some());

        // The edited heading remains mapped and editable (not line 0 / disabled).
        let edited = manager.find_element("1B", "#a93Z").unwrap();
        assert!(
            edited.line > 0,
            "edited heading lost source line: {edited:?}"
        );
        assert!(edited.editable_text, "edited heading became uneditable");

        // Editing the second Cyrillic heading below it must not hit a mid-UTF-8 byte offset.
        let second = manager.find_element("1B", "#a963").unwrap();
        assert!(second.editable_text && second.line > 0);
        assert!(manager.begin_inline_edit("1B", &second));
        manager.edit_inline(|e| {
            e.select_all();
            e.insert_text("Кофе с молоком");
        });
        assert!(manager.refresh_inline_preview());
        assert!(manager.commit_inline_edit(None).unwrap().is_some());

        // Undo restores both edits cleanly; verify both disk HTML and reloaded displayed text.
        assert!(manager.undo_html("1B", None).unwrap());
        assert!(manager.undo_html("1B", None).unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), initial);

        // Also verify inline-editor undo/commit/reload cycle on the Cyrillic title without truncation.
        let restored = manager.find_element("1B", "#a93Z").unwrap();
        assert_eq!(restored.text.as_deref(), Some("Как меняется погода осенью"));
        assert!(manager.begin_inline_edit("1B", &restored));
        manager.edit_inline(|e| {
            e.insert_text(" в 2026");
            assert!(e.undo());
            e.insert_text("!");
        });
        assert!(manager.refresh_inline_preview());
        assert!(manager.commit_inline_edit(None).unwrap().is_some());
        let on_disk = std::fs::read_to_string(&file).unwrap();
        assert!(on_disk.contains(">Как меняется погода осенью!<"));

        let mut reloaded = ArtboardManager::new();
        assert_eq!(reloaded.sync_board_cards(&board, &deck.0), 1);
        assert_eq!(
            reloaded
                .find_element("1B", "#a93Z")
                .unwrap()
                .text
                .as_deref(),
            Some("Как меняется погода осенью!")
        );
    }
}
