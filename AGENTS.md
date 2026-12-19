# Napkin Canvas Agent Guide

Native Rust + Metal/Skia HTML/CSS/SVG infinite design canvas for humans and multi-agent swarms.

- Always put `$HOME/.cargo/bin` on `PATH` when invoking `cargo` / `rustc`.
- Before finishing any change: `cargo fmt --check && cargo check --workspace && cargo test --workspace`.
- Keep crate boundaries strict (see `ARCHITECTURE.md`): `canvas-model` must stay pure Rust with zero GUI/Skia/Blitz dependencies.
- Preserve lossless surgical byte-range writeback in `canvas-html`: editing text or inline style on an artboard must never reformat unrelated HTML.
- Headless CLI verification:
  - `cargo run -p canvas-cli -- shot examples/demo-deck/01-cover.html -o /tmp/cover.png`
  - `cargo run -p canvas-cli -- pdf examples/demo-deck -o /tmp/demo-deck.pdf`
  - `cargo run -p canvas-cli -- inspect examples/demo-deck/02-overview.html`
