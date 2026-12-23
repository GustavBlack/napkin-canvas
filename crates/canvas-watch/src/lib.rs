//! Debounced filesystem watcher with self-write suppression for live HTML/CSS/SVG/asset artboard
//! hot-reload.
//!
//! - [`discover_artboards`] finds `.html`/`.htm` artboards in natural deck order with titles,
//!   viewport hints and content revisions.
//! - [`WorkspaceWatcher`] keeps that list live and broadcasts [`WatchEvent`]s, mapping shared
//!   stylesheet / image / font edits back to the artboards that use them.
//! - [`SelfWriteGuard`] keeps the canvas's own writes from echoing back as external edits.

pub mod discover;
pub mod watcher;

use std::path::PathBuf;

pub use discover::{
    DEFAULT_VIEWPORT, DiscoveredArtboard, MAX_DEPTH, detect_viewport, discover_artboards,
    extract_css_assets, extract_linked_assets, natural_cmp, natural_path_cmp, sha256_hex,
};
pub use watcher::{
    DEBOUNCE_WINDOW, MAX_BATCH_DELAY, SELF_WRITE_TTL, SelfWriteGuard, WatchEvent, WorkspaceWatcher,
};

/// Errors from discovery and watching.
#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    /// Filesystem access failed for `path`.
    #[error("I/O error at {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The workspace root exists but is not a directory.
    #[error("not a directory: {0:?}")]
    NotADirectory(PathBuf),
    /// The OS watcher could not be created or attached.
    #[error("filesystem watcher error: {0}")]
    Notify(#[from] notify::Error),
    /// The debounce worker thread could not be spawned.
    #[error("failed to spawn watcher thread: {0}")]
    Thread(#[source] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tokio::sync::broadcast::{self, error::RecvError};

    // ----- helpers ------------------------------------------------------------------------

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or_default();
            let dir = std::env::temp_dir().join(format!(
                "canvas-watch-{tag}-{}-{nanos}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(&dir).unwrap())
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    /// Write-to-temp + rename, the way editors and the canvas save.
    fn atomic_write(path: &Path, content: &str) {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let name = path.file_name().unwrap().to_string_lossy();
        let tmp = path.with_file_name(format!(
            ".{name}.tmp-{}",
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&tmp, content).unwrap();
        fs::rename(&tmp, path).unwrap();
    }

    fn slide(title: &str, body: &str) -> String {
        format!(
            "<!doctype html>\n<html>\n<head>\n  <meta charset=\"utf-8\" />\n  <title>{title}</title>\n  \
             <link rel=\"stylesheet\" href=\"./tokens.css\" />\n</head>\n<body><main>{body}</main></body>\n</html>\n"
        )
    }

    async fn next_event(
        rx: &mut broadcast::Receiver<WatchEvent>,
        within: Duration,
    ) -> Option<WatchEvent> {
        match tokio::time::timeout(within, rx.recv()).await {
            Ok(Ok(event)) => Some(event),
            Ok(Err(RecvError::Lagged(n))) => panic!("receiver lagged by {n} events"),
            Ok(Err(RecvError::Closed)) | Err(_) => None,
        }
    }

    async fn expect_event(rx: &mut broadcast::Receiver<WatchEvent>, what: &str) -> WatchEvent {
        next_event(rx, Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("timed out waiting for {what}"))
    }

    async fn expect_quiet(rx: &mut broadcast::Receiver<WatchEvent>, what: &str) {
        if let Some(event) = next_event(rx, Duration::from_millis(600)).await {
            panic!("expected no event ({what}), got {event:?}");
        }
    }

    fn deck_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck")
    }

    // ----- natural sort / hashing ---------------------------------------------------------

    #[test]
    fn natural_sort_orders_numeric_runs_numerically() {
        let mut names = vec![
            "10-end.html",
            "06M.2.html",
            "02-overview.html",
            "06M.10.html",
            "06M.1.html",
            "01-cover.html",
            "2-overview.html",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            [
                "01-cover.html",
                "02-overview.html",
                "2-overview.html",
                "06M.1.html",
                "06M.2.html",
                "06M.10.html",
                "10-end.html",
            ]
        );
        assert_eq!(
            natural_cmp("img2.png", "img10.png"),
            std::cmp::Ordering::Less
        );
        assert_eq!(natural_cmp("Slide-3", "slide-20"), std::cmp::Ordering::Less);
        assert_eq!(natural_cmp("a", "a"), std::cmp::Ordering::Equal);
        // Directory contents stay grouped: `a/…` sorts by its own components.
        assert_eq!(
            natural_path_cmp("a/10.html", "a/2.html"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            natural_path_cmp("a/x.html", "a-b.html"),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn sha256_hex_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    // ----- discovery ----------------------------------------------------------------------

    #[test]
    fn discovers_demo_deck_in_natural_order_with_cyrillic_titles() {
        let deck = deck_dir();
        let boards = discover_artboards(&deck).unwrap();
        let summary: Vec<(u32, &str, &str)> = boards
            .iter()
            .map(|b| (b.order, b.rel_path.as_str(), b.title.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (1, "01-cover.html", "01 · Cover — Napkin Canvas"),
                (2, "02-overview.html", "02 · How you work with it"),
                (3, "03-agents.html", "03 · Many agents, one board"),
                (4, "04-features.html", "04 · What you can do"),
            ]
        );
        for board in &boards {
            assert!(board.path.is_absolute(), "{:?}", board.path);
            assert!(!board.path.components().any(|c| c.as_os_str() == ".."));
            // `html, body { width: 1920px; height: 1080px }` lives in the linked tokens.css.
            assert_eq!(board.viewport, [1920, 1080]);
            let bytes = fs::read(&board.path).unwrap();
            assert_eq!(board.revision, sha256_hex(&bytes));
            let html = String::from_utf8(bytes).unwrap();
            let assets = extract_linked_assets(&board.path, &html);
            assert!(
                assets.contains(&board.path.parent().unwrap().join("tokens.css")),
                "{} should link tokens.css: {assets:?}",
                board.rel_path
            );
        }
    }

    #[test]
    fn discovery_respects_depth_hidden_and_ignored_dirs() {
        let tmp = TempDir::new("discover");
        let root = tmp.path();
        for rel in [
            "10-end.html",
            "06M.2.html",
            "06M.1.html",
            "02-overview.htm",
            "01-cover.html",
            "appendix/01-a.html",
            "l1/l2/ok.html",
            "l1/l2/l3/too-deep.html",
            ".git/x.html",
            ".hidden/x.html",
            "node_modules/pkg/x.html",
            "target/doc/x.html",
            ".canvas-data/x.html",
            ".draft.html",
            "notes.txt",
            "styles.css",
        ] {
            write(&root.join(rel), "<p>x</p>");
        }
        let rel: Vec<String> = discover_artboards(root)
            .unwrap()
            .into_iter()
            .map(|b| format!("{}:{}", b.order, b.rel_path))
            .collect();
        assert_eq!(
            rel,
            [
                "1:01-cover.html",
                "2:02-overview.htm",
                "3:06M.1.html",
                "4:06M.2.html",
                "5:10-end.html",
                "6:appendix/01-a.html",
                "7:l1/l2/ok.html",
            ]
        );

        let err = discover_artboards(&root.join("missing")).unwrap_err();
        assert!(matches!(err, WatchError::Io { .. }), "{err}");
        let err = discover_artboards(&root.join("notes.txt")).unwrap_err();
        assert!(matches!(err, WatchError::NotADirectory(_)), "{err}");
    }

    #[test]
    fn titles_and_viewports_are_extracted() {
        let tmp = TempDir::new("meta");
        let root = tmp.path();
        write(
            &root.join("a.html"),
            "<html><head><TITLE>\n  Q&amp;A &#8212;\n  Итоги &laquo;2026&raquo;  </TITLE>\
             <meta content=\"1280 x 720\" name=\"Canvas-Viewport\"></head></html>",
        );
        write(
            &root.join("b.html"),
            "<html><body><h1>No title</h1></body></html>",
        );
        write(
            &root.join("c.html"),
            "<style>/* html { width: 1px } */ html, body { width: 1080px; height: 1350px !important; }\
             @media print { html { width: 10px; height: 10px; } }</style><title></title>",
        );
        write(
            &root.join("d.html"),
            "<meta name=\"viewport\" content=\"width=390, height=844, initial-scale=1\">",
        );
        write(
            &root.join("e.html"),
            "<style>html { width: 100%; height: 100%; }</style>",
        );
        let boards = discover_artboards(root).unwrap();
        let got: Vec<(&str, &str, [u32; 2])> = boards
            .iter()
            .map(|b| (b.rel_path.as_str(), b.title.as_str(), b.viewport))
            .collect();
        assert_eq!(
            got,
            [
                ("a.html", "Q&A — Итоги «2026»", [1280, 720]),
                ("b.html", "b", DEFAULT_VIEWPORT),
                ("c.html", "c", [1080, 1350]),
                ("d.html", "d", [390, 844]),
                ("e.html", "e", DEFAULT_VIEWPORT),
            ]
        );
    }

    #[test]
    fn linked_assets_cover_html_and_css_references() {
        let html_path = Path::new("/deck/slides/01.html");
        let html = r##"<!doctype html>
<html><head>
  <link rel="stylesheet" href="../tokens.css?v=3">
  <link rel="icon" href="https://cdn.example.com/favicon.ico">
  <link rel="preload" href="//cdn.example.com/font.woff2">
  <style>
    @import url("./theme.css");
    @import 'print.css' print;
    .hero { background: url(img/hero%20shot.png) no-repeat; }
    .x { background: url(data:image/png;base64,AAAA); }
  </style>
  <!-- <img src="commented-out.png"> -->
  <script>const s = "<img src='in-script.png'>";</script>
</head><body style="background-image: url('bg.svg#frag')">
  <img src="./img/logo.svg" srcset="img/logo@2x.png 2x, img/logo@3x.png 3x">
  <img src=unquoted.png alt=x>
  <svg><use href="#local-symbol"/><use xlink:href="sprite.svg#icon"/></svg>
  <a href="02.html">next</a>
  <img src="/abs/shared.png"><img src="file:///opt/brand/mark.png">
  <img src="mailto:x@y.z"><img src="./img/logo.svg">
</body></html>"##;
        let assets = extract_linked_assets(html_path, html);
        let expected: Vec<PathBuf> = [
            "/deck/tokens.css",
            "/deck/slides/theme.css",
            "/deck/slides/print.css",
            "/deck/slides/img/hero shot.png",
            "/deck/slides/bg.svg",
            "/deck/slides/img/logo.svg",
            "/deck/slides/img/logo@2x.png",
            "/deck/slides/img/logo@3x.png",
            "/deck/slides/unquoted.png",
            "/deck/slides/sprite.svg",
            "/abs/shared.png",
            "/opt/brand/mark.png",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(assets, expected);

        let css = "@import url(fonts.css);\n@font-face { src: url('../fonts/Inter.woff2') }\n\
                   /* url(ignored.png) */ .a { background: url(\"bg.png\") }";
        assert_eq!(
            extract_css_assets(Path::new("/deck/css/tokens.css"), css),
            [
                PathBuf::from("/deck/css/fonts.css"),
                PathBuf::from("/deck/fonts/Inter.woff2"),
                PathBuf::from("/deck/css/bg.png"),
            ]
        );
    }

    // ----- self-write guard ---------------------------------------------------------------

    #[test]
    fn self_write_guard_matches_exact_hash_within_ttl() {
        let tmp = TempDir::new("guard");
        let path = tmp.path().join("slide.html");
        let guard = SelfWriteGuard::default();
        assert_eq!(guard.ttl(), SELF_WRITE_TTL);
        guard.mark_self_write(&path, b"ours");
        assert!(guard.is_self_write(&path, &sha256_hex(b"ours")));
        assert!(!guard.is_self_write(&path, &sha256_hex(b"theirs")));
        assert!(!guard.is_self_write(&tmp.path().join("other.html"), &sha256_hex(b"ours")));

        // Non-canonical spellings of the same file share the mark.
        let dotted = tmp.path().join(".").join("slide.html");
        assert!(guard.is_self_write(&dotted, &sha256_hex(b"ours")));

        // Several in-flight saves are all recognised; uppercase hashes are accepted.
        guard.mark_self_write_hash(&path, &sha256_hex(b"second").to_uppercase());
        assert!(guard.is_self_write(&path, &sha256_hex(b"ours")));
        assert!(guard.is_self_write(&path, &sha256_hex(b"second")));
        let clone = guard.clone();
        clone.forget(&path);
        assert!(!guard.is_self_write(&path, &sha256_hex(b"second")));

        let short = SelfWriteGuard::with_ttl(Duration::from_millis(40));
        short.mark_self_write(&path, b"ours");
        assert!(short.is_self_write(&path, &sha256_hex(b"ours")));
        std::thread::sleep(Duration::from_millis(80));
        assert!(!short.is_self_write(&path, &sha256_hex(b"ours")));
    }

    // ----- live watcher -------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_watcher_reports_changes_and_suppresses_self_writes() {
        let tmp = TempDir::new("live");
        let root = tmp.path().join("deck");
        write(
            &root.join("tokens.css"),
            "html, body { width: 1920px; height: 1080px; }\n",
        );
        write(&root.join("01-cover.html"), &slide("Cover", "one"));
        write(&root.join("02-overview.html"), &slide("Overview", "two"));
        write(
            &root.join("03-plain.html"),
            "<title>Plain</title><p>no stylesheet</p>",
        );

        let watcher = WorkspaceWatcher::start(root.clone()).unwrap();
        let root = watcher.root().to_path_buf();
        let mut rx = watcher.subscribe();
        let titles: Vec<String> = watcher.artboards().into_iter().map(|b| b.title).collect();
        assert_eq!(titles, ["Cover", "Overview", "Plain"]);
        let cover = root.join("01-cover.html");
        let overview = root.join("02-overview.html");
        let tokens = root.join("tokens.css");
        assert_eq!(
            watcher.dependents_of(Path::new("tokens.css")),
            [cover.clone(), overview.clone()]
        );
        // Let the OS watcher settle before the first mutation.
        tokio::time::sleep(Duration::from_millis(250)).await;

        // 1. A new slide appears, numbered into the deck.
        let added = root.join("02b-extra.html");
        atomic_write(&added, &slide("Дополнительно", "extra"));
        match expect_event(&mut rx, "ArtboardAdded").await {
            WatchEvent::ArtboardAdded { artboard } => {
                assert_eq!(artboard.path, added);
                assert_eq!(artboard.rel_path, "02b-extra.html");
                assert_eq!(artboard.title, "Дополнительно");
                assert_eq!(artboard.order, 3);
            }
            other => panic!("expected ArtboardAdded, got {other:?}"),
        }
        let order: Vec<String> = watcher
            .artboards()
            .into_iter()
            .map(|b| b.rel_path)
            .collect();
        assert_eq!(
            order,
            [
                "01-cover.html",
                "02-overview.html",
                "02b-extra.html",
                "03-plain.html"
            ]
        );

        // 2. An external edit of an existing slide.
        let edited = slide("Cover v2", "one, edited");
        atomic_write(&cover, &edited);
        assert_eq!(
            expect_event(&mut rx, "ArtboardChanged").await,
            WatchEvent::ArtboardChanged {
                path: cover.clone(),
                revision: sha256_hex(edited.as_bytes()),
            }
        );
        let cover_board = watcher
            .artboards()
            .into_iter()
            .find(|b| b.path == cover)
            .unwrap();
        assert_eq!(cover_board.title, "Cover v2");

        // 3. Our own write (same hash as marked) is swallowed…
        let ours = slide("Overview", "two, patched by the canvas");
        watcher.mark_self_write(&overview, ours.as_bytes());
        atomic_write(&overview, &ours);
        expect_quiet(&mut rx, "self-write with matching hash").await;
        let overview_board = watcher
            .artboards()
            .into_iter()
            .find(|b| b.path == overview)
            .unwrap();
        assert_eq!(overview_board.revision, sha256_hex(ours.as_bytes()));

        // …but a different write inside the TTL still goes through.
        watcher.mark_self_write(&overview, b"what the canvas meant to write");
        let theirs = slide("Overview", "two, rewritten by an agent");
        atomic_write(&overview, &theirs);
        assert_eq!(
            expect_event(&mut rx, "ArtboardChanged after foreign write").await,
            WatchEvent::ArtboardChanged {
                path: overview.clone(),
                revision: sha256_hex(theirs.as_bytes()),
            }
        );

        // 4. Shared stylesheet edit maps back to the slides that link it (deck order), and its
        //    viewport hint is picked up.
        atomic_write(&tokens, "html, body { width: 1280px; height: 720px; }\n");
        assert_eq!(
            expect_event(&mut rx, "AssetChanged").await,
            WatchEvent::AssetChanged {
                path: tokens.clone(),
                affected_artboards: vec![cover.clone(), overview.clone(), added.clone()],
            }
        );
        let viewports: Vec<[u32; 2]> = watcher
            .artboards()
            .into_iter()
            .map(|b| b.viewport)
            .collect();
        assert_eq!(
            viewports,
            [[1280, 720], [1280, 720], [1280, 720], DEFAULT_VIEWPORT]
        );

        // A self-written stylesheet is swallowed too.
        let css = "html, body { width: 1280px; height: 720px; } .x { color: red; }\n";
        watcher.mark_self_write(Path::new("tokens.css"), css.as_bytes());
        atomic_write(&tokens, css);
        expect_quiet(&mut rx, "self-written stylesheet").await;

        // 5. A folder of slides moved in, then removed.
        let staging = tmp.path().join("staging");
        write(&staging.join("01-a.html"), "<title>Appendix A</title>");
        fs::rename(&staging, root.join("appendix")).unwrap();
        let appendix_slide = root.join("appendix/01-a.html");
        match expect_event(&mut rx, "ArtboardAdded for moved-in folder").await {
            WatchEvent::ArtboardAdded { artboard } => {
                assert_eq!(artboard.path, appendix_slide);
                assert_eq!(artboard.rel_path, "appendix/01-a.html");
                assert_eq!(artboard.order, 5);
            }
            other => panic!("expected ArtboardAdded, got {other:?}"),
        }
        fs::remove_dir_all(root.join("appendix")).unwrap();
        assert_eq!(
            expect_event(&mut rx, "ArtboardRemoved for deleted folder").await,
            WatchEvent::ArtboardRemoved {
                path: appendix_slide
            }
        );

        // 6. Deleting a slide.
        fs::remove_file(&added).unwrap();
        assert_eq!(
            expect_event(&mut rx, "ArtboardRemoved").await,
            WatchEvent::ArtboardRemoved { path: added }
        );
        assert_eq!(watcher.artboards().len(), 3);
        expect_quiet(&mut rx, "nothing else pending").await;
    }

    /// The OS may drop notifications (FSEvents does under load). A file saved into the folder
    /// must reach the board anyway.
    #[test]
    fn sweep_finds_what_no_notification_reported() {
        let dir = TempDir::new("sweep");
        let root = dir.path();
        let mut unwatched = crate::watcher::Unwatched::scan(root);
        assert!(unwatched.sweep().is_empty(), "an empty folder");

        let tokens = root.join("tokens.css");
        write(&tokens, "body { color: red }");
        assert!(unwatched.sweep().is_empty(), "a stylesheet nothing uses");

        let first = root.join("01-first.html");
        write(&first, &slide("First", "one"));
        match unwatched.sweep().as_slice() {
            [WatchEvent::ArtboardAdded { artboard }] => {
                assert_eq!(artboard.path, first);
                assert_eq!(artboard.order, 1);
            }
            other => panic!("expected the new artboard, got {other:?}"),
        }
        assert!(unwatched.sweep().is_empty(), "reported once");

        let edited = slide("First", "one, edited");
        write(&first, &edited);
        assert_eq!(
            unwatched.sweep(),
            [WatchEvent::ArtboardChanged {
                path: first.clone(),
                revision: sha256_hex(edited.as_bytes()),
            }]
        );

        write(&tokens, "body { color: blue }");
        assert_eq!(
            unwatched.sweep(),
            [WatchEvent::AssetChanged {
                path: tokens.clone(),
                affected_artboards: vec![first.clone()],
            }]
        );

        // Saved again with the same bytes: read once more, nothing to tell.
        write(&first, &edited);
        assert!(unwatched.sweep().is_empty());

        fs::remove_file(&first).unwrap();
        assert_eq!(
            unwatched.sweep(),
            [WatchEvent::ArtboardRemoved { path: first }]
        );
        assert!(unwatched.sweep().is_empty());
    }

    #[test]
    fn watcher_start_rejects_missing_root() {
        let tmp = TempDir::new("missing");
        let err = WorkspaceWatcher::start(tmp.path().join("nope")).unwrap_err();
        assert!(matches!(err, WatchError::Io { .. }), "{err}");
    }
}
