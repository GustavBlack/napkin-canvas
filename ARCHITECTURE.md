# Napkin Canvas Architecture

A native 120fps Rust + Metal/Skia infinite HTML/CSS/SVG design canvas built for humans and multi-agent coding swarms.

## Core Design Principles

1. **Plain HTML/CSS/SVG files on disk are the source of truth** — zero proprietary cloud DB, zero lossy design-to-code handoff, full git diffability.
2. **Native GPU rendering on Apple Silicon Metal via Skia + Blitz (`stylo` + `taffy` + `parley` + `usvg`)** — zero Electron, zero Chromium, zero V8. Every artboard compiles to a cached GPU/vector display list (`SkPicture` + cached Skia `Image`), so panning/zooming 100+ slides runs at locked 120fps.
3. **Lossless bidirectional editing** — direct text editing & component style/position tweaks patch exact byte spans in the `.html` source file (1-line git diffs; agent formatting stays untouched).
4. **Real-time multi-agent local collaboration** — multiple local agents connect over HTTP/SSE/MCP/CLI simultaneously, see live agent cursors, colored badges, advisory artboard/element claims, live human selection, element-pinned `@agent` / `@Name` mentions with single-claim locking + `mention.wait`, and instant ~10ms Skia screenshots + vector-text PDF export.

## Workspace Crates & Ownership

