---
name: napkin-canvas
description: Optional native macOS infinite HTML/CSS/SVG canvas with fast screenshots, layout diagnostics, local Google Fonts caching, PDF export, and real-time multi-agent collaboration. Use alongside your own tools when creating or inspecting visual artifacts of any kind (UI screens, slides, landing pages, posters, diagrams, brand boards, print/PDFs).
---

# Napkin Canvas

`napkin-canvas` renders plain `.html`, `.css`, and `.svg` files as live artboards on a native GPU-accelerated infinite canvas (its own HTML and CSS engine: no Electron, Chromium, or JS runtime).

Use it for **any** visual artifact: UI screens, landing pages, slides and decks, posters, social cards, architecture diagrams, brand sheets, side-by-side design explorations, or print-ready vector PDFs.

## Tool Freedom First

`napkin-canvas` is an **additive surface**, never a walled garden. Keep using whatever tools best fit the job:

- Your normal file editor, shell commands, Python/Node scripts, SVG/chart generators, image generators, icon libraries, web search, browsers, or `curl`.
- `napkin-canvas` simply watches plain files on disk and gives you native PNG screenshots in about 10 ms, layout/overflow diagnostics, local font caching, live human selection context, multi-agent coordination, and vector PDF export.
- No proprietary project format is required, and starter CSS/SVG templates (such as `recipes/`) are strictly optional.

---

## Before You Start: What Trips Agents Up

