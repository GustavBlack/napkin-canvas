# Napkin Canvas

Napkin Canvas is a Mac app that shows you the designs your coding agent makes. The agent writes slides, web pages and app screens as plain HTML files into a folder. The app lays all of them out on one large board and draws a file again each time it is saved. You look, point at what should change, and the agent changes it.

https://github.com/user-attachments/assets/d8eee789-0069-424f-a1ff-cf5ac0180a3f

<sub>The film: why this project exists and what it does, in two minutes, with sound ([video file](docs/napkin-canvas.mp4)). The speeds and sizes in it are measured against Chromium and against our own Rust version, not against Paper ([benchmarks](docs/BENCHMARKS.md)). Where you see the app, it is a recording, and some of it is sped up.</sub>

**If you are an agent:** [For agents](#for-agents) is the short way to start. To change the code of this project, read [AGENTS.md](AGENTS.md).

## How it looks

This is a board with six designs for a made-up tide forecast app ([`examples/tideline`](examples/tideline)). Claude Opus 5.6 made them from a brief of one paragraph. Its cursor is on the card it is checking.

![Six designs on one board](docs/tideline-board.png)

Each design is one `.html` file. The pictures below were drawn by `napkin shot`, without a browser. The curves, maps and icons are SVG inside the HTML.

<p>
  <img src="docs/samples/tideline-01-brand.png" width="49%" alt="Tideline brand board: wordmark, colours, type and icons">
  <img src="docs/samples/tideline-05-pitch.png" width="49%" alt="Tideline pitch cover: a beach from above with timed tide lines">
</p>
<p>
  <img src="docs/samples/tideline-02-landing.png" width="43%" alt="Tideline landing page: one day of tide, drawn edge to edge">
  <img src="docs/samples/tideline-03-app-today.png" width="12.5%" alt="Tideline phone screen: today's tide curve and conditions">
  <img src="docs/samples/tideline-04-app-spot.png" width="12.5%" alt="Tideline phone screen: one surf spot with a depth chart">
  <img src="docs/samples/tideline-06-social.png" width="21.5%" alt="Tideline social card: a swimmer at sunrise">
</p>

A second example, [`examples/demo-deck`](examples/demo-deck), has four slides about Napkin Canvas that share one style sheet.

<p>
  <img src="docs/samples/deck-01-cover.png" width="24%" alt="Demo deck: cover">
  <img src="docs/samples/deck-02-overview.png" width="24%" alt="Demo deck: how you work with it">
  <img src="docs/samples/deck-03-agents.png" width="24%" alt="Demo deck: many agents, one board">
  <img src="docs/samples/deck-04-features.png" width="24%" alt="Demo deck: what you can do">
</p>

## Why it exists

I used [Paper](https://paper.design), a design tool a bit like Figma that agents can use through MCP, on its plan for $20 a month. Mostly it was for presentations: an agent makes the slides, and I change some words. For me, with 20 to 50 slides in 4K, it became slow and froze. I got tired of that and wrote my own canvas in Rust, without Chromium.

Then I found that it did not draw everything in HTML and CSS: of the 18,184 [browser tests](https://web-platform-tests.org) that we count, the Rust version passes 61%. When the programming language [Blood](https://blood-lang.org) appeared, the whole program was written again in it, this time with an engine of its own. The Blood version passes 98% of the same tests, and it is the one you find here.

## Who it is for

It is for people who already use a coding agent (Claude Code, Codex, OpenCode, Cursor or another one) and want to see and direct its designs. You know what looks right when you see it, but you do not want to draw it yourself.

If you like to draw designs by hand, a design tool will suit you better. The drawing tools here are for notes and marks on the work.

## How you work with it

1. **Ask.** Tell your agent what to make. Each `.html` file it writes appears on the board as one design, called an artboard. Ask for five variants and you see five, side by side.
2. **Look and point.** Double-click an artboard, click an element, press `M` and type `@agent make this two lines`. The agent gets the note with the file and the line. It can also ask what you have selected, so "make this bigger" means the thing you clicked.
3. **Fix small things yourself.** Type over a text, move a box, change its size. Only those bytes of the file change, so the agent goes on from your version and `git diff` stays short.

Several agents can work on one board. Each has a cursor with its name, and an agent can reserve an artboard so that the others leave it alone.

The files are the design. There is no document format of our own and no cloud: a board is a folder that you can copy, commit and share. [Using the board](docs/BOARD.md) describes the home screen, all tools and shortcuts, and editing.

## Get it running

You need a Mac with Apple Silicon and macOS 15 or later. Paste this line into the Terminal:

```bash
curl -fsSL https://raw.githubusercontent.com/rassul-red/napkin-canvas/main/install.sh | sh
```

[The script](install.sh) downloads the newest release, checks that it arrived whole, puts the app into `/Applications` (or `~/Applications`, if you may not write there) and links the command `napkin` into `~/.local/bin`. Run the same line again to update.

The app starts on the home screen, which shows your boards. On the first start you can open an example deck there.

![The home screen: every board is a card with a picture of its artboards](docs/home-screen.png)

To remove it: `rm -rf "/Applications/Napkin Canvas.app" ~/.local/bin/napkin ~/.napkin`. The last one is the list of your boards; the boards themselves stay in their folders.

### With the zip

You can also download the zip from the [releases page](https://github.com/rassul-red/napkin-canvas/releases/latest), unpack it and drag the app into Applications. macOS then refuses to open it the first time and says that Apple could not verify it. The reason: this project has no Apple developer account, so Apple has not checked the app. If you want to open it anyway:

1. Open the app once and click **Done** in the warning.
2. In System Settings, under **Privacy & Security**, scroll down to the line about Napkin Canvas and click **Open Anyway**.

The line for the Terminal does not lead to this warning, because macOS checks only what a browser or a similar app has downloaded. It is the same app, and Apple has not checked it there either.

### Building it yourself

You need the Xcode command line tools and [Blood](https://blood-lang.org) 0.0.19, the language the program is written in.

```bash
git clone https://github.com/rassul-red/napkin-canvas && cd napkin-canvas

# Blood, once
curl -fsSL -o blood-install.sh https://github.com/anomalyco/blood/raw/HEAD/tools/install/install.sh
sh blood-install.sh --version 0.0.19

scripts/build-app.sh                                   # writes target/Napkin Canvas.app
cp -R "target/Napkin Canvas.app" /Applications/        # if you want to keep it
```

`scripts/build.sh` builds only the program, `target/release/napkin`, on a Mac or on Linux.

### In a terminal

The app is one program, `napkin`, with an icon. The same program works in a terminal. The examples are in this repository:

```bash
cp -R examples my-examples                             # a copy, because the app and `patch` change files

napkin open my-examples/tideline                       # a folder as a board, in the app
napkin shot my-examples/demo-deck/01-cover.html -o cover.png
napkin pdf my-examples/demo-deck -o deck.pdf
napkin inspect my-examples/demo-deck/02-overview.html --selector .step-card
napkin patch my-examples/demo-deck/01-cover.html --selector .hero-title --text "Design with your eye"
```

`shot`, `pdf`, `inspect` and `patch` need no window and no server. They also run on Linux. [The command line](docs/CLI.md) lists all commands and explains PDF export.

## Connect an agent

On the home screen, press **Copy for any agent** and paste the text into your agent's chat. The agent then adds Napkin Canvas to its own settings.

To do it yourself, add a local MCP server with the command `napkin mcp`. For example:

```bash
claude mcp add napkin -- napkin mcp --agent Claude     # Claude Code
codex mcp add napkin -- napkin mcp --agent Codex       # Codex
```

The app, or `napkin serve DIR` without a window, has to be running. [Connecting agents](docs/MCP.md) has the settings for other agents, the list of tools, how several agents share a board, and the HTTP API for scripts.

The program can also run on a Linux server and show the board in a browser on any computer, tablet or phone. [deploy/README.md](deploy/README.md) explains how.

## For agents

This section is written for the agent. If someone asked you to make slides, pages or screens with Napkin Canvas, this is enough to start.

**The idea.** You do not draw on the board through an API. You write normal `.html` files into the board's folder with your own file tools. Each file shows up as an artboard, usually well under a second after you save it.

**Find the board.** `napkin boards` lists the boards on this machine and their folders. The app serves the open board at `http://127.0.0.1:4318` unless the person names another port. If nothing is running, start it with `napkin serve DIR` (no window) or `napkin open DIR`.

**The loop.** Every step works through MCP or in the shell.

| Step | MCP tool | Shell |
|---|---|---|
| 1. Say who you are | `agent_join` | `napkin api agent.join '{}' --agent NAME` |
| 2. Write or edit a file | your own file tools | your own file tools |
| 3. Check the layout | `artboard_inspect` | `napkin inspect FILE --selector .title` |
| 4. Look at it | `artboard_shot` | `napkin shot FILE -o shot.png` |
| 5. Wait to be told what to change | `mention_wait` | `napkin api mention.wait '{"seconds": 100}' --agent NAME` |
| 6. Change one element | `artboard_patch`, then `mention_reply` | `napkin patch FILE --selector .title --text "…"` |

Do step 4 after every visual change, before you say you are done. Step 3 returns `overflows` (content that is cut off or spills out) and `netFailures` (files that did not load). Both should be empty.

**An artboard file** is a normal HTML document. It is laid out at 1920×1080 unless it names another size:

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

**What goes wrong most often**

- **No JavaScript runs.** A chart has to be inline SVG, or a picture you made before.
- **Nothing is loaded from the web.** A Google Fonts link or a remote picture is not drawn and is listed in `netFailures`. Use `font_install` for fonts, and save pictures next to the file.
- **It is not Chrome.** Look at the screenshot and do not assume. [What looks different](docs/DIFFERENCES.md) lists what is known.
- **Save one file, then look.** Check that its card is on the board and look at a screenshot before you start the next one. If the card is missing after a few seconds, do not save again: read `board_get` and say what you see.
- **Name a card by its code or its file.** Tools take `cardId`: the code on the card (`1A`), the file name (`02-landing.html`) or the id. `agent_claim` and `agent_release` call this field `targetId`.
- **Long answers are cut, and say so.** `artboard_inspect` on a whole artboard returns the first 40 elements without their styles, and `fonts_list` the first 60 families. A cut answer has `truncated: true`, the `total` and a `hint`. Ask with `selector`, `query` or `limit`, or use `artboard_tree` for an outline. For a first look, `artboard_shot` with `scale: 0.5` is enough.
- **Use one name.** Pass the same `agent` name on every call. The person tags you with it (`@Codex`). `@agent` means any agent, and the first to take the note keeps it.
- **On a shared board, claim before you edit and release after.** Never edit a file that another agent has claimed. If `artboard_patch` says the revision is stale, someone else changed the file: inspect it again, then retry.
- **MCP is optional.** The 36 tool definitions take about 16,000 tokens of context. Everything also works through `napkin api`, `shot`, `inspect` and `patch`. `napkin api OP --fields` prints what an operation takes.

**The skill.** [`skills/napkin-canvas/SKILL.md`](skills/napkin-canvas/SKILL.md) is the longer version: every tool, and what HTML and CSS can be drawn. Copy the folder to where your agent keeps its skills, for example `cp -R skills/napkin-canvas ~/.claude/skills/`, or just read the file.

## How fast it is

An agent makes many artboards and looks at its work after every change, so the board has to stay quick when it is full. Some design tools draw with a browser engine. [Paper](https://paper.design) is one: Paper Desktop 0.5.20 is an Electron app with Chromium 152 inside. So we measured Napkin Canvas against Chromium itself, on the same slides. Paper was not measured:

| | Napkin Canvas | Chromium 159 |
|---|---:|---:|
| Pan and zoom, 20 slides, mean time of a frame | 1.3 ms | 4.9 ms |
| Pan and zoom, 200 slides, mean time of a frame | 1.5 ms | 8.3 ms |
| Screenshot, with starting the program | 49 ms | 866 ms |
| Screenshot of a slide that is already loaded | 9.5 ms | 89 ms |
| New drawing after a file changed | 0.5 ms | 17.8 ms |
| PDF of 20 slides | 96 ms | 4,080 ms |
| Memory with 200 slides | 243 MB | 1,307 MB |

Read these numbers with care:

- They come from one run on 24 December 2026, on an Apple M2 Pro with 32 GB. Other programs were open: the load was 4.4 to 5.2 on 10 cores.
- Frames are measured in different ways. For Chromium it is the time between two animation frames, which does not show parts that are still blurry. Napkin Canvas waits until the graphics card has finished each frame.
- The memory is that of `napkin bench`, which has no window, beside the sum of all processes of Chromium, which counts shared memory more than once. The app with an open window takes about 270 MB.
- After a save the app first waits until nothing has been written for 35 ms. This wait is not in the 0.5 ms.
- The right column is Chromium 159 alone, not Paper. Paper has an older Chromium (152) and code of its own on top, so these numbers do not say how fast Paper is.

[Benchmarks](docs/BENCHMARKS.md) has all rows, the method, and how to run it yourself.

## What is inside

Napkin Canvas is written in [Blood](https://blood-lang.org), from the HTML parser to the PDF writer. There is no browser engine in it and no JavaScript engine. The app is one file of 14 MB.

The program has about 164,000 lines in 30 packages, and 956 tests. Agents wrote it under my direction. From the first commit of the rewrite (`7a78315`, 23 December 2026) to the finished code (`647dc91`) it took 36 hours and 42 minutes, and fixes have followed since.

The Rust version, under the tag `rust-last`, used libraries by others for the work in this table, above all Blitz for HTML and CSS and Skia for drawing. Now our own folders in [`pkg/`](pkg) do it:

| Folder | What it does | Lines | In the Rust version |
|---|---|---:|---|
| `dom`, `css`, `layout`, `vg`, `paint` | read HTML, CSS and SVG, and place and draw what is in them | 59,000 | Blitz, with html5ever, Stylo, Taffy and usvg |
| `ras`, `gpu`, with `gfx`, `shot` | draw on the processor and, with Metal, on the graphics card | 23,400 | Skia |
| `ot`, `txt`, with `fonts`, `fontfiles`, `breaks` | read and find fonts, shape letters, break and lay out lines | 22,800 | Parley, with HarfRust and Fontique; Skia to draw the letters |
| `pdfw` | writes PDFs with real text and small font subsets | 5,100 | Skia's PDF writer |
| `pix` | reads PNG, JPEG, WebP, GIF, BMP and ICO, writes PNG and JPEG | 2,900 | the Rust crate `image`, and Skia |
| `mac` | window, keyboard, trackpad, menus, clipboard, and the calls to Metal | 3,600 | winit, objc2, arboard and rfd |

Tests and generated tables are not counted in any of the line numbers.

What is not our own work:

- Much of it is translated from other projects and not invented here: Skia, HarfBuzz, FreeType, ICU and libjpeg-turbo. [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) names each part and its licence.
- Blood brings its standard library and four packages that we use: `image` (the usual PNG, JPEG, WebP, GIF and BMP files; `pix` adds ICO, damaged files, colour profiles and the JPEG writer), `brotli` (for WOFF2 fonts), `watch` and `walk` (changes in folders).
- macOS gives the window (AppKit) and the graphics card (Metal). The system's `curl` makes HTTPS requests.
- Three parts of the program are not in Blood: one C file of 97 lines ([`shared.c`](pkg/sk/native/shared.c)) for memory and for numbers that threads share, the programs for the graphics card in Metal's language, and the page for the browser in JavaScript.

[ARCHITECTURE.md](ARCHITECTURE.md) describes every package and how a page is drawn.

### The Rust version and the Blood version

Both were measured in turns on the same Mac, without Chromium, so the Blood numbers differ a little from those above. Bold marks where the Rust version is better.

| | Rust version | Blood version |
|---|---:|---:|
| Web Platform Tests passed, of 18,184 | 11,059 | 17,880 |
| Screenshot, with starting the program | 95 ms | 49 ms |
| Screenshot of a slide that is already loaded | 11.7 ms | 9.8 ms |
| New drawing after a file changed | 1.40 ms | 0.51 ms |
| Changing a text in an open page | **0.12 ms** | 0.13 ms |
| PDF of 20 slides | 305 ms, 722 KB | 98 ms, 174 KB |
| Pan and zoom, 200 slides, mean time of a frame | 2.4 ms | 1.5 ms |
| Memory with 200 slides | 349 MB | 242 MB |
| Size of the program | 37.7 MB | 14.1 MB |
| Lines of our own code | 46,000 | 164,000 |

The Rust version is a little faster at changing a text in an open page. It also has far less code of our own, but only because Blitz and Skia did much of the work: the two line counts cannot be compared directly. [Benchmarks](docs/BENCHMARKS.md#compared-with-the-rust-version) has all rows.

## Limits

- **No JavaScript in artboards.** What a script would draw is missing. Animations do not run: a page shows the state they end in.
- **It is not Chrome.** The engine is our own and young. It passes 17,880 of the 18,184 tests (98%) that we count from [Web Platform Tests](https://web-platform-tests.org). [What looks different](docs/DIFFERENCES.md) lists what you can still notice. If a design has to match Chrome exactly, check it in Chrome.
- **The app is for Macs with Apple Silicon and macOS 15 or later only.** Linux has the commands and the server. Other systems can use the board in a browser.
- **Apple has not checked the app.** There is no Apple developer account behind it, so it is not notarized. macOS refuses a copy from a browser until you [allow it](#with-the-zip).
- **It is young.** This is version 0.1. The HTTP API, the tool names and `board.json` can still change. The green window button (full screen) and sleep and wake have not been tried by hand since the rewrite in Blood.
- **You need your own coding agent.** The app does not contain one.

## More to read

| Page | What is in it |
|---|---|
| [Using the board](docs/BOARD.md) | Home screen, tools, shortcuts, editing, what happens when a save fails |
| [The command line](docs/CLI.md) | All commands, PDF export, environment variables |
| [Connecting agents](docs/MCP.md) | MCP settings, all tools, several agents on one board, HTTP API |
| [Benchmarks](docs/BENCHMARKS.md) | All numbers and how they were measured |
| [What looks different](docs/DIFFERENCES.md) | Compared with Chrome and with the first version |
| [Architecture](ARCHITECTURE.md) | The packages and how a page is drawn |
| [Running it on a server](deploy/README.md) | Docker, Tailscale, HTTPS, systemd |

## Contributing

Bug reports, pages that are drawn wrong, and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build and test. Please report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## License

[MIT](LICENSE). [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) lists the work of others and its licences.