- `crates/canvas-model`: Pure Rust data model (zero GUI/Skia/Blitz deps).
  - `Card` (`Artboard`, `Image`, `Note`, `Idea`, `Shape`, `Ink`, `Text`, `Area`), `Edge`, `Board`, `AreaInfo`, `ElementPin`, `AgentPresence`, `Claim`, `HumanSelection`, `Mention`, `BoardEvent`.
  - Board algorithms:
    - Atomic `board.json` persistence (`Store`)
    - The list of boards this machine has opened and where each is saved (`boards`: `~/.napkin/boards.json`, read by `napkin boards`, the app's home screen and its board menu)
    - Non-overlapping auto-placement (`placement`), Area auto-grow + neighbor push (`room`), `beside`, sheet grouping, card codes (`1A`, `1B`, `2A`)
    - `@agent` / `@Name` mention extraction, single-claim locking, `mention.reply`, `mention.done`, `about` linking + element-pin metadata
    - Camera math (`Camera`, `to_world`, `zoom_at`, `fit`, `nudged`, `widened`, `intersects`, `bounds`), orthogonal lane-routed `wire` & `arrow` geometry, undo/redo history stack
- `crates/canvas-html`: Lossless source-mapped HTML/CSS engine.
  - `SourceMap`: Byte-span parser mapping HTML elements, opening tags, `style="..."` attributes, and text nodes to exact `(start, end)` UTF-8 byte offsets + CSS-like selectors + 1-based line numbers.
  - `FileNetProvider`: Synchronous `blitz_traits::net::NetProvider` loading `file://` stylesheets, images, SVGs, fonts, and `data:` URIs straight from disk.
  - `ArtboardDoc`: Wraps `blitz_html::HtmlDocument` (`BaseDocument`) + `SourceMap` + viewport (`[w, h]`) + content SHA-256 revision.
  - `inspect()` & `hit_test(x, y)`: Native Taffy bounding-box hit-testing returning `ElementHit` (`node_id`, `tag`, `id_attr`, `classes`, `selector`, `box_rect`, `text`, `byte_span`, `line`, `style_attr_span`, `computed_summary`).
  - `patch`: Surgical byte-range mutators (`patch_text`, `patch_inline_style`, `nudge_element`, `resize_element`, `set_visibility`, `delete_element`) writing exact minimal diffs back to disk without reformatting untouched HTML.
  - `InlineTextEditor`: Stateful text editing buffer (grapheme-safe Latin + Cyrillic editing, caret movement, selection, clipboard, IME preedit) with live preview mutation and clean commit-to-disk.
- `crates/canvas-render`: Skia (Metal GPU + CPU headless) + Blitz painting & export.
  - `ArtboardCache`: Caches compiled `skia_safe::Picture` + high-DPI raster `skia_safe::Image` per artboard keyed by `(path, revision, width, height)`. Re-paints only dirty artboards via `blitz_paint::paint_scene` + `anyrender_skia::SkiaScenePainter`.
  - `CanvasScene`: Draws the entire infinite canvas onto any `&skia_safe::Canvas`:
    - Light/dark theme palette
    - Adaptive dot grid
    - Areas (dashed border + top name tab), Artboard cards (elevation shadow, title header + code badge, crisp `SkPicture` / GPU image), Image cards, Notes, sticky Ideas (with colored `@agent` tags), Shapes, Ink strokes, lane-routed Wires & Arrows
    - Artboard Edit mode overlays: hover highlight box + tag/size pill, selected element blue frame + 8 resize handles + spacing distance guides, inline text caret & selection highlight
    - Multi-agent presence overlays: smooth live named agent cursors, active card/element glow rings + agent badges, claim lock chips, top-right connected agent avatar strip
    - Minimap + floating bottom toolbar + top-left project pill + right mini-inspector when an element is selected
  - `export`:
    - `render_artboard_png(&mut ArtboardDoc, scale, crop_rect) -> Result<Vec<u8>>` (~10ms via Skia raster surface)
    - `export_deck_pdf(docs: &mut [&mut ArtboardDoc], out_path: &Path) -> Result<()>` (native vector-text multi-page PDF via `skia_safe::pdf::new_document`)
- `crates/canvas-watch`: Debounced filesystem watcher (`notify`) with self-write suppression (`mark_self_write(path, hash)`) and auto-discovery of `.html`/`.htm` artboards + shared `.css`/asset dependency invalidation.
- `crates/canvas-server`: Local Axum HTTP + SSE server (`127.0.0.1:4318`) with real-time multi-agent coordination:
  - Endpoints: `POST /api/<op>?project=NAME`, `GET /api/events?project=NAME` (SSE), `GET /health`, `GET /media/<project>/<file>`.
  - Operations: `board.get`, `card.add`, `card.update`, `card.delete`, `connect`, `disconnect`, `board.restore`, `show`, `draw`, `mentions`, `mention.reply`, `mention.done`, `mention.wait`, `artboard.list`, `artboard.open`, `artboard.inspect`, `artboard.patch`, `artboard.shot`, `export.pdf`, `selection.get`, `selection.set`, `agent.join`, `agent.cursor`, `agent.claim`, `agent.release`, `agent.broadcast`, `agents.list`, `events.wait`.
- `crates/canvas-mcp`: Zero-bloat Rust stdio MCP server (JSON-RPC 2.0 over stdin/stdout) exposing all operations as snake_case MCP tools with JSON schemas, base64 PNG image content for `artboard_shot` / `selection_get`, and progress keepalives for `mention_wait` / `events_wait`.
- `crates/canvas-app`: Native macOS 120fps Metal application (`winit` + direct `skia_safe::gpu::DirectContext` Metal backend + embedded `canvas-server` + `canvas-watch`).
  - `shell`: the event loop and the one window, lent to the home screen or to a board. A board left for the home screen keeps running, server included, until another takes its place
  - `home`: the home screen (list, filter, selection, New board dialog). Its `Loader` thread is the only thing that touches boards' folders, so a slow disk or a macOS permission prompt never blocks a frame. Painted by `canvas_render::home`
  - `previews`: one PNG per board in `~/.napkin/previews`, remade when an artboard or any file it loads changes. Nothing is written into boards' folders
  - Full trackpad 2-finger pan + pinch-to-zoom + Cmd+scroll zoom-at-cursor
  - Board tools: Select (`V`), Hand (`H`), Area (`A`), Note (`N`), Idea (`I`), Connect (`C`), Pen (`P`), Shape (`S`), Fit (`Shift+1`), Fit Selection (`Shift+2`), 100% (`Shift+0`), Undo (`Cmd+Z`), Redo (`Cmd+Shift+Z`), Export PDF (`Cmd+E`), Theme toggle (`Cmd+Shift+L`)
  - Artboard Edit mode: double-click an HTML artboard (or press `Enter`) to inspect/select DOM elements, drag to nudge, resize via handles, double-click text for live inline Parley editing (Latin + Cyrillic IME), press `Cmd+Shift+C` to copy `file:line`, press `M` to drop an element-pinned `@agent` note!
- `crates/canvas-cli`: Single `napkin` binary unifying `open`, `serve`, `mcp`, `shot`, `pdf`, `inspect`, `patch`, and `api`.