- **Name a card by its code or its file.** Tools take `cardId`: the code on the card's face (`1A`, `1B`), the artboard's file name (`02-landing.html`), or its id. A name that matches nothing comes back with the list of cards that are there. `agent_claim` and `agent_release` take the same names but call the field `targetId`.
- **Long answers are cut, and say so.** `artboard_inspect` on a whole artboard returns the first 40 elements without their computed styles (ask with a `selector`, or `styles: true`, to get them), and `fonts_list` the first 60 families (the board's own first). A cut answer has `truncated: true`, the `total`, and a `hint`. Pass `selector`, `query` or `limit` for what you need, or orient with `artboard_tree`. `artboard_shot` with `scale: 0.5` is enough for a first look at a whole slide.
- **One file per save, then look.** Write an artboard, check that its card is there, look at a shot of it, then start the next. If a card is missing a few seconds after the save, do not save again: read `board_get` and report what you see.
- **MCP is optional.** The tool definitions take roughly 16,000 tokens of context. Every operation is also a shell command (see CLI Fallback below), so an agent short on context can work without the MCP server.

---

## File-First Workflow & Artboards

Artboards are standard `.html` files. Saving any linked `.html`, `.css`, `.svg`, or image file on disk repaints affected artboards live.

- **Viewport size:** Defaults to `1920×1080`. Override per file with `<meta name="canvas-viewport" content="1080x1350">` (or fixed `width`/`height` on the root element).
- **Local assets:** Link stylesheets, fonts, SVGs, and images via relative paths (`./tokens.css`, `./assets/hero.png`). Editing a shared stylesheet reloads every artboard that links it.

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

- **Direct edits or MCP helpers:** Create and edit files with your own tools, or use MCP helpers when convenient:
  - `artboard_create` — scaffold a new HTML artboard and place it on the board.
  - `artboard_duplicate` — clone an existing artboard for variants or side-by-side comparisons.
  - `artboard_open` — open or focus an artboard file on the canvas.
  - `artboard_patch` — surgical, lossless byte-span edit by CSS selector (`text`, `style`, `nudge`, `resize`, `visible`, `delete`) leaving untouched markup byte-identical. If it reports a stale revision, re-inspect before retrying.

---

## Visual Feedback & Diagnostics

Always inspect what actually rendered rather than guessing from HTML alone.

- `artboard_shot` — native headless PNG in about 10 ms. Pass `selector` to crop to a specific element and `scale` (`0.1`–`4`, e.g. `0.5` for fast previews, `2` for crisp detail).
- `artboard_inspect` — returns laid-out boxes, selectors, computed styles, text, `file:line`, and byte spans (filter with `selector` or hit-test with `x`/`y`), plus two diagnostic arrays:
  - `overflows` — elements overflowing or clipping their container.
  - `netFailures` — blocked remote URLs or missing local assets.
  Always check `overflows` and `netFailures` when inspecting.
- `artboard_tree` — compact DOM/layout hierarchy for quickly orienting in unfamiliar markup.

---

## Typography

- `fonts_list` — lists locally installed system fonts and cached font families with their available weights and styles.
- `font_install` — downloads and caches any Google Font (including Cyrillic and multi-script subsets) locally into `.canvas-data/fonts/` and returns a ready-to-paste `<link>` tag so fonts render offline and embed cleanly in vector PDF export.

---

## Multi-Agent & Human Collaboration

When working on a shared board with a person or other agents:

| Tool | Purpose |
|---|---|
| `agent_join` | Register a unique agent name and note; shows your live cursor/avatar on the canvas. |
| `agents_list` | See active collaborators, what they are viewing, and held claims. |
| `selection_get` | Inspect what the human currently selected (cards, active artboard, element `file:line`; pass `shot: true` for a PNG). "This" or "here" usually means the selection. |
| `agent_claim` / `agent_release` | Take an advisory lease on a card, artboard, or area before editing; release when done. Never edit a target claimed by another agent. |
| `agent_cursor` | Move your visible presence indicator and status (`inspecting`, `editing`, `rendering`). |
| `agent_broadcast` | Post a brief status line to collaborators and the activity feed. |
| `mentions` · `mention_wait` | Read or block on `@agent` / `@YourName` pins dropped on the board. |
| `mention_reply` · `mention_done` | Reply to a mention note or resolve it once the edit is complete. |
| `events_wait` | Long-poll live board events (`artboard_reloaded`, `selection`, `presence`, `broadcast`, `board`). |

**Collaboration etiquette:** pick a unique `agent` name and send it consistently; `agent_claim` a target before editing and `agent_release` when done; respect existing claims; check `selection_get` when the user points at something on screen.

---

## Spatial Board & Export

- `board_get` — read cards, positions, areas, and connections on the board.
- `card_add` / `card_update` / `card_delete` — place, move, resize, or remove cards/notes/areas.
- `connect` — draw arrows between cards.
- `show` — add a numbered contact sheet of images/artboards to the board (with optional layout/sizes).
- `draw` — add lightweight annotations or shapes on the board.
- `export_pdf` — export one or more artboards as a multi-page vector PDF with selectable text, clickable `http(s)`/`mailto`/`tel` links, and optional `compression`: `original` (default: JPEG files as they are, other photos as JPEG at quality 90, everything else exact), `lossless` (every pixel exact, larger when photos come as PNG or WebP) or `share` (photos scaled down to 2880×1620 at most, JPEG at quality 86). Returns `path`, `pages`, `bytes`, `compression`, and `renderMs`.

---

## CLI Fallback (No MCP Required)

Every core operation works directly from the shell via the `napkin` binary. If the shell does not find it, it is inside the Mac app: `"/Applications/Napkin Canvas.app/Contents/MacOS/napkin"`.

```bash
napkin open DIR                                          # Native app + embedded HTTP/SSE server (no DIR: home screen)
napkin serve [DIR]                                       # Headless server for scripts/MCP
napkin boards [--json] [--scan [DIR]]                    # Boards opened on this machine and their folders
napkin shot FILE [-o out.png] [--selector CSS] [--scale 2]
napkin pdf INPUTS... -o out.pdf [--compression original|lossless|share]
napkin inspect FILE [--selector CSS] [--x N --y N]       # Layout, spans, overflows, netFailures
napkin patch FILE --selector CSS --text "…" [--dry-run]  # Surgical 1-line edit
napkin mcp [--url http://127.0.0.1:4318] [--agent Name]  # Stdio MCP bridge
napkin api OP [JSON] [--agent Name]                      # Call any board/artboard op over HTTP
napkin api OP --fields                                   # What OP's JSON body takes (no server needed)
```

`napkin api` ops are the MCP tools with a dot in the name (`agent_cursor` → `agent.cursor`) and take the same fields, in camelCase: `napkin api agent.claim '{"targetId": "1A", "note": "copy pass"}' --agent Claude`.

`shot`, `pdf`, `inspect`, and `patch` operate directly on files without a running server. The same operations are also exposed as plain JSON over HTTP (`POST http://127.0.0.1:4318/api/{op}`), making it easy to drive from Python, Node, or shell scripts.

---

## Rendering Notes

Artboards render in Napkin Canvas's own HTML, CSS and SVG engine, which aims at what Chrome draws:

- **No JavaScript runs.** Render static HTML/CSS/SVG. If you need data-driven charts, diagrams, or procedural graphics, generate the SVG/HTML/PNG with Python, Node, or another tool and include it locally.
- **`http(s)://` URLs are blocked during render.** Keep CSS, images, and fonts local (download assets to disk, inline SVGs, or use `font_install`). Blocked URLs appear in `artboard_inspect` → `netFailures`.
- **Works, compared with Chrome tile by tile:** flexbox, grid with `subgrid` and areas, tables, floats and `shape-outside`, columns, vertical writing, `position: sticky`, anchor positioning; container queries, nesting, `:has()`, `@layer`, `@scope`, `@property`, custom properties, `clamp()`, trigonometry, `if()`, `sibling-index()`; `oklch()`, `color-mix()`, relative colours, `light-dark()`, every gradient; `backdrop-filter`, `filter`, `mix-blend-mode`, `mask`, `clip-path` with `shape()`, `corner-shape`, `border-image`, shadows; 2D and 3D `transform`, `offset-path`; `text-wrap: balance`, `line-clamp`, `initial-letter`, hyphenation, `background-clip: text`, variable fonts, `@font-face`, every script and emoji; counters, `::marker`, `<ruby>`, form controls with `field-sizing`; SVG inline and linked, with CSS on it, `<filter>`, `<mask>`, `<pattern>`, `textPath`, markers and `<foreignObject>`; PNG, JPEG, WebP, GIF, BMP and ICO (no AVIF).
- **Frames:** `<iframe>`, `<object>` and `<embed>` show `srcdoc`, `.html`, `.svg` and image files from the board's folder (never from outside it; a refused one is in `netFailures`). The page in a frame is laid out as a page of its own; `artboard_inspect` stops at the frame element, so inspect the framed file itself.
- **Formulas:** write MathML (`<math display="block">`), or paste what KaTeX makes, with its CSS and fonts in the board's folder. Brackets, roots and sums grow as they should in a font with an OpenType `MATH` table, such as STIX Two Math; in others they keep their size. TeX itself (`\frac{a}{b}`) is not read.
- **Does not work:** `<canvas>` and `<video>` stay empty. CSS animations and transitions do not run: an artboard shows the state they end in. If a design has to match Chrome pixel for pixel, check it in Chrome.
- **PDF note & WebGL:** In a PDF, text, shapes, gradients, masks and `mix-blend-mode` stay vectors and text stays selectable; only `filter`, `backdrop-filter`, blurred shadows, `feTurbulence` and colour emoji become pixels. For the smallest PDFs, prefer plain gradients/paths (e.g. `recipes/backgrounds.svg`). There is no WebGL runtime — for static aurora/mesh/grain backdrops use CSS `radial-gradient` + `filter: blur()` + `conic-gradient` + SVG `feTurbulence` (or pre-rendered PNGs).

---

## Optional Craft Guidance

- **Typography:** Check `fonts_list` or install a deliberate pairing via `font_install` rather than leaving unstyled defaults.
- **Hierarchy & space:** Establish clear scale, strong contrast, and generous margins so elements breathe; avoid cramming content near edges.
- **Shared tokens:** For multi-artboard sets, put shared colors, spacing, and type scales in one local CSS file so every artboard updates together (adapt `recipes/tokens-*.css` if helpful, or author your own).
- **Tight feedback loop:**
  1. Write or generate HTML/CSS/SVG/images with whatever tools work best.
  2. Run `artboard_inspect` (or `napkin inspect`) and resolve any `overflows` or `netFailures`.
  3. Inspect `artboard_shot` (or `napkin shot`) visually — crop key areas with `selector` if needed — and refine before finishing.
  4. When deliverables are ready for print or sharing, generate a vector PDF via `export_pdf` (or `napkin pdf`).
