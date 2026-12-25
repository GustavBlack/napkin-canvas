# The command line

One program, `napkin`, does everything: it is the Mac app, the server, the bridge for agents and a set of commands for files. `napkin <command> --help` lists every option.

On a Mac [the installer](../README.md#get-it-running) links it into `~/.local/bin`. If you took the app from the zip, make the link yourself: `mkdir -p ~/.local/bin && ln -s "/Applications/Napkin Canvas.app/Contents/MacOS/napkin" ~/.local/bin/napkin`. On Linux you [build it](../README.md#building-it-yourself).

- [Commands](#commands)
- [Examples](#examples)
- [PDF export](#pdf-export)
- [Environment variables](#environment-variables)

## Commands

| Command | What it does |
|---|---|
| `napkin open [DIR]` | Opens a folder of artboards in the app and starts the server for agents. Without `DIR` it opens the home screen, which lists your boards. `napkin open .` opens the current folder. `DIR` can also be the name of a board on `napkin boards`. Options: `--project`, `--host`, `--port` (default `4318`), `--data-dir` (default `<DIR>/.canvas-data`), `--light`, `--dark`. |
| `napkin serve [DIR]` | Runs the server without a window (HTTP and SSE), watches `DIR` if you give one, and prints the address and how to connect agents. It takes the same `--project`, `--host`, `--port` and `--data-dir`. For servers on a network there are `--token`, `--allow-insecure-no-auth`, `--allowed-origin` and `--public-url`: see [deploy/README.md](../deploy/README.md). |
| `napkin boards` | Lists the boards you have opened, the last one first, with their folders. `--scan [DIR]` finds boards that are already on disk (in your home folder if you name none). `--forget FOLDER` and `--prune` take boards off the list and do not touch their folders. `--json`. |
| `napkin mcp` | Connects an agent to a running server over MCP. Options: `--url`, `--agent`, `--token`. Only JSON-RPC goes to stdout, logs go to stderr. See [Connecting agents](MCP.md). |
| `napkin shot FILE` | Draws an artboard as a PNG. Options: `-o`, `--width`, `--height`, `--scale` (0.1 to 4), `--selector` (only this element), `--json`. |
| `napkin pdf INPUTS... -o OUT` | Writes `.html` files and folders as one PDF. Folders are read in natural order (`2` before `10`), and each page has the size of its artboard. Options: `--width`, `--height`, `--compression original\|lossless\|share`, `--json`. |
| `napkin inspect FILE` | Prints JSON for every element: tag, selector, box, computed styles, text, line and byte positions, and also `overflows` and `netFailures`. `--selector` picks elements, `--x` with `--y` asks what is at a point, `--limit` (default 100) sets how many. `--tree` prints a short outline, `--max-depth` limits it. |
| `napkin patch FILE --selector CSS` | Changes one element in the file: `--text`, `--style K=V` (can be repeated; `K=` removes it), `--nudge DX,DY`, `--resize W,H` (`640,` or `,360` for one side), `--hide`, `--show` or `--delete`. `--dry-run` only shows the change. `--json`. |
| `napkin api OP [JSON]` | Calls one operation of the server and prints the answer. The JSON can be written on the line, read from stdin (`-`) or from a file (`@file.json`). Names of MCP tools such as `board_get` work too. `--fields` prints what the operation takes and needs no server. |
| `napkin bench` | Measures the engine: see [Benchmarks](BENCHMARKS.md). |

`shot`, `pdf`, `inspect` and `patch` work on files directly and need no server. Everything except the window also runs on Linux.

An error prints `error: …` to stderr and ends with code 1. A wrong option ends with code 2. `napkin api` ends with code 1 when the server answers with an error.

## Examples

`patch` changes files, so work on a copy of the examples:

```bash
cp -R examples my-examples

# One slide as a PNG, then only its title at twice the size
napkin shot my-examples/demo-deck/01-cover.html -o cover.png
napkin shot my-examples/demo-deck/01-cover.html --selector .hero-title --scale 2 -o title.png

# All slides as one PDF
napkin pdf my-examples/demo-deck -o deck.pdf

# What was laid out, what is at a point, and the outline
napkin inspect my-examples/demo-deck/02-overview.html --selector .step-card
napkin inspect my-examples/demo-deck/02-overview.html --x 960 --y 540
napkin inspect my-examples/demo-deck/02-overview.html --tree

# Change one element: first only show it, then do it
napkin patch my-examples/demo-deck/01-cover.html --selector .hero-title --text "Design with your eye" --dry-run
napkin patch my-examples/demo-deck/01-cover.html --selector .hero-title --style color=#ff5a1f --nudge 0,-12
```

`patch` prints the lines it changed. These are the answers of the last two commands:

```text
would patch 01-cover.html:116  bytes 2789..2841 -> 2789..2809
-  116 |         <h1 class="hero-title">The canvas for people who design by directing agents</h1>
+  116 |         <h1 class="hero-title">Design with your eye</h1>

patched 01-cover.html:116  bytes 2788..2788 -> 2788..2846
-  116 |         <h1 class="hero-title">The canvas for people who design by directing agents</h1>
+  116 |         <h1 class="hero-title" style="color: #ff5a1f; transform: translate(0px, -12px);">The canvas for people who design by directing agents</h1>
revision 2bcf2366a6c2 -> 98eaa004ff52
```

`napkin boards` prints a list like this one:

```text
$ napkin boards
2 boards, most recently opened first

  pitch-deck   12 artboards · opened 2 hours ago
  ~/Documents/acme/pitch-deck

  roadmap      4 artboards · opened yesterday
  ~/work/roadmap

Open one:   napkin open <folder>   (or by name: napkin open "pitch-deck")
This list:  ~/.napkin/boards.json
```

## PDF export

There are several ways to export a PDF, and all of them use the same writer, [`pdfw`](../pkg/pdfw):

- in the app: the **PDF** button or `Cmd+E`
- in the browser: the **PDF** button
- `napkin pdf --compression MODE`
- the MCP tool `export_pdf`
- `POST /api/export.pdf` with `compression`, or `GET /export/{project}/{file}.pdf?compression=MODE[&cardIds=...]`

What you get:

- **Shapes and text stay sharp.** Text, shapes, borders, gradients, SVG, clips, masks, opacity and blend modes are drawn in the PDF and are sharp at any size. PDF has no way to describe blurred shadows, `filter`, `backdrop-filter`, SVG noise and colour emoji. These become pictures, at about 150 dpi of the page. Text under a filter can still be selected.
- **Text can be copied as it was written.** This includes ligatures, Arabic, Chinese and emoji, and characters that a font changes by context (`10-20` in Inter).
- **Fonts are in the file,** but only the glyphs that the pages use.
- **Links work:** `http(s)`, `mailto` and `tel`.
- **Files are small.** The four slides of `examples/demo-deck` take 121 KB on a Mac, where the system font is in the file. A photo or logo that is on every page is stored once.
- **JPEG files are not changed.** `original` and `lossless` put the file itself into the PDF, also when its EXIF data says to turn it. The exception is a JPEG in CMYK or with a colour profile that PDF cannot hold: it is stored as the pixels you see.
- **Large decks work.** `original` goes to disk page by page, and files of more than 2 GB are valid.

| Mode | What it does |
|---|---|
| `original` (default) | JPEG files as they are. Other photos (a PNG or WebP without transparency) become JPEG at quality 90 with full colour. Everything else is exact: logos, drawings, screenshots, small pictures and all that is partly transparent. |
| `lossless` | Every pixel of every picture is exact, and JPEG files stay as they are. The rest is packed harder, so the file is usually a few percent smaller than `original`. With photos in PNG or WebP it is larger. Pictures with 16 bits a colour are stored with 8, as they are shown. Files of more than 1 GB are not packed further. |
| `share` | For sending. Photos larger than 2880×1620 are scaled down to fit, and photos become JPEG at quality 86 when that is smaller. QR codes, line art, small pictures and transparency are not changed. Files of more than 4 GB are refused with a message: export fewer slides at a time. |

## Environment variables

An option on the command line wins over the variable.

| Variable | Used by | What it sets |
|---|---|---|
| `NAPKIN_URL` | `mcp`, `api` | The address of the server, `http://127.0.0.1:4318` if not set |
| `NAPKIN_AGENT` | `mcp`, `api` | The agent's name on the board |
| `NAPKIN_TOKEN` | `serve`, `mcp`, `api` | The token of a server that asks for one |
| `NAPKIN_PROJECT` | `serve`, `mcp`, `api` | The board, `default` if not set |
| `NAPKIN_HOST`, `NAPKIN_PORT`, `NAPKIN_DATA_DIR` | `serve` | Same as `--host`, `--port`, `--data-dir` |
| `NAPKIN_ALLOW_INSECURE_NO_AUTH`, `NAPKIN_ALLOWED_ORIGINS`, `NAPKIN_PUBLIC_URL` | `serve` | For servers on a network: see [deploy/README.md](../deploy/README.md) |
| `NAPKIN_HOME` | all | The folder of the boards list and its pictures, `~/.napkin` if not set |
| `NAPKIN_LOG` | `open`, `serve` | The lines with `INFO` on stderr: they are shown unless this is `warn`, `error` or `off` |
| `NAPKIN_GPU` | `open` | `cpu` draws the window without the graphics card, to find out whether a fault comes from it |
