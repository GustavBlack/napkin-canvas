# Napkin Canvas: guide for coding agents

Two kinds of agent land in this repository. Pick your case first.

- **You were asked to design something** (slides, a landing page, screens) and Napkin Canvas is the
  board you show it on: read [`skills/napkin-canvas/SKILL.md`](skills/napkin-canvas/SKILL.md) and
  the [For agents](README.md#for-agents) section of the README. You do not need the rest of this file.
- **You were asked to change Napkin Canvas itself:** this file.

## What you are working on

A native canvas for HTML artboards. Plain `.html` files in a folder are the design; the app lays
them out on one board and repaints a file when it is saved. It is written in
[Blood](https://blood-lang.org), with its own HTML and CSS engine and its own drawing. One workspace
builds one binary, `napkin`: the macOS app, a headless server, an MCP bridge and the file commands
(`shot`, `pdf`, `inspect`, `patch`). There is no browser engine and no JavaScript runtime anywhere
in it. [ARCHITECTURE.md](ARCHITECTURE.md) has the long version.

## Commands

Install the Blood toolchain named in `workspace.blood` (see [CONTRIBUTING.md](CONTRIBUTING.md)) and put
`$HOME/.blood/bin` on `PATH`. Run `blood pkg fetch` once.

| When | Run |
|---|---|
| While editing one package | `blood check pkg/layout` and `scripts/test.sh layout` |
| Before you say you are done | `blood check && scripts/test.sh` |
| Build the binary | `scripts/build.sh`, which writes `target/release/napkin` |
| Headless smoke test | `target/release/napkin shot examples/demo-deck/01-cover.html -o /tmp/cover.png` (also `pdf examples/demo-deck -o /tmp/deck.pdf` and `inspect examples/demo-deck/02-overview.html`) |
| The Mac app bundle | `scripts/build-app.sh`, which writes `target/Napkin Canvas.app` |
| The files of a release | `scripts/release.sh`, which writes the zip and `SHA256SUMS` into `target/release-files` ([how to release](CONTRIBUTING.md#releases)) |
| Benchmarks | `target/release/napkin bench` |
| The engine against Chrome | `tools/pages.py` for a folder of pages, `tools/wpt.py` for Web Platform Tests (see [Tools](#tools)) |

- A whole build takes seconds, so build and look instead of guessing.
- `scripts/test.sh` sets `BLOOD_DEV_JIT=0`, because `blood test` otherwise keeps using an old copy of
  `pkg/sk/native/shared.c` after a change to it.
- Tests that compare with Chrome's pictures run on macOS only: the fonts are Apple's. Boxes recorded on Linux go into a page
  named `*-linux`, which macOS skips, unless they come out the same with a font the page brings itself.
- CI (`.github/workflows/ci.yml`) runs `blood check`, the tests, the build and the smoke test on macOS
  and on Linux. Both must pass.

## Where things live

| Package | Owns | Start reading at |
|---|---|---|
| `model` | Board data, card codes (`1A`, `1B`), placement, mentions, claims, the boards list | `types.blood`, `boards.blood` |
| `src` | Parsing a file into a source map, byte-span patches, the inline text editor | `source_map.blood`, `patch.blood` |
| `dom`, `css`, `txt`, `layout`, `vg`, `paint` | The engine: HTML, styles, text, boxes, SVG, painting | `types.blood` and `api.blood` of each |
| `breaks`, `fonts`, `fontfiles` | Where lines may break, which font a text gets, where the system keeps its fonts | `breaks/lines.blood`, `fonts/system.blood` |
| `doc` | One loaded artboard: its files and fonts, inspect, hit testing, the overflow report | `document.blood`, `inspect.blood` |
| `render` | Caches, PNG and PDF export, and everything drawn around artboards: the board, the toolbar and panels, the home screen | `scene.blood`, `hud.blood`, `home.blood`, `export.blood` |
| `pdfw` | Writing PDF from drawing calls, with embedded font subsets | `canvas.blood`, `draw.blood`, `font.blood` |
| `pdf` | Shrinking a finished PDF (`lossless`, `share`) | `optimize.blood`, `share.blood` |
| `watcher` | The debounced file watcher, and telling the app's own writes from outside edits | `lib.blood` |
| `web`, `server` | HTTP and SSE, and every operation agents call | `routes.blood`, `collab.blood` |
| `mcp` | The stdio MCP bridge: tool names, schemas, descriptions, the `initialize` instructions | `tools.blood`, `server.blood` |
| `app` | The macOS window: event loop, input, edit mode, home screen, saving | `shell.blood`, `board.blood`, `input.blood`, `home.blood` |
| `napkin` | The `napkin` binary and its subcommands | `main.blood` |
| `gfx`, `gpu` | Drawings as plain values, and playing them on the graphics card for the window. `render/gpu_tests.blood` compares the result with `ras` | `gfx/canvas.blood`, `gpu/play.blood` |
| `ras`, `shot`, `ot`, `pix` | Pixels on the CPU, a recording as a finished picture, font files and shaping, picture files | `ras/canvas.blood`, `shot/shot.blood`, `ot/face.blood`, `pix/photo.blood` |
| `sk`, `mac` | What the system is asked for, and AppKit and Metal | `sk/system.blood`, `mac/window.blood` |
| `reftest` | A program that compares pages with each other | `main.blood` |

Also: `examples/` (two sets that the README, the tests and CI all use), `skills/napkin-canvas/`
(the skill agents load to use the product), `recipes/` (optional starter CSS and SVG),
`packaging/macos/` (the app bundle's `Info.plist` and icon), `deploy/` (Docker, Caddy, systemd),
`install.sh` (what the README's one line runs: it installs the newest release),
`docs/` (the pictures and the film in the README, and the pages it links to: [BOARD.md](docs/BOARD.md) on tools, shortcuts
and editing, [CLI.md](docs/CLI.md) on commands and PDF export, [MCP.md](docs/MCP.md) on settings, tools and the HTTP API,
[BENCHMARKS.md](docs/BENCHMARKS.md), and [DIFFERENCES.md](docs/DIFFERENCES.md), what still looks different from Chrome).
The README is for people who do not know the project: keep it short and put reference material into these pages.

## Rules

1. **`model` stays pure.** No drawing, no engine and no foreign code in it, direct or transitive.
2. **Write-back is lossless.** Changing an element's text or inline style changes only those bytes.
   A patch that reformats anything else in the file is a bug; the `src` tests check for
   one-line diffs. Do not loosen them.
3. **Files on disk are the source of truth.** The app writes three things into a board's folder:
   `.canvas-data/` (board layout, cached fonts), edits the person or an agent made to an artboard,
   and a PDF someone exported. Previews and the boards list go in `~/.napkin` (`NAPKIN_HOME` moves it).
4. **Artboards are rendered, never executed.** No JavaScript runs and `http(s)` URLs are refused
   during render. Both are deliberate: do not add a script engine or a network fetch to the render path.
5. **The specifications are the design, Chrome is the judge.** Where a specification leaves room, do what Chrome does, and check it with
   `tools/chrome_ref.py`. A change to the engine must not lower what `tools/wpt.py` passes.
6. **Pages, fonts and pictures come from strangers.** No input may crash the program, hang it or take memory without a limit.
7. **The server is local by default.** It binds `127.0.0.1` and refuses a public address without a
   token. Keep it that way.
8. **A bug fix comes with a test** that fails without the fix.
9. **Comments are rare** and say why, not what. No history.

## Tools

| Tool | What it is for |
|---|---|
| `tools/wpt.py` | The reference tests of Web Platform Tests. Build `pkg/reftest` first: `blood build --release pkg/reftest -o target/release/reftest`, then `python3 -I tools/wpt.py run DIR css/css-flexbox`. All of `css`, `svg` and `html/rendering` takes about a minute. `show` writes both pictures of one test |
| `tools/pages.py` | A folder of pages against Chrome: every box, every line of text, every pixel. Uses `pkg/reftest` too |
| `tools/random_pages.py` | Random small pages against Chrome, and the smallest page that still differs |
| `tools/chrome_ref.py` | One page in Chrome: its picture and its boxes |
| `tools/parity.py` | Pages in this build, another build and Chrome, side by side |
| `tools/pdf_pages.py`, `tools/pdfcmp.swift` | PDFs against our own pictures in MuPDF and poppler, and two PDFs against each other as macOS draws them |
| `tools/window_parity.py` | Drives the window through a session, and that of another build beside it |
| `tools/quiet_window.py` | Whether test windows can stay behind the others on this Mac |
| `tools/idle.py`, `scripts/probe_zoom.py` | What the program costs while nothing happens, and slow frames while zooming |
| `scripts/stop_test.sh`, `scripts/few_threads_test.sh` | The server ends in order, and answers on a single core. CI runs both |
| `tools/example_files.py`, `tools/gen_forms.py`, `pkg/*/tools/gen_*.py` | Write the `.blood` files that hold data. The head of each such file names its tool |

Scripts that start Chrome do it through `tools/chrome_guard.py`, which ends Chrome when it takes too much memory.

## Adding or changing an operation

An operation such as `artboard.shot` appears in five places. Change them together.

1. `pkg/server/op.blood`: the name in the list of operations, the arm in the
   dispatch `match`, the handler, and the presence status it sets (editing, rendering, waiting).
2. `pkg/mcp/tools.blood`: the tool-to-operation pair and its entry in `describe()`.
   Every field needs a description, and the tool needs the right hints (`read_only`, `destructive`,
   `idempotent`). `napkin api OP --fields` prints from this same catalog.
3. Tests: `pkg/server/*_tests.blood` for behaviour, `pkg/mcp/*_tests.blood` for the bridge.
4. The `initialize` instructions in `pkg/mcp/server.blood`, if an agent should know to use it.
5. Docs: the tool tables in `docs/MCP.md`, `skills/napkin-canvas/SKILL.md`, and the operation list in
   `ARCHITECTURE.md`. The README's [For agents](README.md#for-agents) says how many tools there are.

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
HOME=$S NAPKIN_HOME=$S/.napkin target/release/napkin serve "$S/deck" --port 4400 &
target/release/napkin api artboard.list '{}' --url http://127.0.0.1:4400

# The window, driven without a mouse.
HOME=$S NAPKIN_HOME=$S/.napkin NAPKIN_QA_SOCK=$S/qa.sock target/release/napkin open "$S/deck" --port 4401 &
```

`NAPKIN_QA_SOCK` turns on a local socket for testing (`pkg/app/qa.blood`). It answers only the user
the app runs as. Each connection takes one JSON command and answers with the state of the screen after the next frame.
The commands are `state`, `redraw`, `move`, `click`, `double_click`, `drag`, `wheel`, `click_hud`
(by control id), `element_rect`, `shortcut`, `editor_key`, `ime_commit`, and on the home screen
`open_folder`. The `state` answer includes `window_id`, so a picture of the window is
`screencapture -x -o -l <window_id> out.png`.

Set `NAPKIN_QA_QUIET=1` beside it when someone is using the Mac: the window opens behind all others, takes neither the
keyboard nor the mouse and has no Dock icon; the socket works as before. `python3 -I tools/quiet_window.py` says whether
this Mac also draws a transparent window (`NAPKIN_QA_QUIET=clear`). Leave it out where the test is about focus, frame times or power.

The interface is drawn in `render`, not with web technology, so a change to it is
verified by looking at that picture, in the dark theme and the light one. Clicks sent through the
socket are not a real mouse: say so when you report what you tested.

## Things that are easy to get wrong

- **Tests must not depend on the fonts installed.** One that asks a generic family or a system font for letters beyond Latin sees other
  glyphs, or none, on the next machine. Give it a small font of its own (`pkg/txt/testdata`).
- **Files made for others to read.** `std.sys.Fs.write` makes files only their owner can read. For what a person or another program reads, use
  `std.sys.Fs.write_durable(path, bytes, .Stable)` or `write_atomic`.
- **Names of source files.** `blood build` leaves out `*_test.blood`, `*_tests.blood`, `*_spec.blood` and `tests.blood`, though `blood check` reads
  them. Only tests belong there.
- **`priv fn Type.method` is private to its file, `priv fn free_function` to its package.** Leave `priv` off a method that a sibling file calls.
- **A canvas of `ras` is freed with `shot.end_canvas`.** Dropped any other way, its pixels stay with the process on macOS.
- **The logo is drawn twice.** `draw_logo` in `pkg/render/hud.blood` and
  `packaging/macos/icon.svg` are the same drawing. Change both.
- **The examples are fixtures.** `napkin patch` and the app edit files in place, so running
  `napkin patch` on `examples/` changes them. Work on a copy, or `git checkout examples/` after.
- **The pictures in `docs/` are real screenshots.** If you change what the app looks like, retake them.
- **Benchmark claims need a release build and the script.** The tables in `docs/BENCHMARKS.md` and the shorter
  ones in the README come from `scripts/bench_vs_chromium.py`. If you change performance, rerun it and update both;
  do not edit a number by hand.
- **Non-Latin text.** Text on the board and in the interface goes through `pkg/render/text_block.blood`,
  which finds fonts for every script and orders lines that run right to left. Draw and measure new
  labels with it, and test one with a Hebrew or Chinese name.
- **One window, one port.** Switching boards in a window keeps the port, so a connected agent's
  next call lands on the board now open. Do not assume a port means a folder.

## Commits and pull requests

- One change per pull request. The subject says what changed in plain words ("Closing waits for the
  last edit to be on disk"); the body says why and what you tested.
- Code or data from another project is named in the package's `LICENSE-THIRD-PARTY` and in
  [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
- Do not commit `target/`, `.canvas-data/` or exported PDFs (all ignored already).
- Security problems are reported privately: see [SECURITY.md](SECURITY.md).
