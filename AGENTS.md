# Napkin Canvas: guide for coding agents

Two kinds of agent land in this repository. Pick your case first.

- **You were asked to design something** (slides, a landing page, screens) and Napkin Canvas is the
  board you show it on: read [`skills/napkin-canvas/SKILL.md`](skills/napkin-canvas/SKILL.md) and
  the [For agents](README.md#for-agents) section of the README. You do not need the rest of this file.
- **You were asked to change Napkin Canvas itself:** this file.

## What you are working on

A native canvas for HTML artboards. Plain `.html` files in a folder are the design; the app lays
them out on one board with Blitz (layout) and Skia (paint) and repaints a file when it is saved.
One Rust workspace builds one binary, `napkin`: the macOS app, a headless server, an MCP bridge and
the file commands (`shot`, `pdf`, `inspect`, `patch`). There is no browser engine and no JavaScript
runtime anywhere in it. [ARCHITECTURE.md](ARCHITECTURE.md) has the long version.

## Commands

Rust 1.96 or newer. Put `$HOME/.cargo/bin` on `PATH` before calling `cargo`. The first build
compiles or downloads Skia and takes a few minutes.

| When | Run |
|---|---|
| While editing one crate | `cargo check -p canvas-render` and `cargo test -p canvas-render` |
| Before you say you are done | `cargo fmt --check && cargo check --workspace && cargo test --workspace` |
| Headless smoke test | `cargo run -p canvas-cli -- shot examples/demo-deck/01-cover.html -o /tmp/cover.png` (also `pdf examples/demo-deck -o /tmp/deck.pdf` and `inspect examples/demo-deck/02-overview.html`) |
| Linux, or any build without the app | `cargo build -p canvas-cli --no-default-features` |
| The Mac app bundle | `scripts/build-app.sh`, which writes `target/Napkin Canvas.app` |
| Benchmarks | `cargo run --release -p canvas-cli -- bench` (release only: debug numbers mean nothing) |

- The whole test suite is about 400 tests and takes several minutes on every core. Add `-j 6` if
  someone is using the machine.
- Two tests are timing-sensitive and can fail on a loaded machine:
  `wait_tools_send_progress_keepalives` (in `canvas-mcp`) and
  `shot_cache_hit_and_invalidation_on_css_and_patch` (in `canvas-server`). Run a failing one alone
  before treating it as real.
- CI (`.github/workflows/ci.yml`) runs `cargo fmt --all --check`, the workspace tests and the smoke
  test on macOS, and the headless build and smoke test on Linux. All three must pass.

## Where things live

| Crate | Owns | Start reading at |
|---|---|---|
| `canvas-model` | Board data, card codes (`1A`, `1B`), placement, mentions, claims, the boards list. Pure Rust | `src/lib.rs`, `src/boards.rs` |
| `canvas-html` | Parsing a file into a source map, inspect and hit-test, byte-span patches, the inline text editor | `src/source_map.rs`, `src/patch.rs` |
| `canvas-render` | Everything that is drawn: artboards, the board, the toolbar and panels, the home screen, PNG and PDF export | `src/scene.rs`, `src/hud.rs`, `src/home.rs`, `src/export.rs` |
| `canvas-watch` | The debounced file watcher, and telling the app's own writes from outside edits | `src/lib.rs` |
| `canvas-server` | The HTTP and SSE server: every operation agents call | `src/routes.rs`, `src/collab.rs`, `src/tests.rs` |
| `canvas-mcp` | The stdio MCP bridge: tool names, schemas, descriptions, the `initialize` instructions | `src/tools.rs`, `src/server.rs` |
| `canvas-app` | The macOS window: event loop, input, edit mode, home screen, saving | `src/shell.rs`, `src/app.rs`, `src/input.rs`, `src/home.rs` |
| `canvas-cli` | The `napkin` binary and its subcommands | `src/main.rs` |

Also: `examples/` (two sets that the README, the tests and CI all use), `skills/napkin-canvas/`
(the skill agents load to use the product), `recipes/` (optional starter CSS and SVG),
`packaging/macos/` (the app bundle's `Info.plist` and icon), `deploy/` (Docker, Caddy, systemd),
`docs/` (the pictures and the film in the README).

## Rules

1. **`canvas-model` stays pure.** No GUI, Skia or Blitz dependency in it, direct or transitive.
2. **Write-back is lossless.** Changing an element's text or inline style changes only those bytes.
   A patch that reformats anything else in the file is a bug; the `canvas-html` tests check for
   one-line diffs. Do not loosen them.
3. **Files on disk are the source of truth.** The app writes three things into a board's folder:
   `.canvas-data/` (board layout, cached fonts), edits the person or an agent made to an artboard,
   and a PDF someone exported. Previews and the boards list go in `~/.napkin` (`NAPKIN_HOME` moves it).
4. **Artboards are rendered, never executed.** No JavaScript runs and `http(s)` URLs are refused
   during render. Both are deliberate: do not add a script engine or a network fetch to the render path.
5. **The server is local by default.** It binds `127.0.0.1` and refuses a public address without a
   token. Keep it that way.
6. **A bug fix comes with a test** that fails without the fix.

## Adding or changing an operation

An operation such as `artboard.shot` appears in five places. Change them together.

1. `crates/canvas-server/src/routes.rs`: the name in the list of operations, the arm in the
   dispatch `match`, the handler, and the presence status it sets (editing, rendering, waiting).
2. `crates/canvas-mcp/src/tools.rs`: the tool-to-operation pair and its entry in `describe()`.
   Every field needs a description, and the tool needs the right hints (`read_only`, `destructive`,
   `idempotent`). `napkin api OP --fields` prints from this same catalog.
3. Tests: `crates/canvas-server/src/tests.rs` for behaviour, `crates/canvas-mcp/src/lib.rs` for the bridge.
4. The `initialize` instructions in `crates/canvas-mcp/src/server.rs`, if an agent should know to use it.
5. Docs: the tool tables in `README.md`, `skills/napkin-canvas/SKILL.md`, and the operation list in
   `ARCHITECTURE.md`.

Write descriptions and error messages for an agent that sees nothing else: say what the call
returns, name the field that was wrong, and say what to do next ("Inspect it again and retry").
Keep the default answer small and let a parameter ask for more.

## Trying the app without touching anyone's boards

The person at this machine may have the app open on real work. It listens on port 4318 and keeps
its boards list in `~/.napkin/boards.json`. Never test against either. Use a scratch folder, a
scratch home and another port, and stop what you started.

```bash
S=$(mktemp -d) && cp -R examples/demo-deck "$S/deck"

# Headless: a server and a few calls.
HOME=$S NAPKIN_HOME=$S/.napkin target/debug/napkin serve "$S/deck" --port 4400 &
target/debug/napkin api artboard.list '{}' --url http://127.0.0.1:4400

# The window, driven without a mouse.
HOME=$S NAPKIN_HOME=$S/.napkin NAPKIN_QA_SOCK=$S/qa.sock target/debug/napkin open "$S/deck" --port 4401 &
```

`NAPKIN_QA_SOCK` turns on a local socket for testing (`crates/canvas-app/src/qa.rs`). Each
connection takes one JSON command and answers with the state of the screen after the next frame.
The commands are `state`, `redraw`, `move`, `click`, `double_click`, `drag`, `wheel`, `click_hud`
(by control id), `element_rect`, `shortcut`, `editor_key`, `ime_commit`, and on the home screen
`open_folder`. The `state` answer includes `window_id`, so a picture of the window is
`screencapture -x -o -l <window_id> out.png`.

The interface is drawn with Skia in `canvas-render`, not with web technology, so a change to it is
verified by looking at that picture, in the dark theme and the light one. Clicks sent through the
socket are not a real mouse: say so when you report what you tested.

## Things that are easy to get wrong

- **The logo is drawn twice.** `draw_logo` in `crates/canvas-render/src/hud.rs` and
  `packaging/macos/icon.svg` are the same drawing. Change both.
- **The examples are fixtures.** `napkin patch` and the app edit files in place, so running the
  README's commands on `examples/` changes them. Work on a copy, or `git checkout examples/` after.
- **The pictures in `docs/` are real screenshots.** If you change what the app looks like, retake them.
- **Benchmark claims need a release build and the script.** The table in the README comes from
  `scripts/bench_vs_chromium.py`. If you change performance, rerun it and update the table; do not
  edit a number by hand.
- **Non-Latin text.** Labels drawn by the interface use one font; names in other scripts need the
  fallback in `canvas-render/src/fallback_text.rs`. Test a Cyrillic name when you add a label.
- **One window, one port.** Switching boards in a window keeps the port, so a connected agent's
  next call lands on the board now open. Do not assume a port means a folder.

## Commits and pull requests

- One change per pull request. The subject says what changed in plain words ("Closing waits for the
  last edit to be on disk"); the body says why and what you tested.
- Do not commit `target/`, `.canvas-data/` or exported PDFs (all ignored already).
- Security problems are reported privately: see [SECURITY.md](SECURITY.md).
