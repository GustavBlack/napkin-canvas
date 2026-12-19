# Contributing

Thanks for looking. Bug reports, rendering mismatches and pull requests are all welcome.

## Build and test

You need Rust 1.96 or newer. The native app builds on macOS (Apple Silicon); every headless
command also builds on Linux.

```bash
cargo fmt --check && cargo check --workspace && cargo test --workspace
```

The first build downloads or compiles Skia and takes a few minutes.

On Linux, build without the app:

```bash
cargo build -p canvas-cli --no-default-features
```

Smoke-test the headless path before opening a pull request:

```bash
cargo run -p canvas-cli -- shot examples/demo-deck/01-cover.html -o /tmp/cover.png
cargo run -p canvas-cli -- pdf examples/demo-deck -o /tmp/demo-deck.pdf
cargo run -p canvas-cli -- inspect examples/demo-deck/02-overview.html
```

## Two rules that reviews enforce

1. **Crate boundaries stay strict.** `canvas-model` has no GUI, Skia or Blitz dependency.
   [ARCHITECTURE.md](ARCHITECTURE.md) lists what each crate owns.
2. **Write-back stays lossless.** Editing an element's text or inline style must change only
   those bytes. A patch that reformats unrelated HTML is a bug, and the `canvas-html` tests
   check for one-line diffs.

## Reporting a rendering bug

Artboards are laid out by [Blitz](https://github.com/DioxusLabs/blitz), not by a browser, so
some CSS renders differently or not at all. A useful report has:

- the smallest `.html` file that shows the problem,
- the output of `napkin shot FILE -o out.png`,
- what a browser draws for the same file.

If the cause is in Blitz, Stylo, Taffy or Parley, we will help you take it upstream.

## Pull requests

- Keep one change per pull request and say what you tested.
- Add a test when you fix a bug.
- Report security problems privately: see [SECURITY.md](SECURITY.md).

By contributing you agree that your work is released under the [MIT licence](LICENSE).
