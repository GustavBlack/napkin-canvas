# Porting Napkin Canvas from Rust to Blood

This branch (`blood-rewrite`) replaces the Rust workspace in `crates/` with Blood packages in `pkg/`.
`crates/` stays in the tree as the specification until the port is finished, then it is deleted.

## Packages

| Package (`pkg/NAME`, namespace `NAME`) | Replaces | Depends on |
|---|---|---|
| `model` | `canvas-model` | - |
| `src` | `canvas-html`: `source_map`, `patch`, `editor`, entities | `model` |
| `sk` | `skia-safe`: C ABI over the prebuilt Skia m157 libraries (`pkg/sk/native`) | - |
| `gfx` | value types of drawing (shapes, paints, shaders, filters), made to replace `sk`'s | - |
| `ras` | Skia's raster half, in Blood; `rascmp` compares the two | `gfx` |
| `dom` | `html5ever` / `blitz-html`: HTML parser and node tree | - |
| `css` | `stylo` / `cssparser`: parser, selectors, cascade, computed values | `dom` |
| `txt` | `parley`, `fontique`: font matching, shaping, bidi, line breaking, inline boxes | `css`, `sk` |
| `layout` | `taffy`, `blitz-dom` layout: boxes, block, float, inline, flex, grid, table, positioned | `dom`, `css`, `txt` |
| `vg` | `usvg`: SVG painting | `dom`, `css`, `sk`, `txt` |
| `paint` | `blitz-paint`: boxes to a Skia canvas | `layout`, `vg`, ... |
| `doc` | `canvas-html`: `document`, `hit_test`, `diagnostics`, `net`, `fonts` | engine, `src`, `model` |
| `pdf` | `canvas-render`: `pdf_optimize`, `pdf_compat` | `sk` (JPEG and image work only) |
| `render` | the rest of `canvas-render` | `doc`, `sk`, `model`, `pdf` |
| `watcher` | `canvas-watch` | `model` |
| `server` | `canvas-server` | `model`, `doc`, `render`, `watcher` |
| `mcp` | `canvas-mcp` | `model` |
| `mac` | `winit`, `objc2`, `rfd`, `arboard`: AppKit window, Metal layer, input, IME, dialogs, clipboard | - |
| `app` | `canvas-app` | everything |
| `napkin` | `canvas-cli`: the binary | everything |

## Rules

1. **The Rust source is the interface.** Keep its names: a Rust `struct Card` in `canvas-model` is
   `model.Card`, `Card::rect(&self)` is `model.Card.rect(c)`, a free `fn place()` is `model.place()`,
   `SCREAMING` constants keep their names. Another agent is writing code against those names right now
   without seeing yours. If Blood forces a different shape, list it in your final report.
2. **Same behaviour, same bytes.** JSON field names, defaults, error texts, file formats, HTTP statuses
   and CLI output are public. Port the code, then port the tests of the file you ported (into
   `*_tests.blood` beside it). A test that cannot be ported is named in your report with the reason.
3. **Stay in your package.** Never edit another package, `crates/`, or this file. Missing something
   from another package: write it privately in yours and report it.
4. **No stubs that pretend.** Unfinished behaviour fails loudly and is listed in your report.
5. **Do not touch the person's machine state.** Never use port 4318, `~/.napkin`, `/Applications`, or
   the running Napkin Canvas app. Never run `cargo build`/`cargo test` (the disk is nearly full). The
   reference binary is `/Users/rassulw/canvas-rs/target/release/napkin`; run it with a scratch `HOME`
   and `NAPKIN_HOME`, on copies of files. Do not write anywhere else under `/Users/rassulw/canvas-rs`.
6. **The disk is nearly full.** Check `df -h /System/Volumes/Data` now and then; under 1 GB free, stop
   and report. Keep scratch files in your worktree's `.scratch/` (ignored by git) and delete them. Never
   delete anything you did not make.
7. **Comments are rare** and say why, never what. No history, no "ported from".

## The engine

`dom.parse` → `css` computes `css.Styles` → `txt` lays out inline content → `layout` makes
`layout.Layout` → `paint` (with `vg` for SVG) draws on an `sk.Canvas`. The types they share are in
`pkg/{css,txt,layout,vg}/types.blood` and the functions they call in `api.blood` (`paint/paint.blood`):
that is the contract. Adding a field with a default is fine (say so in your report); renaming or
reshaping one is not, because others are coding against it. If the contract is wrong, say how in your
report and do the closest thing that works.

- **What is right:** the CSS and HTML specifications, as Chromium draws them. The Rust binary is the
  first reference because it is at hand, but it stands on Blitz, which has gaps (no `position:
  sticky`, subgrid, counters, 3D transforms or CSS-styled SVG). Where Blitz and the specification
  differ, follow the specification and note it.
- **How to compare:** `napkin shot page.html -o out.png` for pixels and `napkin inspect page.html`
  for the box of every element, from the reference binary. Within 0.5 px per box is the aim.
- **Boxes recorded on Linux** go into a page named `*-linux`, which macOS skips, unless they come out the same with a font the
  page brings itself.
- **A test must not depend on the fonts installed:** one that asks a generic family or a system font for letters beyond Latin sees
  other glyphs, or none, on the next machine; give it a small font of its own (`pkg/txt/testdata`).
- **Chrome is the judge:** `tools/chrome_ref.py page.html -W 1920 -H 1080 --png a.png --boxes a.json`
  gives its pixels and the border box of every element (a throwaway profile, about 5 s a run; one at a
  time, memory is short too).
