# Napkin Canvas Architecture

A native canvas for HTML artboards, written in [Blood](https://blood-lang.org). One program holds the macOS app, a headless server, an MCP bridge and the file commands. It has its own HTML and CSS engine; there is no browser and no JavaScript runtime in it.

## Core design principles

1. **Plain HTML, CSS and SVG files on disk are the source of truth.** No proprietary document, no cloud database, no design-to-code handoff.
2. **Pages are drawn once and shown many times.** An artboard is parsed, styled, laid out and recorded when its file changes. A frame only places pictures and textures, so it costs the same with 200 slides on the board as with 20.
3. **Editing is lossless in both directions.** Typing over text or nudging a box patches exact byte spans in the `.html` file. Everything else in the file stays byte-identical.
4. **Several agents work on one board with the person.** They connect over HTTP, SSE, MCP or the command line, and see each other's cursors, claims and `@agent` mentions.

## What is ours and what is not

Written in Blood, in `pkg/`: the HTML parser, CSS, fonts, text, page layout, SVG, painting, pixels, picture files, writing PDF, the board, the server, MCP, the app and the command line. Parts of it are translations of other projects: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) names them.

Three things come from outside:

- **The system** (`pkg/sk`): numbers that threads share, memory given back and, on macOS, where words are hyphenated. A few lines of C (`pkg/sk/native/shared.c`), because Blood has no variables that belong to the whole process, and calls of CoreFoundation.
- **AppKit and Metal** (`pkg/mac`): the window, input events, input methods, menus, dialogs, the clipboard, and Metal in small calls. All of it is Blood that sends messages through the Objective-C runtime.
- **Packages that come with Blood**: `brotli`, `image`, and `watch` with `walk` for changes in folders.

There is no other library in the program. HTTPS requests that the program itself makes (Google Fonts, a remote server) go through the system's `curl`.

## Packages

From the bottom up. A package may use only those above it in this table.

| Package | What it owns |
|---|---|
| `model` | The board as data: cards, edges, areas, element pins, presence, claims, mentions, card codes (`1A`, `1B`), placement, camera and wire geometry, undo, the atomic `board.json` store and the list of boards in `~/.napkin`. No drawing and no foreign code |
| `src` | One HTML file as bytes: the map from every element, text run and `style` attribute to its byte span and line, the patches (text, style, nudge, resize, hide, delete) and the inline text editor |
| `dom` | HTML5 tokenizer and tree builder, and the node arena |
| `css` | Style sheets, selectors, the cascade, custom properties, `calc()`, colours, counters, media and container queries; computes one `Styles` per element |
| `gfx` | What drawings are made of, as plain values: shapes, paths, colours, paints, shaders, filters, and recordings of whole drawings (`Canvas`, `Picture`). No foreign code |
| `pix` | Picture files: PNG, JPEG, WebP, GIF, BMP and ICO to pixels, and pixels to PNG and JPEG. No foreign code |
| `ot` | Font files: faces, metrics, outlines, variable fonts, shaping. No foreign code |
| `breaks` | Where a line may break and which way letters run: the rules and word lists of ICU as Chrome has them, and Unicode's bidirectional algorithm. No foreign code |
| `fonts` | Which families and styles there are, the face for a family and a style, and the font for a character that a font lacks. No foreign code |
| `fontfiles` | Where the system keeps its font files |
| `ras` | Turns `gfx` drawings into pixels on the CPU: screenshots, previews, the pictures in PDFs, and what `gpu` cannot draw |
| `sk` | What the system is asked for, as above, and images that threads share and count |
| `mac` | AppKit and Metal, as above |
| `txt` | Lines of text: fonts and fallback, bidirectional text, line breaking, inline boxes and decorations |
| `shot` | Pictures as pixels: which photos, fonts and glyphs `ras` needs for one, and what it keeps for the next |
| `layout` | Boxes: block, float, inline, flex, grid, table, columns, positioned, formulas, and scroll areas |
| `vg` | SVG: shapes, paths, gradients, patterns, masks, clips, filters, text, `<use>`, images |
| `paint` | Draws a layout into a recording of `gfx`: stacking order, backgrounds, borders, shadows, filters, blending, transforms |
| `doc` | One loaded artboard: files and `data:` URLs (never the network), fonts, the engine run, inspect, hit testing, and the overflow report |
| `gpu` | Plays `gfx` drawings on the graphics card with Metal, for the window: shapes with exact edges, letters from textures, paths from masks. What it has no way to draw, the CPU draws once. When it fails three times in a row, or cannot be used on a device, the CPU draws the whole window with `ras` until the program ends. `NAPKIN_GPU` tries that out: `cpu`, or `refuse`, which has `gpu` fail every time |
| `pdfw` | Writes PDF: pages, paths, gradients, masks, images and font subsets, straight from memory to the file. Uses `gfx`, `ot` and `ras`, no foreign code |
| `pdf` | Makes a PDF smaller (`lossless`, `share`) |
| `render` | The picture and texture caches, PNG and PDF export, and all of the interface: the board, tool bars, panels and the home screen |
| `watcher` | Finds artboards in a folder and reports changes, and tells the program's own writes from outside ones |
| `web` | HTTP and SSE: connections, limits, streams |
| `server` | Every operation an agent or the Web UI can call, presence, events and long polls, and the Web UI's files |
| `mcp` | The stdio MCP bridge: tool names, schemas, descriptions and the `initialize` instructions |
| `app` | The macOS app: event loop, input, Edit mode, home screen, saving, Metal frames |
| `napkin` | The `napkin` binary and its commands |
| `reftest` | A development tool: compares pairs of pages by their pixels, for `tools/wpt.py` and `tools/pages.py` |

