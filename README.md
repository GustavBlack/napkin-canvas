# Napkin Canvas

**The canvas for people who design by directing agents. You look, point and say what to change; the agents do the drawing.**

Your agents write slides, landing pages, screens and brand boards as plain HTML files. Napkin Canvas lays every one of them out on one board, repaints each the moment its file is saved, and gives you the tools to steer the work: point at an element and tag an agent, fix a word or nudge a box yourself, scribble a note next to a slide.

https://github.com/user-attachments/assets/ee520c3b-8c3b-4321-8a9a-51d27f8f57fb

<sub>55 s, 1080p, with sound ([the file](docs/napkin-canvas.mp4)). The window in the film is one recording of the app with Claude Opus 5.6 as the agent: it joins a new board and writes the six files in [`examples/tideline`](examples/tideline) (shown at about 4× speed), then answers a note pinned to a headline (its 3.5 s wait is shown at 1.5×). The four comparisons are from [Benchmarks](#benchmarks): they are measured against Chromium, the engine Paper Desktop runs on, not against Paper itself.</sub>

**If you are an agent:** [For agents](#for-agents) is the short path to using this. To change the code, read [AGENTS.md](AGENTS.md).

## Samples

Every picture here is a plain `.html` file in this repository, drawn by Napkin Canvas itself (`napkin shot`). No JavaScript and no image files: the curves, maps and icons are inline SVG.

**[`examples/tideline`](examples/tideline)**: a set for a made-up tide forecast app. Claude Opus 5.6 designed it on the board from a one-paragraph brief.

<p>
  <img src="docs/samples/tideline-01-brand.png" width="49%" alt="Tideline brand board: wordmark half under a waterline, palette, type and icons">
  <img src="docs/samples/tideline-05-pitch.png" width="49%" alt="Tideline pitch cover: a beach from above with timed tide lines">
</p>
<p>
  <img src="docs/samples/tideline-02-landing.png" width="43%" alt="Tideline landing page: one day of tide drawn edge to edge">
  <img src="docs/samples/tideline-03-app-today.png" width="12.5%" alt="Tideline phone screen: today's tide curve and conditions">
  <img src="docs/samples/tideline-04-app-spot.png" width="12.5%" alt="Tideline phone screen: one surf spot with a depth chart">
  <img src="docs/samples/tideline-06-social.png" width="21.5%" alt="Tideline social card: a swimmer at sunrise">
</p>

The same set on the board, with the agent's cursor on the card it is checking:

![The Tideline set on the board](docs/tideline-board.png)

**[`examples/demo-deck`](examples/demo-deck)**: four slides about Napkin Canvas, sharing one `tokens.css`.

<p>
  <img src="docs/samples/deck-01-cover.png" width="49%" alt="Demo deck cover slide">
  <img src="docs/samples/deck-02-overview.png" width="49%" alt="Demo deck overview slide">
</p>
<p>
  <img src="docs/samples/deck-03-agents.png" width="49%" alt="Demo deck slide about agents sharing a board">
  <img src="docs/samples/deck-04-features.png" width="49%" alt="Demo deck features slide">
</p>

## Who it is for

You already run a coding agent (Claude Code, Codex, OpenCode, Cursor, T3 Code or any other) and you design with your eye, not your hands. You know what looks right when you see it. You do not want to draw it, and you do not want to open a browser tab per file to judge it.

A design tool such as Paper is built around a designer's hands, with agents as helpers. Napkin Canvas is the reverse: the agents are the hands and you are the eye. If you draw designs yourself, a design tool will suit you better.

It is an early release. Today the app needs an Apple Silicon Mac and a Rust toolchain to build it; there is nothing to download yet. [Limits](#limits) lists what it cannot do.

## How you work with it

1. **Ask.** Tell your agent what to make. It writes `.html` files with its normal file tools, and each file appears on the board as an artboard. Ask for five variants and you see five, side by side.
2. **Look and point.** Zoom around the whole deck. Double-click a slide, select an element, press `M` and type `@agent make this two lines`: the note is pinned to that element with its `file:line`, and the first agent to pick it up does the work. Agents can also ask what you have selected, so "make this bigger" means what you clicked.
3. **Fix the small things yourself.** Type over a heading, nudge a box, resize an image. Each change is written back to the file as a minimal diff, so the agent's next edit starts from your version.

Several agents can share one board. Each has a named cursor, and a claim on a slide tells the others to keep off it.

## Fast, because agents make a lot

Agents produce many artboards and look at their work after every change, so the canvas has to stay quick with a full board. Most agent canvases run on a browser engine (Paper Desktop is Electron, so Chromium), and every artboard is a live browser document. Napkin Canvas lays out the same HTML and CSS with [Blitz](https://github.com/DioxusLabs/blitz) (`stylo`, `taffy`, `parley`, `usvg`) and draws it with Skia on Metal. It is one 35 MB binary with no Chromium and no V8 in the process.

| On the same slides | Napkin Canvas | Chromium |
|---|---:|---:|
| Pan and zoom, 20 slides | **2.1 ms a frame** | 5.4 ms |
| Pan and zoom, 200 slides | **2.2 ms a frame** | 9.9 ms |
| Screenshot, cold start | **97 ms** | 880 ms |
| Screenshot, warm | **12 ms** | 98 ms |
| Repaint after an edit | **1.4 ms** | 17.6 ms |
| 20-slide vector PDF | **0.33 s** | 4.3 s |
| Memory, 200 slides | **344 MB** | 1,149 MB |

A frame costs the same with 200 slides on the board as with 20, and an agent that looks at its work after every change waits 12 ms, not a browser launch. [Benchmarks](#benchmarks) has the method and the full table.

## What is inside

- **Files on disk are the design.** No proprietary document, no cloud database and no design-to-code handoff. Every artboard is an `.html` file you can diff, review and ship.
- **Built for agents.** Agents edit the files with their normal tools and see the result immediately. They share one board over MCP or HTTP with live cursors, advisory claims, `@agent` mentions, headless screenshots and vector PDF export.
- **Lossless round-trip editing.** Click an element and nudge it, resize it, or type over its text, Cyrillic included. The change is written back as an exact byte-range patch, so a text tweak is a one-line git diff and the rest of the file keeps its formatting.
- **Board tools for marking up.** Notes, stickies, text, pen, marker, shapes, arrows between cards, named areas and an eraser. They are for commenting on the work, not for drawing a design by hand.
- **Fast with many artboards.** Every artboard compiles to a cached vector display list (`SkPicture`) and keeps a small thumbnail; the ones on screen get a GPU texture sized to how large they are drawn. Those textures are painted on worker threads, so the thread that draws frames only ever blits: a frame is a handful of textured quads, and sharp pixels cost memory by the screen, not by the deck.

---

## Contents

- [Who it is for](#who-it-is-for)
- [How you work with it](#how-you-work-with-it)
- [Quickstart](#quickstart)
- [The `napkin` CLI](#the-napkin-cli)
- [Using the canvas](#using-the-canvas)
- [For agents](#for-agents)
- [Multi-agent collaboration](#multi-agent-collaboration)
- [Connecting agents (MCP)](#connecting-agents-mcp)
- [HTTP API](#http-api)
- [Self-hosting and the Web UI](#self-hosting-and-the-web-ui)
- [Limits](#limits)
- [Architecture](#architecture)
- [Benchmarks](#benchmarks)
- [Development](#development)

---

## Quickstart

Requirements: macOS on Apple Silicon (the window uses Metal) and Rust **1.96+**. Every headless command (`serve`, `mcp`, `shot`, `pdf`, `inspect`, `patch`, `api`, `bench`) also runs on Linux.

```bash
# Build once (the first build fetches Skia and takes a few minutes).
cargo build --release
export PATH="$PWD/target/release:$PATH"        # or: cargo install --path crates/canvas-cli

# Open the example deck on the canvas (it embeds the agent server at http://127.0.0.1:4318).
napkin open examples/demo-deck
napkin open examples/tideline                  # a mixed set: brand board, landing page, phone screens, slide, social card

# Or start on the home screen, with every board you have opened.
napkin open

# Headless: screenshot one slide, or crop to one element at 2x.
napkin shot examples/demo-deck/01-cover.html -o /tmp/cover.png
napkin shot examples/demo-deck/01-cover.html --selector .hero-title --scale 2 -o /tmp/title.png

# Export the whole deck, in natural file order, as one vector PDF with selectable text.
napkin pdf examples/demo-deck -o /tmp/demo-deck.pdf

# See what the renderer laid out: boxes, selectors, computed styles, text, file:line, byte spans.
napkin inspect examples/demo-deck/02-overview.html --selector .step-card
napkin inspect examples/demo-deck/02-overview.html --x 960 --y 540      # what sits at this point?

# Edit one element surgically: a minimal diff, everything else byte-identical.
napkin patch examples/demo-deck/01-cover.html --selector .hero-title --text "Design with your eye" --dry-run
napkin patch examples/demo-deck/01-cover.html --selector .hero-title --style color=#ff5a1f --nudge 0,-12
```

`napkin patch` prints the exact lines it touched:

```
would patch 01-cover.html:116  bytes 2789..2841 -> 2789..2809
-  116 |         <h1 class="hero-title">The canvas for people who design by directing agents</h1>
+  116 |         <h1 class="hero-title">Design with your eye</h1>

patched 01-cover.html:116  bytes 2788..2788 -> 2788..2846
-  116 |         <h1 class="hero-title">The canvas for people who design by directing agents</h1>
+  116 |         <h1 class="hero-title" style="color: #ff5a1f; transform: translate(0px, -12px);">The canvas for people who design by directing agents</h1>
revision 5f0ca581f713 -> 925ecf4ac472
```

(The commands above edit the example deck in place; run them on a copy, or use `git checkout examples/` afterwards.)

### The examples

- [`examples/demo-deck`](examples/demo-deck): four 1920×1080 slides about Napkin Canvas itself, sharing one `tokens.css`.
- [`examples/tideline`](examples/tideline): a set for a made-up tide forecast app, in four sizes: brand board, landing page, two phone screens, pitch cover and social card.

Both are pictured under [Samples](#samples).

### The Mac app

`scripts/build-app.sh` builds `Napkin Canvas.app`, so you can start from the Dock and not from a terminal:

```bash
scripts/build-app.sh                                   # a release build, then target/Napkin Canvas.app
cp -R "target/Napkin Canvas.app" /Applications/        # if you want to keep it there
open "/Applications/Napkin Canvas.app"
```

![The home screen: every board as a card with a picture of its artboards](docs/home-screen.png)

It opens on the home screen: your boards as cards, and on the first run an example deck and a **Copy** button for the message that connects an agent: paste it into any agent's chat and it adds the canvas to its own settings. Drop a folder on its Dock icon, or use **Open With** in Finder, to open that folder as a board.

The app is the same `napkin` binary with an icon. It is signed for the Mac it was built on and not notarized, so it is not something to send to other people: macOS will refuse to open a downloaded copy.

### Writing artboards

An artboard is a normal HTML file laid out at a fixed viewport: a 1920×1080 slide by default. Declare another size with `<meta name="canvas-viewport" content="1080x1350">`, or with a fixed `width`/`height` on the root element in CSS. Link shared stylesheets, fonts and images by relative path (`./tokens.css`, `./assets/logo.svg`). Editing a shared stylesheet reloads every artboard that uses it.

Artboards are rendered, never executed: **no JavaScript runs**. Build with HTML, modern CSS (flexbox, grid, custom properties, `@font-face`, gradients, shadows) and inline SVG.

---

## The `napkin` CLI

One binary covers everything. `napkin <command> --help` lists every flag.

| Command | What it does |
|---|---|
| `napkin open [DIR]` | Opens a folder of artboards in the native app and embeds the collaboration server. Without `DIR` it opens the home screen, which lists your boards (`napkin open .` opens the current folder). `DIR` can also be the name of a board on `napkin boards`. Flags: `--project`, `--host`, `--port` (default `4318`), `--data-dir` (default `<DIR>/.canvas-data`), `--light` / `--dark`. |
| `napkin serve [DIR]` | Runs the headless collaboration server (HTTP + SSE), watching `DIR` if given, and prints the URL and MCP setup lines. Takes the same `--project`, `--host`, `--port` and `--data-dir`. |
| `napkin boards` | Lists the boards you have opened, the most recent first, with the folder each one is saved in. `--scan [DIR]` finds boards already on disk (your home folder by default), `--forget FOLDER` and `--prune` take boards off the list without touching their folders, `--json`. |
| `napkin mcp` | Stdio MCP bridge to a running server. `--url` (env `NAPKIN_URL`), `--agent` (env `NAPKIN_AGENT`). Stdout carries only JSON-RPC; logs go to stderr. |
| `napkin shot FILE` | Renders a PNG headlessly. `-o`, `--width`, `--height`, `--scale 0.1–4`, `--selector` (crop to an element), `--json`. |
| `napkin pdf INPUTS... -o OUT` | Exports `.html` files and folders as one multi-page vector PDF (preserving selectable text, embedded fonts, vectors, clickable `http(s)`/`mailto`/`tel` links, and Quartz-safe soft shadows). Folders expand in natural order (`2` before `10`) at each artboard's declared viewport. Flags: `--width`, `--height`, `--compression original\|lossless\|share`, `--json`. |
| `napkin inspect FILE` | Prints JSON for every element: tag, selector, box, computed styles, text, 1-based line and byte spans. Filter with `--selector`, hit-test with `--x --y`; `--limit` defaults to 100. |
| `napkin patch FILE --selector CSS` | Edits one element in place with `--text`, `--style K=V` (repeatable; `K=` removes it), `--nudge DX,DY`, `--resize W,H` (`640,` or `,360` for one axis), `--hide`, `--show` or `--delete`. Add `--dry-run` to preview, `--json` for machine output. |
| `napkin api OP [JSON]` | Calls `POST {url}/api/{op}?project=…` with the `X-Canvas-Agent` header and pretty-prints the response. Exits non-zero on an API error. The body can be inline JSON, `-` (stdin) or `@file.json`. MCP tool names like `board_get` work too. |
| `napkin bench` | The built-in engine benchmark (see [Benchmarks](#benchmarks)). |

`shot`, `pdf`, `inspect` and `patch` work on files directly and need no server. Errors print `error: …` to stderr and exit with code 1; usage errors exit with 2.

### PDF Compression Modes

All PDF export entry points share the same vector exporter (`napkin pdf --compression MODE`, `POST /api/export.pdf` `compression`, `GET /export/{project}/{file}.pdf?compression=MODE[&cardIds=...]`, MCP `export_pdf`, the Web UI **PDF** dialog, and the native app **PDF** popover / `Cmd+E`). Every mode preserves selectable text (including Cyrillic), embedded fonts, vectors, page order/geometry, clickable `http(s)`/`mailto`/`tel` links, bookmarks when present, and the macOS Quartz `/SMask` soft-shadow fix:

| Mode | Behavior |
|---|---|
| `original` *(default)* | Current full-quality export with no extra lossy encoding or downsampling. |
| `lossless` | Preserves image data and resolution (never repacks JPEG coefficients to progressive). Re-deflates eligible non-JPEG streams with maximum zlib compression, compacts dictionary whitespace, iteratively deduplicates equivalent resources, drops unreferenced objects, and renumbers objects densely. Renders pixel-identically to `original` on macOS Quartz. |
| `share` | Opt-in photographic optimization. Downscales oversized opaque RGB photos with Lanczos3 to fit `2880×1620` (75% of 4K, orientation-aware, never upscaling) and encodes them once as optimized baseline JPEG quality 86 (4:2:0). Skips small/already-efficient assets, QR codes, line art, masks, and transparency, keeps smaller originals, and applies lossless compaction. |

Four things are done to every exported PDF, in every mode:

- **Fonts are embedded as subsets.** Only the glyphs the deck uses go into the file. (One full-width space used to pull in a whole 55 MB CJK fallback font.)
- **Decks with many large photos export as valid files.** Past 2 GB, Skia's object positions wrap around and the cross-reference table it writes is wrong. Viewers rebuild it silently, but the exporter's own passes could not read the file, so `share` on a photo-heavy deck (which stores every photo losslessly before shrinking it) returned that multi-gigabyte intermediate file untouched. The table is now put right first: a 58-page deck of 5120×2880 renders went from 2.3 GB to 150 MB in `share`, against 212 MB in `lossless`.
- **Gradients and images under `opacity`, a mask, a filter or a blend mode look the same in every viewer.** Skia draws such a layer as a form with its own coordinates, and Preview, Quick Look and Safari place the patterns inside it relative to the page instead, so a photo under a mask came out upside down at twice the size. The exporter rewrites those forms to use the page's coordinates, which every viewer reads the same way. A gradient with transparent stops inside such a layer gets the same treatment, plus a soft mask that fits the page, because those viewers cut a mask off at the page's size in points.
- **Copied text keeps its punctuation.** A font may swap in another glyph by context, the way Inter and San Francisco use a raised colon and hyphen between digits, and such a glyph is not in the font's character map; `10-20` used to copy out of the PDF as `10 20`. The exporter works out what those glyphs stand for from the font's substitution tables. Fonts that do this with Apple's `morx` tables instead of OpenType `GSUB` (Zapfino, Hoefler Text) are not covered.

---

## Using the canvas

`napkin open DIR` lays the folder's artboards out as cards in deck order and watches the folder. Saving a file from any editor or agent repaints its artboard.

### Where your boards are

A board is saved where its artboards are: the folder you opened holds the `.html` files, and a hidden `.canvas-data` folder inside it holds the board itself (where each card sits, notes, drawings, images). Moving or copying the folder moves the whole board.

Napkin remembers every folder you open, so you do not have to:

- **On the home screen**, which is what the app and `napkin open` start with, every board is a card with a picture of its first artboards, its folder, and when you last opened it. Click one or press `Enter` to open it, move with the arrow keys, type to filter by name. **New board…** makes a folder in `~/Napkin` (or where you choose) and opens it; **Open folder…** opens one you already have. The `⋯` on a card has **Open in a new window** (also `Cmd`+click), **Show in Finder**, **Copy path** and **Remove from the list**, which never deletes files. A board whose folder has been moved or deleted stays on the list, marked as gone, until you remove it.
- **On a board**, `Cmd+O` goes back to the home screen. The board and its agent server stay open behind it until you open another board; `Esc` returns to it. Or click the board's name at the top left: the menu has **All boards**, the folder this board is saved in, and your other boards. Clicking one there opens it in a window of its own.
- **In a terminal**, `napkin boards` prints the same list, and `napkin open NAME` opens a board by its folder's name from anywhere.

```text
$ napkin boards
2 boards, most recently opened first

  pitch-deck   12 artboards · opened 2 hours ago
  ~/Documents/acme/pitch-deck

  roadmap      4 artboards · opened yesterday
  ~/work/roadmap
```

Boards made before the list existed are found with `napkin boards --scan`. The list is one small file, `~/.napkin/boards.json` (`NAPKIN_HOME` moves it), and it only points at folders: taking a board off it never deletes anything. The pictures on the home screen are kept next to it, in `~/.napkin/previews`.

Boards opened one after another in the same window share its port, so a connected agent works on whichever board is open. Another window runs its own agent server on a free port (the first one keeps `4318`). The menu under the board's name shows the address, for pointing an agent at that board.

### Navigation

| Input | Action |
|---|---|
| Two-finger drag (trackpad), or hold `Space` and drag | Pan |
| Pinch, or `Cmd` + scroll | Zoom around the cursor |
| `Shift+1` · `Shift+2` · `Shift+0` | Fit everything · fit the selection · zoom to 100% |
| `Cmd+=` / `Cmd+-` / `Cmd+0` | Zoom in / zoom out / reset zoom |

### Board tools

| Key | Tool | Key | Tool |
|---|---|---|---|
| `V` | Select | `I` | Idea (sticky) |
| `H` | Hand | `C` | Connect (arrow between cards) |
| `A` | Area (named region) | `P` | Pen |
| `N` | Note | `S` | Shape |
| `M` | Marker (outside Edit mode) | `Delete` | Delete the selection |
| `T` | Text | `E` | Eraser |

A new note or sticky is ready to type into; double-click one to edit it later. `Enter` starts a new line, and `Esc`, `Cmd+Enter` or a click elsewhere keeps the text (`Shift+Esc` drops it). Text puts bare text on the board where you click, edited the same way; drag a corner to make it bigger or smaller. Pen, Marker, Shape and Text show their choices above the tool bar: five colours, and for Shape the figure (rectangle, ellipse, triangle, diamond, star, line, arrow). Select a drawing, shape or text and the same strip recolours it. The Eraser rubs out drawings, shapes, text, notes and stickies it passes over, never artboards or images; a stroke or an outline has to be touched itself, so rubbing inside an empty frame leaves the frame. Drawings and text laid over a slide are picked before the slide.

Agents read what you put on the board as data: `board_get` returns every note, text, shape and stroke with its position, colour and points. `artboard_shot` renders the slide's HTML file alone, so a mark drawn over a slide is not in the agent's screenshot. To direct an agent at one element, pin a note to it with `M` in Edit mode.

### When a save fails

A change that cannot be written to disk is never dropped quietly.

- **Web UI.** A card you moved stays where you put it, gets a dashed outline, and a banner says how many changes are not saved, with the file that failed and why. The status pill reads "not saved" instead of "live". The positions are kept in the browser, so they survive a reload and an update from another client; **Retry** saves them, **Copy layout** puts them on the clipboard as JSON, **Discard** goes back to the saved board. If the board itself cannot be loaded, the last board that loaded stays on screen. An artboard that cannot be rendered says so on its card, with the reason and a Retry.
- **Native app.** The status pill shows "Not saved, retrying" with the reason until the save goes through; the app keeps trying every few seconds, and tries unreadable files again when the window comes back to the front.
- **Snapshots.** A save that removes three or more cards at once, or the last card, first keeps the board it replaces in `.canvas-data/projects/<project>/backups/` (the newest 20 are kept). To put a board back, pass the `cards` and `edges` from a snapshot to `board_restore`.

`Cmd+Z` / `Cmd+Shift+Z` undo and redo. `Cmd+A` selects every card. `Cmd+E` exports the deck as a PDF. `Cmd+Shift+L` toggles light and dark. Shortcuts also work on a Russian (ЙЦУКЕН) keyboard layout.

### Artboard Edit mode

Double-click an artboard, or select it and press `Enter`, to work inside it like a browser inspector whose edits land in the source file:

| Input | Action |
|---|---|
| Hover | Outlines the element under the cursor, with its tag and size |
| Click | Selects the element: blue frame, 8 resize handles, spacing guides and a mini-inspector |
| Drag the element | Moves it, written as `transform: translate(…)` in its inline style |
| Drag a handle | Resizes it (`width` / `height`) |
| `←` `↑` `→` `↓` | Nudge 1 px, or 10 px with `Shift` |
| Double-click text, or `Enter` | Inline text editing with grapheme-safe Latin and Cyrillic input, IME composition, selection and clipboard |
| `Cmd+Enter` or `Esc` · `Shift+Esc` | Commit the text edit · discard it |
| `Cmd+B` / `Cmd+I` | Toggle bold or italic on the selected element |
| `Cmd+Shift+H` · `Delete` | Hide · remove the selected element |
| `Cmd+Shift+C` | Copy the element's reference as `file:line`, ready to paste into an agent chat |
| `M` | Drop an `@agent` note pinned to the selected element, open for typing. Agents get it when you click away, and the first to pick it up holds it |
| `Esc` | Step out one level: text edit, then element, then Edit mode |

Every edit is a surgical byte-range patch on the `.html` file: the text run, the `style` attribute or the element itself. Untouched markup, attribute order, entities and indentation stay byte-identical. Undo restores the exact original bytes.

---

## For agents

This section is written for the agent, not the person. If you are an agent and someone asked you to make slides, pages or screens with Napkin Canvas, this is all you need to start.

**The idea.** You do not draw on the board through an API. You write ordinary `.html` files into the board's folder with your own file tools, and each file shows up as an artboard well under a second after you save it. The canvas is where you look at what you made and where the person tells you what to change.

**Find the board.** `napkin boards` lists the boards on this machine and their folders. The person's app serves the open board at `http://127.0.0.1:4318` unless they tell you another port. If nothing is running, start one yourself: `napkin serve DIR` (no window) or `napkin open DIR`.

**The loop.** Every step works through MCP (`artboard_shot`) or the shell (`napkin shot`). Use whichever you have.

| Step | MCP tool | Shell |
|---|---|---|
| 1. Say who you are | `agent_join` | `napkin api agent.join '{}' --agent NAME` |
| 2. Write or edit a file | your own file tools | your own file tools |
| 3. Check the layout | `artboard_inspect` | `napkin inspect FILE --selector .title` |
| 4. Look at it | `artboard_shot` | `napkin shot FILE -o /tmp/shot.png` |
| 5. Wait to be told what to change | `mention_wait` | `napkin api mention.wait '{"seconds": 100}' --agent NAME` |
| 6. Change one element | `artboard_patch`, then `mention_reply` | `napkin patch FILE --selector .title --text "…"` |

Do step 4 after every visual change, before you say you are done. Step 3 returns `overflows` (content that spills or is clipped) and `netFailures` (files that did not load): both should be empty.

**An artboard file.** A normal HTML document, laid out at 1920×1080 unless it says otherwise:

```html
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="canvas-viewport" content="1440x900">
  <link rel="stylesheet" href="./tokens.css">
</head>
<body>
  <main class="artboard">…</main>
</body>
</html>
```

**What trips agents up.**

- **Name a card by its code or its file.** Tools take `cardId`: the code on the card's face (`1A`, `1B`), the artboard's file name (`02-landing.html`), or its id. A name that matches nothing comes back with the list of cards that are there. `agent_claim` and `agent_release` take the same names but call the field `targetId`.
- **Long answers are cut, and say so.** `artboard_inspect` on a whole artboard returns the first 40 elements without their computed styles (ask with a `selector`, or `styles: true`, to get them), and `fonts_list` the first 60 families (the board's own first). When an answer is cut it has `truncated: true`, the `total`, and a `hint`. Pass `selector`, `query` or `limit` to get what you need, or `artboard_tree` for the outline of a page. `artboard_shot` with `scale: 0.5` is enough for a first look at a whole slide.
- **No JavaScript runs.** A chart has to be inline SVG or an image you generate first.
- **Nothing is fetched from the web during render.** A Google Fonts `<link>` or a remote image shows up in `netFailures` and does not draw. Use `font_install` for fonts and save images next to the file.
- **It is not Chrome.** Flexbox, grid, custom properties, gradients, shadows, masks, filters and 2D transforms work. 3D transforms, `position: sticky`, subgrid, CSS counters and CSS rules that style SVG content do not. Look at the screenshot and do not assume.
- **One file per save, then look.** Write an artboard, check that its card is there, look at it, then start the next. If a card is not there a few seconds after the save, do not save again: read `board_get` and report what you see.
- **Use one name.** Pass the same `agent` name on every call. It labels your cursor and your claims, and it is how the person tags you (`@Codex`, `@Opencode`). Over MCP you get a name without asking: the bridge takes it from your client. `@agent` means any agent: the first to pick the note up holds it.
- **Claim before you edit a shared board, release after.** A claim held by someone else fails and names the holder. Never edit a file another agent has claimed.
- **A stale revision means someone else edited the file.** `artboard_patch` refuses and says so. Inspect again, then retry.
- **MCP is optional.** The 36 tool definitions take roughly 16,000 tokens of context. If that is too much, drop the MCP server and use `napkin api`, `napkin shot`, `napkin inspect` and `napkin patch`: nothing is available only through MCP. `napkin api OP --fields` prints what an operation takes.

**Load the skill.** [`skills/napkin-canvas/SKILL.md`](skills/napkin-canvas/SKILL.md) is the longer version of this section: every tool, what renders and what does not, and the PDF options. Copy the folder to where your agent keeps skills (`cp -R skills/napkin-canvas ~/.claude/skills/` for Claude Code), or read the file: it is one page and assumes no particular agent.

**Working on this repository** and not with it? Read [AGENTS.md](AGENTS.md).

---

## Multi-agent collaboration

Several agents (Claude Code, Codex, OpenCode, Cursor, T3 Code, or your own scripts) can work on one local canvas together with the person driving it. The model is **file-first**: agents do the real work by editing files with their usual tools, and use the canvas to see, coordinate and get tagged.

### 1. Edit files directly (no MCP call needed)

The canvas watches the workspace. When an agent writes `03-agents.html` or `tokens.css`, the watcher debounces the change and the affected artboards re-parse, re-layout and re-record their display lists in the background. Every connected agent receives an `artboard_reloaded` event. The canvas's own writes are recognised and not echoed back as external edits. Run `napkin bench` to see the edit-to-picture latency on your machine.

### 2. See the result: headless screenshots in milliseconds

`artboard_shot` (or `napkin shot`) renders the artboard natively, with no browser to launch: about 20 ms for a full 1920×1080 slide including PNG encoding, and less for an element crop or a 0.5× preview. Agents should look after every visual change before saying they are done. `selection_get` with `shot: true` returns a PNG of whatever the person has selected.

### 3. Coordinate

| Tool | Purpose |
|---|---|
| `agent_join` | Announce yourself with a note. Your named, colored cursor and avatar appear on the canvas. |
| `agents_list` | See who is here, what they are on, and every active claim. |
| `selection_get` | What the person has selected right now: cards, the active artboard, the selected element with `file:line`. "This", "here" and "that heading" usually mean the selection. |
| `agent_claim` / `agent_release` | Advisory lease on a card, artboard or area (default 300 s; renew by claiming again). The person sees a lock chip with your name. A claim held by someone else fails with the holder. |
| `agent_cursor` | Show where you are working and what you are doing (`inspecting`, `editing`, `rendering`, …). |
| `agent_broadcast` | One-line status to every agent and the person's activity feed: "1A hero done, taking 1B". |
| `events_wait` | Long-poll the live stream (`artboard_reloaded`, `selection`, `presence`, `broadcast`, `board`). Pass `since` from the previous `next`. |
| `mentions` · `mention_wait` | Notes that tag `@agent` (any agent; the first to pick it up holds it, never two) or `@YourName`. `mention_wait` returns as soon as you are tagged. A tag with nothing written beside it is not handed out: that is a note the person has pinned and is still typing. |
| `mention_reply` · `mention_done` | Answer a tag with a reply note, or mark it done when the change itself is the answer. |

### A typical session

```text
Person   opens the deck: napkin open ./deck
Claude   agent_join {note: "restyling the cover"}           -> cursor "Claude" appears
Codex    agent_join {note: "copy pass on 02-04"}            -> cursor "Codex" appears
Claude   agent_claim {targetId: "1A"}                       -> lock chip "Claude" on the cover
Codex    agent_claim {targetId: "1A"}                       -> 409: held by Claude, picks 1B instead
Claude   edits 01-cover.html with its own file tools        -> the cover repaints live
Claude   artboard_shot {cardId: "1A"}                       -> looks at the PNG, fixes spacing
Claude   agent_broadcast {text: "1A done"} + agent_release  -> lock chip disappears
Person   selects the cover title, presses M, types "@agent make this two lines"
Codex    mention_wait                                       -> receives the tag, pinned to h1.hero-title (01-cover.html:116)
Codex    artboard_patch {cardId: "1A", selector: ".hero-title", text: "…"}  -> a one-line diff
Codex    mention_done {cardId: "…"}
```

Ground rules for agents (also sent to every MCP client in the server's `initialize` instructions): pick a unique `agent` name and pass it on every call; claim before you edit and release when done; never edit a file another agent has claimed; if `artboard_patch` reports a changed revision, inspect again before retrying.

---

## Connecting agents (MCP)

Start a server first: either the app (`napkin open DIR`) or the headless `napkin serve DIR`. Then add one local (stdio) MCP server to your agent. Its command is the same for every agent:

```bash
napkin mcp
```

**Any agent.** The shortest way is to let the agent do it. On the app's home screen, **Copy for any agent** copies a message with that command; paste it into the agent's chat and it adds the server to its own settings. Or say it yourself: "add a local MCP server named napkin with the command `napkin mcp`". Nothing here is specific to one agent, and an agent that cannot use MCP at all can run the same operations as shell commands ([HTTP API](#http-api)).

The agent's name on the board comes from its MCP client (`claude-code` becomes `Claude`, `opencode` becomes `Opencode`). Pass `--agent NAME` to choose it yourself, which you need when two sessions of the same agent share a board.

If you would rather write the setting by hand:

**Claude Code**

```bash
claude mcp add napkin -- napkin mcp --agent Claude
```

or commit a project `.mcp.json`:

```json
{
  "mcpServers": {
    "napkin": {
      "command": "napkin",
      "args": ["mcp", "--agent", "Claude"],
      "env": { "NAPKIN_URL": "http://127.0.0.1:4318" }
    }
  }
}
```

**Codex**

```bash
codex mcp add napkin -- napkin mcp --agent Codex
```

or in `~/.codex/config.toml`:

```toml
[mcp_servers.napkin]
command = "napkin"
args = ["mcp", "--agent", "Codex"]
env = { NAPKIN_URL = "http://127.0.0.1:4318" }
```

**OpenCode**, in `opencode.json`:

```json
{
  "mcp": {
    "napkin": { "type": "local", "command": ["napkin", "mcp"] }
  }
}
```

**Cursor, T3 Code and any other stdio MCP client**

```json
{
  "command": "napkin",
  "args": ["mcp", "--agent", "Cursor"],
  "env": { "NAPKIN_URL": "http://127.0.0.1:4318", "NAPKIN_PROJECT": "default" }
}
```

Use an absolute path to the binary if `napkin` is not on the client's `PATH`. Agent names are 1–24 characters from `A–Z a–z 0–9 _ . -` and start with a letter or digit. `NAPKIN_PROJECT` sets the default board. `mention_wait` and `events_wait` send progress keepalives while they block, so clients with a 60-second tool timeout stay connected.

The bridge exposes every operation as a snake_case tool:

| Group | Tools |
|---|---|
| Board | `board_get`, `card_add`, `card_update`, `card_delete`, `connect`, `disconnect`, `board_restore`, `show`, `draw` |
| Artboards | `artboard_list`, `artboard_open`, `artboard_create`, `artboard_duplicate`, `artboard_inspect`, `artboard_tree`, `artboard_patch`, `artboard_shot`, `export_pdf` |
| Fonts | `fonts_list`, `font_install` |
| Projects and files | `projects_list`, `project_create`, `file_read`, `file_write` |
| Collaboration | `selection_get`, `agents_list`, `agent_join`, `agent_cursor`, `agent_claim`, `agent_release`, `agent_broadcast`, `mentions`, `mention_reply`, `mention_done`, `mention_wait`, `events_wait` |

---

## HTTP API

The same operations are plain HTTP on the local server, which is handy for scripts and for agents without MCP:

```bash
napkin api board.get
napkin api artboard.inspect '{"cardId": "1A", "selector": ".hero-title"}' --agent Claude
napkin api agent.claim '{"targetId": "1B", "note": "copy pass"}' --agent Codex
napkin api events.wait '{"seconds": 30}'
echo '{"text": "1A done"}' | napkin api agent.broadcast - --agent Claude
napkin api agent.cursor --fields        # what an operation's JSON body takes

# Without the CLI:
curl -s -X POST 'http://127.0.0.1:4318/api/board.get?project=default' \
     -H 'Content-Type: application/json' -H 'X-Canvas-Agent: Claude' -d '{}'
```

- `POST /api/{op}?project=NAME` with a JSON body. Errors come back as `{"error": "..."}` with a meaningful status: 400, 403, 404, or 409 for a claim conflict or stale revision (with details such as `holder`).
- A file or folder the server cannot read or write is a 500 whose body names it: `{"error": "...", "path": "..."}`. When the operating system refused access (macOS withdrawing a folder permission, for example) the body also has `"code": "permission_denied"` and a `hint` on how to give access back.
- `card.delete` with a `kind` and no `id`/`ids` would remove every card of that kind, so it has to be asked for with `"all": true`.
- `GET /api/events?project=NAME` is a Server-Sent Events stream of board events.
- `GET /health` reports liveness, and `GET /media/{project}/{file}` serves board media.

The server binds to `127.0.0.1` by default and rejects cross-origin browser requests. Treat `--host 0.0.0.0` as exposing your files to the network.

---

## Self-hosting and the Web UI

The same binary runs headless on a Linux VM, with CPU Skia and no display server. It serves a Web UI at `/` that works on a Mac, a Windows PC, an iPad or a phone, and renders artboards on the server with the engine the native app uses. Remote agents connect with `NAPKIN_URL` and `NAPKIN_TOKEN` and read and write artboards over HTTPS, with no SSH and no shared filesystem.

```bash
cp deploy/.env.example deploy/.env      # set NAPKIN_TOKEN to the output of: openssl rand -hex 32
docker compose up -d --build
```

[deploy/README.md](deploy/README.md) covers Tailscale Serve, Caddy with automatic HTTPS, and a bare systemd unit.

---

## Limits

- **No JavaScript.** Artboards are rendered, never executed. Charts and anything else a script would draw have to be inline SVG or an image.
- **It is not a browser.** Layout and paint come from [Blitz](https://blitz.is/status/css), which is still in beta. Flexbox, grid, custom properties, gradients, shadows, masks, filters and 2D transforms work. 3D transforms, `position: sticky`, subgrid, CSS counters and CSS styling of SVG do not yet. If a design has to match Chrome pixel for pixel, check it in Chrome.
- **The native app is macOS on Apple Silicon only.** Linux and Windows get the headless commands and the Web UI.
- **No installer yet.** You build it from source with Rust, and it assumes you already run a coding agent.
- **Version 0.1.** The HTTP API, the MCP tool names and `board.json` can still change.

---

## Architecture

| Crate | Responsibility |
|---|---|
| [`canvas-model`](crates/canvas-model) | Pure-Rust board model with no GUI dependencies: cards, edges, areas, element pins, presence, claims, mentions. Atomic `board.json` store, auto-placement, card codes (`1A`, `1B`), camera math, lane-routed wires, undo history. |
| [`canvas-html`](crates/canvas-html) | Lossless source-mapped HTML. `SourceMap` maps every element, text run and `style` attribute to exact UTF-8 byte spans and lines. `ArtboardDoc` wraps a Blitz document with a synchronous `file://` loader. Also native hit-testing and inspection, surgical patch mutators with atomic writes, and the inline text editor. |
| [`canvas-render`](crates/canvas-render) | Skia painting: the per-artboard `SkPicture` and mip-raster cache, the full infinite-canvas scene (grid, cards, wires, edit overlays, agent cursors and claims, minimap, HUD), PNG screenshots and vector-text PDF export. |
| [`canvas-watch`](crates/canvas-watch) | Debounced `notify` watcher with self-write suppression, natural-order artboard discovery, viewport hints and invalidation of shared CSS and asset dependencies. |
| [`canvas-server`](crates/canvas-server) | Local Axum HTTP + SSE server. A dedicated document worker keeps artboards hot. Also the presence hub, claims, mentions, sequenced event ring with long-polls, and workspace mirroring. |
| [`canvas-mcp`](crates/canvas-mcp) | Small stdio MCP server (JSON-RPC 2.0): strict JSON Schemas, PNG image content, progress keepalives for long-polls. |
| [`canvas-app`](crates/canvas-app) | The native macOS app: `winit` + Metal + Skia Ganesh at 120 fps, trackpad gestures, Artboard Edit mode, and an embedded server and watcher. |
| [`canvas-cli`](crates/canvas-cli) | The `napkin` binary. |

How a frame is drawn: each artboard is laid out once by Blitz (stylo → taffy → parley) and recorded into a resolution-independent `SkPicture` in CSS pixels. When zoomed out, mipmapped rasters of that picture are blitted instead. A frame is a camera transform plus picture and image draws, so its cost depends on the number of visible cards, not on DOM size. A file change re-records only the artboards that depend on it. See [ARCHITECTURE.md](ARCHITECTURE.md) for the design principles and ownership rules.

---

## Benchmarks

`napkin bench` measures the engine in-process on a real deck. It tiles the deck's slides in memory to simulate a 20- or 50-slide deck:

```bash
cargo build --release
./target/release/napkin bench                                  # examples/demo-deck tiled to 20 slides
./target/release/napkin bench --deck path/to/deck --slides 50 --json
```

| # | Metric | How it is measured |
|---|---|---|
| 1 | Cold load per slide | parse + stylo + taffy + parley, mean / p50 / p95; the first slide (font database and style-system setup) is reported separately |
| 2 | Display-list compile | `SkPicture` recording per slide |
| 3 | Hot reload | surgical text patch → re-parse + re-layout → new `SkPicture` (watcher debounce excluded) |
| 4 | Pan/zoom frame time | `draw_canvas_scene` on an offscreen Apple Silicon Metal GPU surface (1440×900, per-frame `flush_submit_and_sync_cpu`) |
| 5 | Hit-test | 1,000 seeded random queries, µs per query |
| 6 | Headless PNG | 1920×1080 at 1× and 0.5×, mean ms and size |
| 7 | Vector PDF | all N slides: total ms, ms/page, size |
| 8 | Peak RSS | `getrusage` (MB) |

Measured on an Apple M2 Pro (32 GB, macOS 26.5.1), release build (one `35 MB` binary), a four-slide example deck (the markup and styles of `examples/demo-deck`, with different text) against **Chromium 159** driven by Playwright on identical generated slides. One run, with both engines drawing on the GPU through Metal:

| Metric | Napkin Canvas | Chromium DOM | Difference |
|---|---:|---:|---:|
| Pan/zoom 20 slides (mean · p99) | **2.13 ms · 7.08 ms** | 5.36 ms · 21.6 ms | **2.5× faster** |
| Pan/zoom 50 slides (mean · p99) | **2.12 ms · 5.38 ms** | 8.16 ms · 24.8 ms | **3.8× faster** |
| Pan/zoom 100 slides (mean · p99) | **2.17 ms · 4.57 ms** | 7.99 ms · 22.7 ms | **3.7× faster** |
| Pan/zoom 200 slides (mean · p99) | **2.20 ms · 4.48 ms** | 9.88 ms · 60.1 ms | **4.5× faster** |
| Cold 1920×1080 PNG (process median) | **97.2 ms** | 880 ms | **9.1× faster** |
| Warm 1920×1080 PNG (render+encode mean) | **12.2 ms** | 98.3 ms | **8.1× faster** |
| Single-slide hot reload (median) | **1.42 ms** | 17.6 ms | **12.4× faster** |
| 20-slide vector PDF (process median) | **334 ms** | 4,283 ms | **12.8× faster** |
| 20-slide vector PDF size | **973 KB** | 6,200 KB | **6.4× smaller** |
| Cold load / slide (parse+stylo+taffy+parley p50) | **1.16 ms** | — | — |
| Native DOM hit-test (p50) | **19.0 µs** | — | — |
| Peak memory — 20 slides | **106 MB** | 742 MB | **7.0× less RAM** |
| Peak memory — 50 slides | **158 MB** | 795 MB | **5.0× less RAM** |
| Peak memory — 100 slides | **212 MB** | 953 MB | **4.5× less RAM** |
| Peak memory — 200 slides | **344 MB** | 1,149 MB | **3.3× less RAM** |

Two things to know before quoting these. Chromium's pan/zoom figure is the time between animation frames, which does not show tiles that are still blurry mid-zoom; Napkin Canvas is timed with a full GPU flush on every frame; sharper textures are painted on worker threads, and the frame that receives one pays for its upload. And the memory rows come from a later run than the timing rows: each slide costs Napkin Canvas about 1.3 MB against Chromium's 2.3 MB, because sharp pixels are kept for what is on screen and every other slide keeps a quarter-size thumbnail.

Photographs are the exception. A decoded image is held at full resolution for as long as a slide uses it, once per process however many slides share it, so a deck of 4K photos costs what its unique photos decode to: 23 such slides hold about 1.7 GB in the app.

Run benchmarks only on release builds: a debug `napkin bench` prints a warning, and its numbers are not representative.

### Napkin Canvas vs Chromium

[`scripts/bench_vs_chromium.py`](scripts/bench_vs_chromium.py) runs both engines on the same generated slide decks. It compares a cold `napkin shot` with a Chromium launch → screenshot, `napkin pdf` with Chromium `page.pdf`, and `napkin bench` with live Chromium iframes for warm PNG, hot reload, pan/zoom and memory. It needs Node or Bun, and Playwright in `./node_modules`. Chromium is the engine inside Electron canvases such as Paper Desktop. The script measures that engine, not Paper itself, and it prints its own caveats with the results; read them before quoting a number.

```bash
cargo build --release -p canvas-cli
npm install playwright && npx playwright install chromium
python3 scripts/bench_vs_chromium.py --json /tmp/bench_vs_chromium.json
```

---

## Development

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --check && cargo check --workspace && cargo test --workspace
```

- Keep crate boundaries strict: `canvas-model` must stay free of GUI, Skia and Blitz dependencies.
- Never weaken lossless write-back. Editing text or an inline style must not reformat unrelated HTML. The `canvas-html` tests and `napkin patch` enforce one-line diffs.
- Headless smoke tests:

  ```bash
  cargo run -p canvas-cli -- shot examples/demo-deck/01-cover.html -o /tmp/cover.png
  cargo run -p canvas-cli -- pdf examples/demo-deck -o /tmp/demo-deck.pdf
  cargo run -p canvas-cli -- inspect examples/demo-deck/02-overview.html
  ```

Logs go to stderr. Set `NAPKIN_LOG` (or `RUST_LOG`) to raise the level, for example `NAPKIN_LOG=debug napkin serve .`.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). Dependencies keep their own licences; the CSS engine (Stylo) is MPL-2.0 and Skia is BSD-3-Clause.
