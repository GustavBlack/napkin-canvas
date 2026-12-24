# Napkin Canvas Architecture

A native canvas for HTML artboards, written in [Blood](https://blood-lang.org). One program holds the macOS app, a headless server, an MCP bridge and the file commands. It has its own HTML and CSS engine; there is no browser and no JavaScript runtime in it.

## Core design principles

1. **Plain HTML, CSS and SVG files on disk are the source of truth.** No proprietary document, no cloud database, no design-to-code handoff.
2. **Pages are drawn once and shown many times.** An artboard is parsed, styled, laid out and recorded when its file changes. A frame only places pictures and textures, so it costs the same with 200 slides on the board as with 20.
3. **Editing is lossless in both directions.** Typing over text or nudging a box patches exact byte spans in the `.html` file. Everything else in the file stays byte-identical.
4. **Several agents work on one board with the person.** They connect over HTTP, SSE, MCP or the command line, and see each other's cursors, claims and `@agent` mentions.

## What is ours and what is not

Written in Blood, in `pkg/`: the HTML parser, CSS, text layout, page layout, SVG, painting, writing PDF, the board, the server, MCP, the app and the command line.

Two things are used through a thin C interface:

- **Skia** (`pkg/sk`): holds images, and on macOS draws screenshots and previews. Fonts (`ot`), picture files (`pix`), the window (`gpu`), PDFs (`pdfw`) and all drawing elsewhere (`ras`) do without it. The wrapper is one C++ file, `pkg/sk/native/nk_skia.cpp`, over prebuilt static libraries that `pkg/sk/native/build.sh` downloads and checks.
- **AppKit and Metal** (`pkg/mac`): the window, input events, input methods, menus, dialogs, the clipboard, and Metal in small calls. All of it is Blood that sends messages through the Objective-C runtime.

HTTPS requests that the program itself makes (Google Fonts, a remote server) go through the system's `curl`.

## Packages

From the bottom up. A package may use only those above it in this table.

| Package | What it owns |
|---|---|
| `model` | The board as data: cards, edges, areas, element pins, presence, claims, mentions, card codes (`1A`, `1B`), placement, camera and wire geometry, undo, the atomic `board.json` store and the list of boards in `~/.napkin`. No drawing and no foreign code |
| `src` | One HTML file as bytes: the map from every element, text run and `style` attribute to its byte span and line, the patches (text, style, nudge, resize, hide, delete) and the inline text editor |
| `sk`, `mac` | The two wrappers above |
| `dom` | HTML5 tokenizer and tree builder, and the node arena |
| `css` | Style sheets, selectors, the cascade, custom properties, `calc()`, colours, counters, media and container queries; computes one `Styles` per element |
| `txt` | Font matching and fallback, shaping, bidirectional text, line breaking, inline boxes and decorations |
| `layout` | Boxes: block, float, inline, flex, grid, table, positioned, and scroll areas |
| `vg` | SVG: shapes, paths, gradients, patterns, masks, clips, filters, text, `<use>`, images |
| `paint` | Draws a layout into a recording of `gfx`: stacking order, backgrounds, borders, shadows, filters, blending, transforms |
| `doc` | One loaded artboard: files and `data:` URLs (never the network), fonts, the engine run, inspect, hit testing, and the overflow report |
| `gfx` | What drawings are made of, as plain values: shapes, paths, colours, paints, shaders, filters, and recordings of whole drawings (`Canvas`, `Picture`). No foreign code |
| `pix` | Picture files: PNG, JPEG, WebP, GIF, BMP and ICO to pixels, and pixels to PNG and JPEG. No foreign code |
| `ot` | Font files: faces, metrics, outlines, variable fonts, shaping. No foreign code |
| `ras` | Turns `gfx` drawings into pixels on the CPU. Draws screenshots and previews everywhere but on macOS, where Skia still does; `NAPKIN_RASTER=skia` or `blood` chooses |
| `gpu` | Plays `gfx` drawings on the graphics card with Metal, for the window: shapes with exact edges, letters from textures, paths from masks. What it has no way to draw, the CPU draws once. When it fails three times in a row, or cannot be used on a device, the CPU draws the whole window with `ras` until the program ends. `NAPKIN_GPU` chooses: `skia`, `cpu`, or `refuse`, which has `gpu` fail every time to try that out |
| `pdfw` | Writes PDF: pages, paths, gradients, masks, images and font subsets, straight from memory to the file. Uses `gfx`, `ot` and `ras`, no foreign code |
| `pdf` | Makes a PDF smaller (`lossless`, `share`). It also repairs the ones Skia writes, which only `NAPKIN_PDF=skia` asks for |
| `render` | The picture and texture caches, PNG and PDF export, and all of the interface: the board, tool bars, panels and the home screen |
| `watcher` | Finds artboards in a folder and reports changes, and tells the program's own writes from outside ones |
| `web` | HTTP and SSE: connections, limits, streams |
| `server` | Every operation an agent or the Web UI can call, presence, events and long polls, and the Web UI's files |
| `mcp` | The stdio MCP bridge: tool names, schemas, descriptions and the `initialize` instructions |
| `app` | The macOS app: event loop, input, Edit mode, home screen, saving, Metal frames |
| `napkin` | The `napkin` binary and its commands |
| `reftest` | A development tool: compares pairs of pages by their pixels, for `tools/wpt.py` |

## How a page is drawn

`dom.parse` makes a tree. `css` computes styles for it, `layout` makes boxes and asks `txt` for the lines of text inside them, and `paint` (with `vg` for SVG) draws the result into a recording. `doc.ArtboardDoc` holds all of this for one file. `doc.Engine` holds what outlives a file: fonts, images and shaped words. JPEGs and large PNGs stay the files they are; `pix` unpacks them when they are drawn, and a bounded amount of the pixels is kept. There is one engine per thread, and nothing in it is shared.

The specifications are the design, and Chrome is the judge where they leave room. Glyphs are drawn with Chrome's own settings for macOS.

`render.ArtboardCache` keeps a picture for each artboard, a small texture for the zoomed-out board, and full-size textures for the ones on screen. In the app, worker threads paint textures and the thread that draws frames only places them.

## Memory

Blood frees its own values. Pictures, images, surfaces and fonts belong to Skia, so whoever owns one calls `free` on it, and the documentation comment of a function that returns one says who that is. `sk.live_pool()` counts what is alive; the tests use it to check that a frame leaves nothing behind.

## The server

`POST /api/<op>?project=NAME`, `GET /api/events?project=NAME` (SSE), `GET /media/<project>/<file>`, `GET /health`, and the Web UI at `/`. It binds `127.0.0.1` unless told otherwise, and refuses a public address without a token.

Operations: `board.get`, `card.add`, `card.update`, `card.delete`, `connect`, `disconnect`, `board.restore`, `show`, `draw`, `mentions`, `mention.reply`, `mention.done`, `mention.wait`, `artboard.list`, `artboard.open`, `artboard.create`, `artboard.duplicate`, `artboard.inspect`, `artboard.tree`, `artboard.patch`, `artboard.shot`, `export.pdf`, `fonts.list`, `font.install`, `projects.list`, `projects.create`, `file.read`, `file.write`, `selection.get`, `selection.set`, `agent.join`, `agent.cursor`, `agent.claim`, `agent.release`, `agent.broadcast`, `agents.list`, `events.wait`.

## The app

- `shell` is the event loop and the one window, lent to the home screen or to a board. A board left for the home screen keeps running, server included, until another takes its place.
- `home` is the home screen. A loader thread is the only thing that touches boards' folders, so a slow disk or a macOS permission prompt never holds up a frame.
- `previews` keeps one PNG per board in `~/.napkin/previews`, remade when an artboard or a file it loads changes. Nothing is written into the boards' folders.
- `input` turns pointer and keyboard events into changes, and `edit_mode` turns those inside an artboard into patches of its file.