## How a page is drawn

`dom.parse` makes a tree. `css` computes styles for it, `layout` makes boxes and asks `txt` for the lines of text inside them, and `paint` (with `vg` for SVG) draws the result into a recording. `doc.ArtboardDoc` holds all of this for one file. `doc.Engine` holds what outlives a file: fonts, images and shaped words. JPEGs and large PNGs stay the files they are; `pix` unpacks them when they are drawn, and a bounded amount of the pixels is kept. There is one engine per thread, and nothing in it is shared.

The specifications are the design, and Chrome is the judge where they leave room. What still differs is in [docs/DIFFERENCES.md](docs/DIFFERENCES.md). Glyphs are drawn with Chrome's own settings for macOS.

What the packages of the engine share is in `types.blood` of `css`, `txt`, `layout` and `vg`, and the functions they call in `api.blood` (in `paint`, `paint.blood`). Pictures and images are counted, and whoever is said to own one frees it; a document is given back with `free`.

`render.ArtboardCache` keeps a picture for each artboard, a small texture for the zoomed-out board, and full-size textures for the ones on screen. In the app, worker threads paint textures and the thread that draws frames only places them.

### Text that runs down, and columns

Every algorithm in `layout` works along lines: `x`, `w`, `fw`, `min_w` run along the lines of the box at hand, `y`, `h` across them, whatever the writing mode, and side 0 is the block's start. A property of a style is in the frame of `e.nd[id].facing`, so sizes and edges are read from `e.st[id]` and `e.boxes[id].*_w`, never from `s.all[..].width` and the like. `layout` turns a box whose own lines run another way (`enter`, `leave`), and `finish` turns every rect to the page (`settle`); see `turn.blood`. Code that only uses `Space`, `Out`, `e.st` and `e.boxes` needs nothing for vertical text. `Box.turn` tells the painter how lines run.

In columns, cells and `strip` rects are in the frame of `strip_base(k)`, from its corner; `strip_page` and `strip_back` turn them to the page and back. A box whose `mode` is not its `outer` is whole in a strip, and what is in it goes by its border (`flow` stays `NONE`). `Piece.whole` is the rect of the unbroken box, so that pieces beside each other work like pieces below each other. `GapSet`s are in the frame of their container. Something that cannot be broken makes its cell higher (`Cell.more`, `by`). What is beside it, or comes after a box that it overflows, does not have that room: `holes.blood` gives those boxes ranges of the strip that they leave out, and does the same for a flow root where floats fill the start of its next column.

### Formulas

MathML is a layout of its own, `Disp.Math`. `css/math.blood` turns elements and attributes into styles (`math-depth` and `math-style` give the sizes), `layout/math_build.blood` makes the boxes and finds out what each operator is (`operators.blood` is the dictionary, made by `pkg/layout/tools/gen_operators.py`), and `layout/math.blood` measures and places them. What fonts have to say is read by `ot/math.blood` and asked for through `txt/math.blood`, which also makes up the measures of a font without a `MATH` table as Chrome does. Lines of fractions and roots are `GapLine`s. Where MathML Core leaves room, or Chrome does something else, Chrome decides; the comments say where.

## Memory

Blood frees its own values. Images are shared between threads and counted, so whoever owns one calls `free` on it, and the documentation comment of a function that returns one says who that is. `sk.live_pool()` counts what is alive; the tests use it to check that a frame leaves nothing behind.

The allocators of macOS and Linux keep large blocks that were freed, macOS every size of them. So a canvas gives its pages back when it is freed (`shot.end_canvas`), and on Linux `sk.large_blocks_go_back` tells the allocator to. On a Mac, twenty slides in eight sizes, eight at a time, take 239 MB at most and 205 MB afterwards; the same work with Skia took 356 and 326.

## The server

`POST /api/<op>?project=NAME`, `GET /api/events?project=NAME` (SSE), `GET /media/<project>/<file>`, `GET /health`, and the Web UI at `/`. It binds `127.0.0.1` unless told otherwise, and refuses a public address without a token.

Operations: `board.get`, `card.add`, `card.update`, `card.delete`, `connect`, `disconnect`, `board.restore`, `show`, `draw`, `mentions`, `mention.reply`, `mention.done`, `mention.wait`, `artboard.list`, `artboard.open`, `artboard.create`, `artboard.duplicate`, `artboard.inspect`, `artboard.tree`, `artboard.patch`, `artboard.shot`, `export.pdf`, `fonts.list`, `font.install`, `projects.list`, `projects.create`, `file.read`, `file.write`, `selection.get`, `selection.set`, `agent.join`, `agent.cursor`, `agent.claim`, `agent.release`, `agent.broadcast`, `agents.list`, `events.wait`. [docs/MCP.md](docs/MCP.md) says what they are for and how errors look.

## The app

- `shell` is the event loop and the one window, lent to the home screen or to a board. A board left for the home screen keeps running, server included, until another takes its place.
- `home` is the home screen. A loader thread is the only thing that touches boards' folders, so a slow disk or a macOS permission prompt never holds up a frame.
- `previews` keeps one PNG per board in `~/.napkin/previews`, remade when an artboard or a file it loads changes. Nothing is written into the boards' folders.
- `input` turns pointer and keyboard events into changes, and `edit_mode` turns those inside an artboard into patches of its file.
