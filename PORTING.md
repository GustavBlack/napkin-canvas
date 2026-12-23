# Porting Napkin Canvas from Rust to Blood

This branch (`blood-rewrite`) replaces the Rust workspace in `crates/` with Blood packages in `pkg/`.
`crates/` stays in the tree as the specification until the port is finished, then it is deleted.

## Packages

| Package (`pkg/NAME`, namespace `NAME`) | Replaces | Depends on |
|---|---|---|
| `model` | `canvas-model` | - |
| `src` | `canvas-html`: `source_map`, `patch`, `editor`, entities | `model` |
| `sk` | `skia-safe`: C ABI over the prebuilt Skia m157 libraries (`pkg/sk/native`) | - |
| `dom` | `html5ever` / `blitz-html`: HTML parser and node tree | - |
| `css` | `stylo` / `cssparser`: parser, selectors, cascade, computed values | `dom` |
| `layout` | `taffy` + `parley`: block, inline, flex, grid, positioned layout, text shaping | `dom`, `css`, `sk` |
| `vg` | `usvg`: SVG painting | `dom`, `css`, `sk` |
| `paint` | `blitz-paint`: boxes to a Skia canvas | `layout`, `vg`, ... |
| `doc` | `canvas-html`: `document`, `hit_test`, `diagnostics`, `net`, `fonts` | engine, `src`, `model` |
| `render` | `canvas-render` | `doc`, `sk`, `model` |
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
6. **Comments are rare** and say why, never what. No history, no "ported from".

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
- Known: `blood test` caches native static libraries (upstream issue 1263). After rebuilding one in
  `pkg/sk/lib`, run tests with `BLOOD_DEV_JIT=0`.