- **Sources to read:** the crates the Rust version uses are in
  `~/.cargo/registry/src/index.crates.io-*/` (`taffy-0.16.1`, `parley-0.14.0`, `parley_engine-0.14.0`,
  `fontique-0.14.0`, `blitz-dom-0.3.0-beta.7`, `blitz-paint-0.3.0-beta.7`, `usvg-0.51.0`,
  `anyrender_skia-0.14.0`), all MIT or Apache-2.0: port algorithms from them freely. `stylo` is
  MPL-2.0: do not copy from it, write from the specification.
- `pkg/sk/lib` is not in git. Run `pkg/sk/native/build.sh` once per worktree (downloads are cached).
- Everything that draws or measures `needs { sk.Lib }`; tests write `provide { sk.Lib } { .. }`.
  A foreign handle passed or returned as 0 traps, which is why `sk` wraps them; use its functions,
  never `sk.Lib` directly.
- Other packages arrive on branches `bw/NAME`. When you need one that has commits, `git merge bw/NAME`
  into your branch: packages do not overlap, so it is clean.

## Above the engine

- `doc.Engine` holds what outlives a document (fonts, decoded images, glyph runs). There is one per
  thread; `render.ArtboardCache` owns one as `engine`. A document is loaded with it, and is given back
  with `d.free()`; pictures and images are counted, and whoever is said to own one frees it.
- Views (`view T`) take the place of Rust's borrowed struct fields; a struct that holds views is
  passed down the stack and never stored.
- `web` is the HTTP and SSE layer; `server` implements its `Handler`. `watcher` hands out channels.
  `mac` is the window: events come from `mac.next_event`. Read the `///` docs of what you call.
- `priv fn Type.method` is visible only in its own file; `priv fn free_function` in the whole package.
  Leave `priv` off a method that a sibling file calls.
- Never name a source file `*_test.blood`, `*_tests.blood`, `*_spec.blood` or `tests.blood` unless it
  holds tests: `blood check` reads it, `blood build` leaves it out.

## Formulas

MathML is a layout of its own, `Disp.Math`. `css/math.blood` turns elements and attributes into styles (`math-depth` and
`math-style` give the sizes), `layout/math_build.blood` makes the boxes and finds out what each operator is
(`operators.blood` is the dictionary, made by `tools/gen_operators.py`), `layout/math.blood` measures and places them. What fonts
have to say is read by `ot/math.blood` and asked for through `txt/math.blood`, which also makes up the measures of a font without a
`MATH` table as Chrome does. Lines of fractions and roots are `GapLine`s. Where MathML Core leaves room, or Chrome does something
else, Chrome decides; the comments say where. The pages `math-*.html` of the layout tests are set in fonts of rectangles
(`tools/gen_math_pages.py`), so they hold on every system.

## Writing modes in `layout`

Every algorithm in `pkg/layout` works along lines: `x`, `w`, `fw`, `min_w` run along the lines of the box
at hand, `y`, `h` across them, whatever the writing mode, and side 0 is the block's start. A property
of a style is in the frame of `e.nd[id].facing`, so read sizes and edges from `e.st[id]` and
`e.boxes[id].*_w`, never from `s.all[..].width` and the like. `layout` turns a box whose own lines run
another way (`enter`, `leave`), `finish` turns every rect to the page (`settle`); see `turn.blood`.
Code that only uses `Space`, `Out`, `e.st` and `e.boxes` needs nothing for vertical text. `Box.turn` tells
the painter how lines run.

Columns: cells and `strip` rects are in the frame of `strip_base(k)`, from its corner; `strip_page` and
`strip_back` turn them to the page and back. A box whose `mode` is not its `outer` is whole in a strip, and
what is in it goes by its border (`flow` stays `NONE`). `Piece.whole` is the rect of the unbroken box, so that
pieces beside each other work like pieces below each other. `GapSet`s are in the frame of their container.
Something that cannot be broken makes its cell higher (`Cell.more`, `by`). What is beside it, or comes after a
box that it overflows, does not have that room: `holes.blood` gives those boxes ranges of the strip that they
leave out, and does the same for a flow root where floats fill the start of its next column.

## Blood in practice

- `export PATH="$HOME/.blood/bin:$PATH"`. Read `$BLOOD_SRC/skills/blood/SKILL.md`, then
  `$BLOOD_SRC/skills/blood/references/language.md` and `traps.md`. `$BLOOD_SRC` is given in your task.
  `std` source is in `$BLOOD_SRC/std`, first-party packages in `$BLOOD_SRC/pkg`.
- Loop: write one file, `blood check pkg/NAME`, `blood test pkg/NAME`, next file. Do not write
  thousands of lines before the first check.
- There are no imports, no stored closures, no hidden sharing, no `as`. Trees are `Vec<Node>` arenas
  with `u32` indices and a `NONE` sentinel, not `Box` graphs.
- The language is one day old. When the compiler itself misbehaves, reduce it, work around it, and
  put the reduction in your report.
- `std.sys.Fs.write` makes new files `0600`. For anything a person or another program reads use
  `std.sys.Fs.write_durable(path, bytes, .Stable)` or `write_atomic`: `0644`, like Rust.
- Known: `blood test` caches native static libraries (upstream issue 1263). After rebuilding one in
  `pkg/sk/lib`, run tests with `BLOOD_DEV_JIT=0`.

## Reference tests

`tools/wpt.py` runs the reference tests of Web Platform Tests: `blood build --release pkg/reftest -o target/release/reftest`,
then `python3 -I tools/wpt.py run DIR css/css-flexbox`. The whole of `css`, `svg` and `html/rendering` takes about a minute.
`show` writes both pictures of one test. Only tests that current Chrome passes and that need no script are counted.
