# Benchmarks

- [Compared with Chromium](#compared-with-chromium)
- [How to read the numbers](#how-to-read-the-numbers)
- [Compared with the Rust version](#compared-with-the-rust-version)
- [In the app](#in-the-app)
- [Run it yourself](#run-it-yourself)
- [What `napkin bench` measures](#what-napkin-bench-measures)

## Compared with Chromium

[`scripts/bench_vs_chromium.py`](../scripts/bench_vs_chromium.py) gives the same slides to both engines. The slides are the four of `examples/demo-deck`, repeated to 20, 50, 100 and 200.

Measured on 24 December 2026 on an Apple M2 Pro (10 cores, 32 GB, macOS 26.5.1), with a release build of commit `246e844` and the installed Chrome 159, without a window, driven by Playwright. Both drew on the graphics card through Metal.

| | Napkin Canvas | Chromium | Ratio |
|---|---:|---:|---:|
| Pan and zoom, 20 slides (mean, p99) | 1.32 ms, 4.00 ms | 4.93 ms, 10.6 ms | 3.7 |
| Pan and zoom, 50 slides (mean, p99) | 1.53 ms, 4.42 ms | 5.64 ms, 18.2 ms | 3.7 |
| Pan and zoom, 100 slides (mean, p99) | 1.30 ms, 3.29 ms | 6.87 ms, 13.1 ms | 5.3 |
| Pan and zoom, 200 slides (mean, p99) | 1.50 ms, 4.82 ms | 8.34 ms, 48.9 ms | 5.5 |
| Screenshot 1920×1080, with program start (median of 5) | 49.2 ms | 866 ms | 17.6 |
| Screenshot 1920×1080 of a loaded slide (mean) | 9.46 ms | 89.5 ms | 9.5 |
| New drawing after a file changed (median) | 0.50 ms | 17.8 ms | 35.7 |
| PDF of 20 slides, with program start (median of 5) | 95.8 ms | 4,080 ms | 42.6 |
| Size of that PDF | 174 KB | 6,107 KB | 35.0 |
| Memory at most, 20 slides | 81 MB | 837 MB | 10.3 |
| Memory at most, 50 slides | 117 MB | 918 MB | 7.8 |
| Memory at most, 100 slides | 159 MB | 1,038 MB | 6.5 |
| Memory at most, 200 slides | 243 MB | 1,307 MB | 5.4 |

The ratio in the last column is that of the means or medians. Two more numbers have nothing beside them in Chromium: reading and laying out one slide takes 0.45 ms (median), and finding the element at a point takes 6.9 µs (median).

## How to read the numbers

- **It is one run on a Mac in use.** The load average was 5.2 before it and 4.4 after it. The script ran twice, and the table shows the run with the lower load. In the other run every mean and median was within 15% of these, except one: Chromium's frame with 20 slides took 7.15 ms there and 4.93 ms here. The p99 values differ more, up to 86%. So do not take single milliseconds too exactly.
- **Frames are measured in different ways.** Chromium's number is the time between two animation frames with its frame limit off. It does not show parts of the page that are still blurry during a zoom. Napkin Canvas draws the board into a texture of 1440×900 and waits until the graphics card has finished each frame.
- **Memory is counted in different ways.** For Napkin Canvas it is the most that `napkin bench` took, one process without a window. For Chromium it is the sum of all its processes, which counts what they share more than once and so makes it look somewhat larger. Each further slide costs Napkin Canvas about 0.9 MB and Chromium about 2.6 MB: sharp pixels are kept for what is on the screen, and every other slide keeps a small picture.
- **The screenshot with program start** begins with files that the system has read before: one run before the five is thrown away. Chromium's time also contains the start of Playwright. Starting the browser alone took 241 ms, and loading and drawing the page another 241 ms.
- **"After a file changed"** means that the whole file is read, laid out and recorded again. For Chromium it is a reload of the frame with the page. The time the app waits for a file to settle after a save (35 ms) is not in it. When only a text changes in a page that is open, Chromium needs 0.2 ms.
- **The PDFs are not quite the same thing.** Napkin Canvas writes one file with 20 pages. Chromium writes 20 files with one page each, and their sizes are added.
- **Only Chromium was measured, not Paper.** [Paper](https://paper.design) is a design tool that runs on Chromium: Paper Desktop 0.5.20 is an Electron app (Electron 44.9.3) with Chromium 152 inside. That is why Chromium is the comparison here. But we measured Chromium 159, without Paper's own code, so no number on this page says how fast Paper is.

## Compared with the Rust version

The first version of Napkin Canvas was written in Rust, with Blitz for HTML and CSS and Skia for drawing. It is under the tag `rust-last`. Both programs ran the same script on the same slides, without Chromium, on 24 December 2026: Blood, Rust, Blood, Rust, one after the other, with a load of 5.2 to 6.1. An earlier series was thrown away because a video was being encoded at the same time.

The Rust program was built from commit `84533d5`, one before `rust-last`. The two differ in one sentence of text. The numbers are the middle of the two rounds of each program. The factor is Rust divided by Blood, so above 1 the Blood version needs less. Bold marks where the Rust version is better.

| | Rust | Blood | Factor |
|---|---:|---:|---:|
| Screenshot 1920×1080, with program start (median of 5) | 95.0 ms | 49.0 ms | 1.94 |
| Screenshot 1920×1080 of a loaded slide (mean) | 11.7 ms | 9.75 ms | 1.20 |
| Screenshot at half size of a loaded slide (mean) | 4.07 ms | 2.87 ms | 1.42 |
| Size of a screenshot file, mean of 12 | **276 KB** | 278 KB | 0.99 |
| New drawing after a file changed (median) | 1.40 ms | 0.51 ms | 2.75 |
| Changing a text in an open page, without reading the file again (median) | **0.121 ms** | 0.132 ms | 0.92 |
| Reading and laying out a slide (median) | 1.26 ms | 0.42 ms | 2.98 |
| The same for the first slide, which reads the fonts | 43.0 ms | 2.92 ms | 14.70 |
| Recording the drawing of a slide (median) | 0.107 ms | 0.060 ms | 1.78 |
| Finding the element at a point (median) | 18.8 µs | 8.02 µs | 2.34 |
| PDF of 20 slides, with program start (median of 5) | 305 ms | 98.3 ms | 3.11 |
| PDF of 20 slides, in the running program | 206 ms | 51.7 ms | 3.99 |
| Size of that PDF | 722 KB | 174 KB | 4.14 |
| Pan and zoom, 20 slides (mean, p99) | 2.20 ms, 6.48 ms | 1.36 ms, 4.19 ms | 1.62, 1.55 |
| Pan and zoom, 50 slides (mean, p99) | 2.13 ms, 4.76 ms | 1.36 ms, 3.56 ms | 1.57, 1.34 |
| Pan and zoom, 100 slides (mean, p99) | 2.23 ms, 5.13 ms | 1.41 ms, 4.44 ms | 1.59, 1.16 |
| Pan and zoom, 200 slides (mean, p99) | 2.40 ms, 6.27 ms | 1.49 ms, 4.44 ms | 1.61, 1.41 |
| Memory at most, 20 slides | 116 MB | 81.5 MB | 1.43 |
| Memory at most, 50 slides | 154 MB | 118 MB | 1.31 |
| Memory at most, 100 slides | 221 MB | 159 MB | 1.39 |
| Memory at most, 200 slides | 349 MB | 242 MB | 1.44 |
| Size of the program | 37.7 MB | 14.1 MB | 2.68 |

- **Where the Rust version is better:** it is a little faster when only a text changes in a page that is open (0.12 ms, not 0.13 ms), and its screenshot files are about 1% smaller.
- **Two rounds are few.** At 100 slides the p99 values of the two programs overlap. In one of the two rounds with 100 slides the screenshots of the Blood version took 12.8 ms, longer than those of the Rust version (11.6 ms). The rows above that name no number of slides come from the rounds with 20.
- **The Blood version draws more of CSS.** On Linux it passes 17,880 of the 18,184 tests we count from [Web Platform Tests](https://web-platform-tests.org), and the Rust version 11,059. The slides measured here were made in the time of the Rust version, and both draw them almost alike.
- **The amount of code cannot be compared directly.** The Rust version has 46,374 lines in `crates/`, the Blood version 163,603 in `pkg/`, both without tests, generated tables and the page for the browser. The Rust version took its engine and its drawing from Blitz and Skia, and their code is not counted.

## In the app

These numbers were measured in the open app on the same Mac, not by the script above:

- A frame of a zoom takes 0.6 ms of work and 3.4 ms at most, so the app keeps up with a screen of 120 Hz.
- An open window at rest takes about 270 MB of memory and 0.07% of one core.

Photos cost more. A photo stays the file it is and is unpacked when it is drawn. Up to 256 MB of unpacked photos are kept between pictures, and a photo that was not drawn for five seconds is dropped.

Why it does not get slower with more slides: each artboard is laid out once and recorded as a drawing. For the board it keeps a small picture of every artboard and a sharp one of those on the screen. Other threads draw these pictures. A frame only places them, so it costs about the same with 200 slides as with 20.

## Run it yourself

The comparison needs Node or Bun, and Playwright in `./node_modules`:

```bash
scripts/build.sh
npm install playwright && npx playwright install chromium
python3 scripts/bench_vs_chromium.py --sizes 20,50,100,200 --runs 5 --json bench.json
```

`--playwright-dir` uses Playwright from another folder. Without Playwright's own Chromium the script takes the installed Chrome. It prints its own notes with the results: read them before you quote a number.

`napkin bench` measures only Napkin Canvas and needs nothing else:

```bash
napkin bench                                           # examples/demo-deck, repeated to 20 slides
napkin bench --deck examples/tideline --slides 50 --json
```

Run benchmarks only with a release build (`scripts/build.sh`).

## What `napkin bench` measures

| | What | How |
|---|---|---|
| 1 | Loading a slide | Reading, styles, layout and text: mean, p50, p95. The first slide also reads the fonts and is shown apart |
| 2 | Recording | Making the recorded drawing of a slide |
| 3 | Hot reload | Change a text in the file, read and lay out the file again, record it. The wait after a save is not in it |
| 4 | Pan and zoom | The board drawn into a Metal texture of 1440×900, waiting for the graphics card after each frame |
| 5 | Hit test | 1,000 random points with a fixed seed, µs for each |
| 6 | PNG | 1920×1080 at full and at half size: mean time and size |
| 7 | PDF | All slides: total time, time for a page, size |
| 8 | Memory | The most the process took (`getrusage`) |
