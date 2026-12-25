# Contributing

Thanks for looking. Bug reports, rendering mismatches and pull requests are all welcome.

## Build and test

You need [Blood](https://blood-lang.org), in the version `workspace.blood` names, and a C compiler
(the Xcode command line tools, or `clang` on Linux). The
native app builds on macOS (Apple Silicon); every headless command also builds on Linux.

```bash
curl -fsSL -o blood-install.sh https://github.com/anomalyco/blood/raw/HEAD/tools/install/install.sh
sh blood-install.sh --version 0.0.19
export PATH="$HOME/.blood/bin:$PATH"

blood pkg fetch                 # the packages of the standard distribution
blood check && scripts/test.sh
scripts/build.sh                # target/release/napkin
```

Smoke-test the headless path before opening a pull request:

```bash
target/release/napkin shot examples/demo-deck/01-cover.html -o /tmp/cover.png
target/release/napkin pdf examples/demo-deck -o /tmp/demo-deck.pdf
target/release/napkin inspect examples/demo-deck/02-overview.html
```

`scripts/test.sh NAME` runs the tests of one package. [AGENTS.md](AGENTS.md) says where things live, how to try the app without
touching your own boards, and what is easy to get wrong. It is written for coding agents and is just as useful for people.

## Two rules that reviews enforce

1. **Package boundaries stay strict.** `model` has no drawing, engine or foreign code in it.
   [ARCHITECTURE.md](ARCHITECTURE.md) lists what each package owns.
2. **Write-back stays lossless.** Editing an element's text or inline style must change only
   those bytes. A patch that reformats unrelated HTML is a bug, and the `src` tests check for
   one-line diffs.

## Reporting a rendering bug

Artboards are laid out by an engine of our own (`pkg/dom`, `css`, `txt`, `layout`, `vg`, `paint`), and
the aim is what Chrome draws. A useful report has:

- the smallest `.html` file that shows the problem,
- the output of `napkin shot FILE -o out.png`,
- what Chrome draws for the same file (`tools/chrome_ref.py FILE --png chrome.png`).

[docs/DIFFERENCES.md](docs/DIFFERENCES.md) lists what is known already.

A fix in the engine should name the rule in the specification it follows. `tools/wpt.py` runs the
reference tests of Web Platform Tests, and a change should not lower its totals.

## Pull requests

- Keep one change per pull request and say what you tested.
- Add a test when you fix a bug.
- When you translate code or take data from another project, say so in the package's `LICENSE-THIRD-PARTY` and in
  [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
- Report security problems privately: see [SECURITY.md](SECURITY.md).

## Releases

1. Set the version in `pkg/napkin/main.blood`, `pkg/server/routes.blood` and `pkg/mcp/server.blood`; a test compares them.
2. Try it: `scripts/release.sh`, then `NAPKIN_DOWNLOAD="$PWD/target/release-files" NAPKIN_APP_DIR=/tmp/apps NAPKIN_BIN_DIR=/tmp/bin sh install.sh`
   with an empty folder `/tmp/apps`.
3. Push a tag, `v` and the version. [`release.yml`](.github/workflows/release.yml) builds the files on GitHub and makes a draft release.
   If the message of the commit has `[skip ci]` in it, GitHub ignores the tag: start it with `gh workflow run release.yml --ref v1.2.3`.
4. Write the notes and publish the draft as the latest release, not as a pre-release: `install.sh` takes the latest one.

Without GitHub's Mac: `gh release create v1.2.3 --draft --verify-tag target/release-files/* install.sh`.

By contributing you agree that your work is released under the [MIT licence](LICENSE).
