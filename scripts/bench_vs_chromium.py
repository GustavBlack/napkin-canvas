#!/usr/bin/env python3
"""Reproducible napkin-canvas vs Chromium DOM benchmark harness.

Compares, on the *same generated HTML slide files*:

  1. napkin-canvas  -- `target/release/napkin` (its own engine, no browser)
  2. Chromium DOM -- live HTML/CSS documents in Chromium (the engine Paper's
     Electron shell embeds), driven by Playwright through a throwaway Bun/Node
     script. Playwright is borrowed read-only from an existing node_modules
     (--playwright-dir, $PLAYWRIGHT_NODE_MODULES, or ./node_modules after
     `npm install playwright`); nothing there is modified.
  3. Paper desktop -- optional, passive `ps` snapshot of the running Paper.app
     process tree (RSS only). Paper is never launched, probed or modified.

Metrics (median / mean / percentiles as labelled in the output):

  * cold single 1920x1080 PNG   : process wall time, `napkin shot` vs a fresh
                                  Chromium launch -> load -> screenshot -> exit
  * warm per-slide PNG          : `napkin bench` in-process PNG vs Chromium
                                  `page.screenshot` on an already-loaded page
  * 20-slide vector PDF         : `napkin pdf` vs Chromium `page.pdf` per slide
  * pan/zoom frame time         : `napkin bench --slides N` vs a Chromium page
                                  mounting N live 1920x1080 iframes in a
                                  translate3d()/scale() world, 120 rAF steps
  * single-slide hot reload     : `napkin bench` vs Chromium iframe reload
                                  (and, separately, in-place DOM text edit)
  * peak memory                 : `/usr/bin/time -l` max RSS for napkin-canvas vs
                                  summed RSS of the Chromium process tree

Usage:
    scripts/build.sh
    python3 scripts/bench_vs_chromium.py --json /tmp/bench_vs_chromium.json

Run `python3 scripts/bench_vs_chromium.py --help` for all options.
"""

from __future__ import annotations

import argparse
import atexit
import datetime as _dt
import json
import math
import os
import platform
import plistlib
import re
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))
import chrome_guard  # noqa: E402
DEFAULT_DECK = REPO_ROOT / "examples" / "demo-deck"
DEFAULT_CANVAS_BIN = REPO_ROOT / "target" / "release" / "napkin"
DEFAULT_PLAYWRIGHT_DIR = REPO_ROOT / "node_modules"
SYSTEM_CHROMES = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
]
SLIDE_W, SLIDE_H = 1920, 1080
PAN_SIZES: tuple[int, ...] = (20, 50)  # pan/zoom and memory deck sizes; override with --sizes
DECK_SIZES: tuple[int, ...] = (4, 20, 50)

RUN_ID = uuid.uuid4().hex[:12]
CHROME_MARKER = f"--bench-vs-chromium-run={RUN_ID}"

# --------------------------------------------------------------------------
# Process + temp-dir hygiene
# --------------------------------------------------------------------------

_LIVE: set[subprocess.Popen] = set()
_TEMP_DIRS: list[Path] = []
_KEEP_TEMP = False


def _kill_group(proc: subprocess.Popen) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError, OSError):
        pass
    try:
        proc.kill()
    except OSError:
        pass


def _ps_table() -> list[dict[str, Any]]:
    try:
        out = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,rss=,args="],
            capture_output=True, text=True, errors="replace", timeout=20,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    rows = []
    for line in out.splitlines():
        m = re.match(r"^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$", line)
        if m:
            rows.append({"pid": int(m[1]), "ppid": int(m[2]), "rss_kb": int(m[3]), "args": m[4]})
    return rows


def _kill_marked_chrome() -> None:
    """Kill any Chromium root process started by *this* run (helpers die with it)."""
    for row in _ps_table():
        if CHROME_MARKER in row["args"]:
            try:
                os.kill(row["pid"], signal.SIGKILL)
            except OSError:
                pass


def _cleanup() -> None:
    for proc in list(_LIVE):
        _kill_group(proc)
    _LIVE.clear()
    _kill_marked_chrome()
    if _KEEP_TEMP:
        for d in _TEMP_DIRS:
            print(f"[bench] kept temp dir: {d}", file=sys.stderr)
        return
    for d in _TEMP_DIRS:
        shutil.rmtree(d, ignore_errors=True)
    _TEMP_DIRS.clear()


def _on_signal(signum, _frame):
    raise SystemExit(128 + signum)


atexit.register(_cleanup)
for _sig in (signal.SIGTERM, signal.SIGHUP):
    signal.signal(_sig, _on_signal)


@dataclass
class Run:
    cmd: list[str]
    returncode: int
    stdout: str
    stderr: str
    wall_ms: float
    timed_out: bool

    @property
    def ok(self) -> bool:
        return self.returncode == 0 and not self.timed_out

    def tail(self, n: int = 1200) -> str:
        text = (self.stderr or "") + ("\n" + self.stdout if self.stdout else "")
        return text.strip()[-n:]


def run(cmd: list[str], *, timeout: float, cwd: Path | None = None,
        env: dict[str, str] | None = None) -> Run:
    """Run a command in its own process group; wall time covers spawn -> exit."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        [str(c) for c in cmd], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        stdin=subprocess.DEVNULL, cwd=str(cwd) if cwd else None, env=env,
        start_new_session=True, text=True, errors="replace",
    )
    _LIVE.add(proc)
    # Looks seldom, to leave the times alone.
    watcher = chrome_guard.watch(proc.pid, every=2.0)
    timed_out = False
    try:
        out, err = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        _kill_group(proc)
        out, err = proc.communicate()
    finally:
        wall_ms = (time.perf_counter() - t0) * 1000.0
        _LIVE.discard(proc)
        watcher.kill()
        watcher.communicate()
    return Run([str(c) for c in cmd], proc.returncode, out or "", err or "", wall_ms, timed_out)


# --------------------------------------------------------------------------
# Small helpers
# --------------------------------------------------------------------------


def log(msg: str) -> None:
    print(f"[bench] {msg}", file=sys.stderr, flush=True)


def natural_key(p: Path):
    return [int(t) if t.isdigit() else t.lower() for t in re.split(r"(\d+)", p.name)]


def percentile(sorted_vals: list[float], q: float) -> float:
    if not sorted_vals:
        return math.nan
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    pos = (len(sorted_vals) - 1) * q
    lo, hi = math.floor(pos), math.ceil(pos)
    return sorted_vals[lo] + (sorted_vals[hi] - sorted_vals[lo]) * (pos - lo)


def summarize(vals: Iterable[float]) -> dict[str, Any] | None:
    xs = sorted(float(v) for v in vals if v is not None and math.isfinite(float(v)))
    if not xs:
        return None
    mean = statistics.fmean(xs)
    return {
        "n": len(xs),
        "mean": mean,
        "p50": percentile(xs, 0.50),
        "p95": percentile(xs, 0.95),
        "p99": percentile(xs, 0.99),
        "min": xs[0],
        "max": xs[-1],
        "stdev": statistics.pstdev(xs) if len(xs) > 1 else 0.0,
    }


def frame_summary(deltas_ms: list[float]) -> dict[str, Any] | None:
    s = summarize(deltas_ms)
    if s:
        s["fps_from_mean"] = 1000.0 / s["mean"] if s["mean"] > 0 else None
        s["fps_from_p50"] = 1000.0 / s["p50"] if s["p50"] > 0 else None
    return s


def png_size(path: Path) -> tuple[int, int] | None:
    try:
        with open(path, "rb") as fh:
            head = fh.read(24)
        if head[:8] != b"\x89PNG\r\n\x1a\n":
            return None
        return struct.unpack(">II", head[16:24])
    except OSError:
        return None


def pdf_page_count(path: Path) -> int | None:
    try:
        data = path.read_bytes()
    except OSError:
        return None
    n = len(re.findall(rb"/Type\s*/Page(?![a-zA-Z])", data))
    return n or None


def parse_json_blob(text: str) -> Any | None:
    text = text.strip()
    if not text:
        return None
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    start, end = text.find("{"), text.rfind("}")
    if start != -1 and end > start:
        try:
            return json.loads(text[start:end + 1])
        except json.JSONDecodeError:
            return None
    return None


def parse_time_l(stderr: str) -> dict[str, float]:
    """Parse macOS `/usr/bin/time -l` output (byte units)."""
    out: dict[str, float] = {}
    m = re.search(r"^\s*(\d+)\s+maximum resident set size", stderr, re.M)
    if m:
        out["max_rss_mb"] = int(m[1]) / (1024 * 1024)
    m = re.search(r"^\s*(\d+)\s+peak memory footprint", stderr, re.M)
    if m:
        out["peak_footprint_mb"] = int(m[1]) / (1024 * 1024)
    m = re.search(r"^\s*([\d.]+)\s+real\s+([\d.]+)\s+user\s+([\d.]+)\s+sys", stderr, re.M)
    if m:
        out["real_s"], out["user_s"], out["sys_s"] = float(m[1]), float(m[2]), float(m[3])
    return out


def sh(cmd: list[str]) -> str:
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""


# ---- tolerant extraction from `napkin bench --json` -----------------------

def flatten_numbers(obj: Any, prefix: str = "") -> dict[str, float]:
    flat: dict[str, float] = {}
    if isinstance(obj, dict):
        for k, v in obj.items():
            flat.update(flatten_numbers(v, f"{prefix}.{k}" if prefix else str(k)))
    elif isinstance(obj, bool):
        pass
    elif isinstance(obj, (int, float)):
        flat[prefix.lower()] = float(obj)
    return flat


def pick(flat: dict[str, float], *alternatives: tuple[str, ...],
         exclude: tuple[str, ...] = ()) -> tuple[str, float] | None:
    """First flattened key containing every token of an alternative (in order of preference)."""
    for alt in alternatives:
        for key in sorted(flat, key=len):
            if all(tok in key for tok in alt) and not any(ex in key for ex in exclude):
                return key, flat[key]
    return None


def bench_metrics(data: Any) -> dict[str, Any]:
    """Map whatever `napkin bench --json` emits onto the harness's metric names.

    Every pick records the exact source key so the JSON report is auditable.
    """
    flat = flatten_numbers(data)
    found: dict[str, Any] = {}

    def put(name: str, hit: tuple[str, float] | None) -> None:
        if hit:
            found[name] = {"value": hit[1], "source_key": hit[0]}

    half = ("0.5", "0_5", "05x", "half", "_50pct", "scale_05")
    png_excl = half + ("kb", "bytes", "size", "p95", "p99", "min", "max", "count")
    put("warm_png_ms", pick(flat,
        ("png", "1x", "mean"), ("png", "1_0", "mean"), ("png", "full", "mean"),
        ("screenshot", "mean"), ("shot", "mean"), ("png", "mean"), ("png", "ms"),
        exclude=png_excl))
    put("layout_ms", pick(flat,
        ("layout", "mean"), ("parse", "mean"), ("cold", "mean"), ("layout", "ms"),
        exclude=("p95", "p99", "hot", "reload")))
    put("picture_ms", pick(flat,
        ("picture", "mean"), ("record", "mean"), ("skpicture", "ms"), ("picture", "ms"),
        exclude=("p95", "p99", "hot", "reload")))
    put("hot_reload_ms", pick(flat,
        ("hot", "p50"), ("hot", "median"), ("hot", "mean"), ("reload", "p50"),
        ("reload", "median"), ("reload", "mean"), ("hot", "ms"), ("reload", "ms"),
        exclude=("p95", "p99")))
    pan_ctx = (("pan",), ("frame",), ("scene",), ("canvas",))
    for stat in ("mean", "p50", "p95", "p99"):
        alts = tuple(c + (stat,) for c in pan_ctx)
        put(f"pan_{stat}_ms", pick(flat, *alts, exclude=("fps", "hit", "png", "pdf", "layout", "reload", "hot", "picture")))
    put("pan_fps", pick(flat, ("fps",), exclude=("p95", "p99", "min")))
    put("pdf_total_ms", pick(flat,
        ("pdf", "total_ms"), ("pdf", "total"), ("pdf", "elapsed"), ("pdf", "ms"),
        exclude=("per_page", "page_ms", "kb", "bytes", "size")))
    pdf_kb = pick(flat, ("pdf", "kb"))
    pdf_bytes = pick(flat, ("pdf", "bytes"), ("pdf", "size"))
    if pdf_bytes:
        found["pdf_bytes"] = {"value": pdf_bytes[1], "source_key": pdf_bytes[0]}
    elif pdf_kb:
        found["pdf_bytes"] = {"value": pdf_kb[1] * 1024, "source_key": pdf_kb[0] + " (x1024)"}
    put("hit_test_us", pick(flat, ("hit", "us"), ("hit", "mean")))
    put("peak_rss_mb", pick(flat, ("rss", "mb"), ("rss",), ("memory", "mb")))
    return found


# --------------------------------------------------------------------------
# Inputs: identical slide decks for both engines
# --------------------------------------------------------------------------


def build_decks(src: Path, root: Path) -> dict[int, list[Path]]:
    slides = sorted([p for p in src.iterdir() if p.suffix.lower() in (".html", ".htm")], key=natural_key)
    if not slides:
        raise SystemExit(f"error: no .html slides found in {src}")
    assets = [p for p in src.iterdir() if p not in slides and not p.name.startswith(".")]
    decks: dict[int, list[Path]] = {}
    for n in DECK_SIZES:
        d = root / f"deck{n}"
        d.mkdir(parents=True)
        for a in assets:
            if a.is_dir():
                shutil.copytree(a, d / a.name)
            else:
                shutil.copy2(a, d / a.name)
        files = []
        for k in range(n):
            s = slides[k % len(slides)]
            dst = d / f"slide-{k + 1:03d}.html"
            body = s.read_bytes().rstrip(b"\n")
            # Unique trailing comment: no engine can dedupe copies by content hash.
            dst.write_bytes(body + f"\n<!-- bench_vs_chromium: copy {k + 1}/{n} of {s.name} -->\n".encode())
            files.append(dst)
        decks[n] = files
    hot = root / "hot"
    shutil.copytree(root / "deck4", hot)
    decks[0] = [hot / "slide-001.html"]  # private copy for the hot-reload test
    return decks


# --------------------------------------------------------------------------
# napkin-canvas
# --------------------------------------------------------------------------


_NO_JSON: set[str] = set()  # subcommands found not to accept --json


def run_canvas(cmd: list[str], *, want_json: bool, timeout: float,
               cwd: Path) -> tuple[Run, Any | None]:
    """Run a canvas subcommand, preferring --json but tolerating its absence."""
    sub = cmd[1]
    if want_json and sub not in _NO_JSON:
        r = run(cmd + ["--json"], timeout=timeout, cwd=cwd)
        if r.ok:
            return r, parse_json_blob(r.stdout)
        if not re.search(r"unexpected argument|unrecognized|unknown (flag|option)", r.stderr, re.I):
            return r, None
        _NO_JSON.add(sub)
    r = run(cmd, timeout=timeout, cwd=cwd)
    return r, parse_json_blob(r.stdout) if r.ok else None


def bench_canvas(args, binary: Path, decks: dict[int, list[Path]], out: Path) -> dict[str, Any]:
    res: dict[str, Any] = {"binary": str(binary)}
    ver = run([binary, "--version"], timeout=30, cwd=REPO_ROOT)
    res["version"] = ver.stdout.strip() if ver.ok else None
    try:
        res["binary_mtime"] = _dt.datetime.fromtimestamp(binary.stat().st_mtime).isoformat(timespec="seconds")
    except OSError:
        pass

    # 1. cold single-slide PNG (whole process)
    slide = decks[4][0]
    log(f"napkin-canvas: cold `napkin shot` x{args.runs} (+1 discarded warmup)")
    shots = []
    for i in range(args.runs + 1):
        png = out / f"canvas-shot-{i}.png"
        r, js = run_canvas([str(binary), "shot", str(slide), "-o", str(png),
                            "--width", str(SLIDE_W), "--height", str(SLIDE_H)],
                           want_json=True, timeout=120, cwd=REPO_ROOT)
        if not r.ok:
            res["cold_shot"] = {"error": f"exit {r.returncode}", "detail": r.tail()}
            break
        entry = {"wall_ms": r.wall_ms, "png_px": png_size(png),
                 "png_bytes": png.stat().st_size if png.exists() else None,
                 "reported": js}
        if i == 0:
            res["cold_shot_warmup"] = entry
        else:
            shots.append(entry)
    if shots:
        res["cold_shot"] = {"runs": shots, "wall_ms": summarize(s["wall_ms"] for s in shots)}

    # 3. 20-slide PDF (whole process)
    log(f"napkin-canvas: 20-slide `napkin pdf` x{args.runs}")
    deck20 = decks[20][0].parent
    pdf = out / "canvas-deck20.pdf"
    pdfs = []
    for _ in range(args.runs):
        r, js = run_canvas([str(binary), "pdf", str(deck20), "-o", str(pdf),
                            "--width", str(SLIDE_W), "--height", str(SLIDE_H)],
                           want_json=True, timeout=600, cwd=REPO_ROOT)
        if not r.ok:
            res["pdf20"] = {"error": f"exit {r.returncode}", "detail": r.tail()}
            break
        pdfs.append({"wall_ms": r.wall_ms, "reported": js})
    if pdfs:
        res["pdf20"] = {
            "runs": pdfs, "wall_ms": summarize(p["wall_ms"] for p in pdfs),
            "bytes": pdf.stat().st_size if pdf.exists() else None,
            "pages": pdf_page_count(pdf), "files": 1,
        }

    # 2/4/5/6. in-process `napkin bench` per deck size under /usr/bin/time -l
    timer = Path("/usr/bin/time")
    res["bench"] = {}
    for n in PAN_SIZES:
        deck = decks[n][0].parent
        cmd = [str(binary), "bench", "--deck", str(deck), "--slides", str(n), "--frames", str(args.frames)]
        log(f"napkin-canvas: `napkin bench --slides {n} --frames {args.frames}`")
        full = ([str(timer), "-l"] if timer.exists() else []) + cmd + ["--json"]
        r = run(full, timeout=900, cwd=REPO_ROOT)
        entry: dict[str, Any] = {"cmd": " ".join(cmd + ["--json"]), "wall_ms": r.wall_ms}
        if not r.ok:
            entry["error"] = f"exit {r.returncode}" + (" (timeout)" if r.timed_out else "")
            entry["detail"] = r.tail()
        else:
            data = parse_json_blob(r.stdout)
            entry["raw"] = data
            entry["metrics"] = bench_metrics(data) if data is not None else {}
            if data is None:
                entry["error"] = "could not parse bench JSON from stdout"
                entry["detail"] = r.stdout[-1200:]
        entry["time_l"] = parse_time_l(r.stderr)
        res["bench"][str(n)] = entry
    return res


# --------------------------------------------------------------------------
# Chromium DOM (Playwright via a throwaway Bun/Node script)
# --------------------------------------------------------------------------

CHROMIUM_DRIVER = r"""
// Generated by napkin-canvas scripts/bench_vs_chromium.py. Temporary; deleted on exit.
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";

const [mode, cfgPath] = process.argv.slice(2);
const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8"));
const now = () => performance.now();
const fileUrl = (p) => pathToFileURL(p).href;
let browser = null;
let server = null;

async function loadChromium() {
  const mod = await import(pathToFileURL(cfg.playwright_module).href);
  const chromium = mod.chromium ?? mod.default?.chromium;
  if (!chromium) throw new Error("playwright module has no `chromium` export");
  return chromium;
}

function launchArgs() {
  const a = [cfg.marker];
  if (!cfg.vsync) a.push("--disable-frame-rate-limit", "--disable-gpu-vsync");
  return a;
}

async function launch(chromium, headless = true) {
  const opts = { headless, args: launchArgs() };
  if (cfg.executable) opts.executablePath = cfg.executable;
  return chromium.launch(opts);
}

async function fontsReady(page) {
  await page.evaluate(() => document.fonts.ready.then(() => true));
}

const TYPES = { ".html": "text/html; charset=utf-8", ".htm": "text/html; charset=utf-8",
  ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg", ".webp": "image/webp", ".woff2": "font/woff2", ".woff": "font/woff",
  ".ttf": "font/ttf", ".otf": "font/otf", ".js": "text/javascript" };

function startServer(root) {
  const base = path.resolve(root);
  return new Promise((resolve, reject) => {
    const srv = http.createServer((req, res) => {
      try {
        const rel = decodeURIComponent(new URL(req.url, "http://127.0.0.1").pathname).replace(/^\/+/, "");
        const file = path.resolve(base, rel);
        if (!file.startsWith(base + path.sep)) { res.writeHead(403); res.end(); return; }
        const body = fs.readFileSync(file);
        res.writeHead(200, { "content-type": TYPES[path.extname(file).toLowerCase()] || "application/octet-stream",
                             "cache-control": "no-store" });
        res.end(body);
      } catch { res.writeHead(404); res.end(); }
    });
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => resolve(srv));
  });
}

// Summed RSS of the Chromium process tree started by this run (root carries cfg.marker).
function treeRss() {
  const out = execFileSync("ps", ["-axo", "pid=,ppid=,rss=,args="], { encoding: "utf8", maxBuffer: 64 << 20 });
  const procs = [];
  for (const line of out.split("\n")) {
    const m = line.match(/^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/);
    if (m) procs.push({ pid: +m[1], ppid: +m[2], rss_kb: +m[3], args: m[4] });
  }
  const seen = new Set(procs.filter((p) => p.args.includes(cfg.marker) && !p.args.includes("--type=")).map((p) => p.pid));
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of procs) if (!seen.has(p.pid) && seen.has(p.ppid)) { seen.add(p.pid); grew = true; }
  }
  const members = procs.filter((p) => seen.has(p.pid));
  const by_type_mb = {};
  let total = 0;
  for (const p of members) {
    const t = (p.args.match(/--type=(\S+)/) || [null, "browser"])[1];
    by_type_mb[t] = (by_type_mb[t] || 0) + p.rss_kb / 1024;
    total += p.rss_kb;
  }
  return { total_mb: total / 1024, process_count: members.length, by_type_mb };
}

function editText(src, marker) {
  const re = /(<h1\b[^>]*>)([^<]*)(<\/h1>)/i;
  if (re.test(src)) return src.replace(re, (_, a, b, c) => `${a}${b} · ${marker}${c}`);
  return src.replace(/<\/body>/i, `<p>${marker}</p></body>`);
}

async function coldShot(chromium) {
  const t0 = now();
  browser = await launch(chromium);
  const t1 = now();
  const ctx = await browser.newContext({ viewport: { width: cfg.width, height: cfg.height }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const t2 = now();
  await page.goto(fileUrl(cfg.slide), { waitUntil: "load" });
  await fontsReady(page);
  const t3 = now();
  await page.screenshot({ path: cfg.out, type: "png" });
  const t4 = now();
  const version = browser.version();
  await browser.close();
  browser = null;
  const t5 = now();
  return { browser_version: version, launch_ms: t1 - t0, context_ms: t2 - t1, load_ms: t3 - t2,
           screenshot_ms: t4 - t3, close_ms: t5 - t4, in_script_total_ms: t5 - t0 };
}

async function pdfDeck(chromium) {
  const t0 = now();
  browser = await launch(chromium);
  const t1 = now();
  const ctx = await browser.newContext({ viewport: { width: cfg.width, height: cfg.height }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  await page.emulateMedia({ media: "screen" });
  const pages = [];
  const l0 = now();
  for (const [i, slide] of cfg.slides.entries()) {
    const a = now();
    await page.goto(fileUrl(slide), { waitUntil: "load" });
    await fontsReady(page);
    const b = now();
    const out = path.join(cfg.out_dir, `chromium-${String(i + 1).padStart(3, "0")}.pdf`);
    const buf = await page.pdf({ path: out, width: `${cfg.width}px`, height: `${cfg.height}px`,
      printBackground: true, pageRanges: "1", margin: { top: "0", right: "0", bottom: "0", left: "0" } });
    const c = now();
    pages.push({ load_ms: b - a, pdf_ms: c - b, bytes: buf.length });
  }
  const l1 = now();
  const version = browser.version();
  await browser.close();
  browser = null;
  const t2 = now();
  return { browser_version: version, launch_ms: t1 - t0, loop_ms: l1 - l0, close_ms: t2 - l1,
           in_script_total_ms: t2 - t0, pages };
}

async function warm(chromium) {
  browser = await launch(chromium);
  const ctx = await browser.newContext({ viewport: { width: cfg.width, height: cfg.height }, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  // Discarded warm-up so the first measured slide does not pay first-navigation costs.
  await page.goto(fileUrl(cfg.slides[0]), { waitUntil: "load" });
  await fontsReady(page);
  await page.screenshot({ type: "png" });
  const shots = [];
  for (const slide of cfg.slides) {
    const a = now();
    await page.goto(fileUrl(slide), { waitUntil: "load" });
    await fontsReady(page);
    const b = now();
    const buf = await page.screenshot({ type: "png" });
    const c = now();
    shots.push({ load_ms: b - a, screenshot_ms: c - b, png_bytes: buf.length });
  }

  // Hot reload: host page with one live 1920x1080 artboard iframe served over loopback HTTP.
  server = await startServer(cfg.serve_root);
  const base = `http://127.0.0.1:${server.address().port}/`;
  await page.goto(base + cfg.hot_page, { waitUntil: "load" });
  const hotReady = await page.evaluate(() => window.__ready);
  const original = fs.readFileSync(cfg.hot_slide, "utf8");
  const reloads = [];
  const mutations = [];
  try {
    for (let i = 0; i <= cfg.hot_iters; i++) {
      const marker = `bench-edit-${i}`;
      const edited = editText(original, marker);
      const a = now();
      fs.writeFileSync(cfg.hot_slide, edited);
      const b = now();
      const r = await page.evaluate((m) => window.__reload(m), marker);
      const c = now();
      if (i === 0) continue; // warm-up
      reloads.push({ write_ms: b - a, in_page_ms: r.ms, total_ms: (b - a) + r.ms,
                     automation_roundtrip_ms: c - a, verified: r.verified });
    }
    for (let i = 0; i <= cfg.hot_iters; i++) {
      const ms = await page.evaluate((s) => window.__mutate(s), `dom-edit-${i}`);
      if (i > 0) mutations.push(ms);
    }
  } finally {
    fs.writeFileSync(cfg.hot_slide, original);
  }
  return { browser_version: browser.version(), shots, hot_ready: hotReady, reloads, mutations };
}

async function canvasMode(chromium) {
  server = await startServer(cfg.serve_root);
  const base = `http://127.0.0.1:${server.address().port}/`;
  const t0 = now();
  browser = await launch(chromium, !cfg.headed);
  const t1 = now();
  const ctx = await browser.newContext({ viewport: { width: cfg.vw, height: cfg.vh }, deviceScaleFactor: cfg.dpr });
  const page = await ctx.newPage();
  await page.goto(base + cfg.canvas_page, { waitUntil: "load", timeout: 600000 });
  const ready = await page.evaluate(() => window.__ready);
  const t2 = now();
  await page.waitForTimeout(cfg.settle_ms);
  const rss_loaded = treeRss();
  const pan = await page.evaluate(([f, w]) => window.__panZoom(f, w), [cfg.frames, cfg.warmup]);
  const rss_after = treeRss();
  const gpu = await page.evaluate(() => {
    try {
      const gl = document.createElement("canvas").getContext("webgl");
      if (!gl) return { webgl: false };
      const ext = gl.getExtension("WEBGL_debug_renderer_info");
      return { webgl: true, renderer: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER) };
    } catch (e) { return { error: String(e) }; }
  });
  return { browser_version: browser.version(), headed: !!cfg.headed, launch_ms: t1 - t0,
           load_to_ready_ms: t2 - t1, ready, rss_loaded, rss_after, pan, gpu };
}

let code = 0;
let result;
try {
  if (mode === "probe") {
    const chromium = await loadChromium();
    let p = null;
    try { p = chromium.executablePath(); } catch {}
    result = { ok: true, bundled_executable: p, bundled_exists: !!(p && fs.existsSync(p)) };
  } else {
    const chromium = await loadChromium();
    const fn = { "cold-shot": coldShot, pdf: pdfDeck, warm, canvas: canvasMode }[mode];
    if (!fn) throw new Error(`unknown mode ${mode}`);
    result = { ok: true, ...(await fn(chromium)) };
  }
} catch (e) {
  result = { ok: false, error: String((e && e.stack) || e) };
  code = 1;
} finally {
  if (browser) await browser.close().catch(() => {});
  if (server) server.close();
}
process.stdout.write("__RESULT__ " + JSON.stringify(result) + "\n", () => process.exit(code));
"""

NAPKIN_PAGE = """<!doctype html>
<html><head><meta charset="utf-8"><title>Chromium DOM infinite canvas: {n} artboards</title>
<style>
html, body {{ margin: 0; width: 100%; height: 100%; overflow: hidden; background: #1b1c1f; }}
#world {{ position: absolute; left: 0; top: 0; transform-origin: 0 0; }}
.card {{ position: absolute; width: {w}px; }}
.label {{ height: {label}px; font: 600 28px -apple-system, "Helvetica Neue", sans-serif; color: #c9cbd1; }}
iframe {{ display: block; width: {w}px; height: {h}px; border: 0; background: #fff;
          box-shadow: 0 24px 60px rgba(0, 0, 0, .35); }}
</style></head>
<body><div id="world">
{cards}
</div>
<script>
const WORLD_W = {world_w}, WORLD_H = {world_h}, ZOOM_IN = {zoom_in};
const world = document.getElementById("world");
const frames = Array.from(document.querySelectorAll("iframe"));
function camera(t) {{
  const vw = innerWidth, vh = innerHeight;
  const zFit = Math.min(vw / WORLD_W, vh / WORLD_H) * 0.92;
  const z = zFit + (Math.max(ZOOM_IN, zFit) - zFit) * (0.5 - 0.5 * Math.cos(2 * Math.PI * t));
  const cx = WORLD_W * (0.5 + 0.42 * Math.sin(2 * Math.PI * t));
  const cy = WORLD_H * (0.5 + 0.42 * Math.sin(4 * Math.PI * t));
  return {{ z, tx: vw / 2 - cx * z, ty: vh / 2 - cy * z }};
}}
function apply(t) {{
  const c = camera(t);
  world.style.transform = `translate3d(${{c.tx}}px, ${{c.ty}}px, 0) scale(${{c.z}})`;
}}
apply(0);
window.__ready = (async () => {{
  await Promise.all(frames.map((f) => new Promise((res) => {{
    f.addEventListener("load", res, {{ once: true }});
    f.src = f.dataset.src;
  }})));
  await Promise.all(frames.map((f) => (f.contentDocument && f.contentDocument.fonts) ? f.contentDocument.fonts.ready : null));
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  const rendered = frames.filter((f) => f.contentDocument && f.contentDocument.querySelector(".slide, body > *")).length;
  return {{ since_navigation_ms: performance.now(), artboards: frames.length, rendered }};
}})();
window.__panZoom = (frameCount, warmup) => new Promise((resolve) => {{
  const total = frameCount + warmup;
  const deltas = [];
  let i = 0, last = 0;
  function step() {{
    const t = performance.now();
    if (i > warmup) deltas.push(t - last);
    last = t;
    if (i === total) {{ resolve({{ deltas }}); return; }}
    i += 1;
    apply(i / total);
    requestAnimationFrame(step);
  }}
  requestAnimationFrame(step);
}});
</script></body></html>
"""

HOT_PAGE = """<!doctype html>
<html><head><meta charset="utf-8"><title>Chromium DOM hot reload</title>
<style>html, body {{ margin: 0; overflow: hidden; background: #fff; }}
iframe {{ display: block; width: {w}px; height: {h}px; border: 0; }}</style></head>
<body><iframe id="f" scrolling="no" data-src="{src}"></iframe>
<script>
const f = document.getElementById("f");
// Resolves once the frame containing the change has run style/layout/paint on the main thread.
const afterPaint = () => new Promise((r) => requestAnimationFrame(() => {{
  const ch = new MessageChannel(); ch.port1.onmessage = () => r(); ch.port2.postMessage(0);
}}));
window.__ready = (async () => {{
  await new Promise((res) => {{ f.addEventListener("load", res, {{ once: true }}); f.src = f.dataset.src; }});
  await f.contentDocument.fonts.ready;
  await afterPaint();
  return {{ since_navigation_ms: performance.now() }};
}})();
window.__reload = async (marker) => {{
  const t0 = performance.now();
  await new Promise((res) => {{ f.addEventListener("load", res, {{ once: true }}); f.contentWindow.location.reload(); }});
  await f.contentDocument.fonts.ready;
  await afterPaint();
  const ms = performance.now() - t0;
  return {{ ms, verified: f.contentDocument.body.textContent.includes(marker) }};
}};
window.__mutate = async (text) => {{
  const d = f.contentDocument;
  const el = d.querySelector("h1") || d.querySelector("p") || d.body;
  const t0 = performance.now();
  el.textContent = text;
  await afterPaint();
  return performance.now() - t0;
}};
</script></body></html>
"""


def write_harness_pages(root: Path, decks: dict[int, list[Path]]) -> dict[str, str]:
    """Harness pages live outside the deck dirs so no engine discovers them as slides."""
    hdir = root / "harness"
    hdir.mkdir()
    pages: dict[str, str] = {}
    gap, label, cols = 240, 48, 5
    for n in PAN_SIZES:
        cards = []
        for k, slide in enumerate(decks[n]):
            r, c = divmod(k, cols)
            x, y = c * (SLIDE_W + gap), r * (SLIDE_H + label + gap)
            rel = f"../{slide.parent.name}/{slide.name}"
            cards.append(f'<div class="card" style="left:{x}px;top:{y}px"><div class="label">{slide.name}</div>'
                         f'<iframe scrolling="no" data-src="{rel}"></iframe></div>')
        rows = math.ceil(n / cols)
        world_w = cols * SLIDE_W + (cols - 1) * gap
        world_h = rows * (SLIDE_H + label) + (rows - 1) * gap
        name = f"canvas-{n}.html"
        (hdir / name).write_text(NAPKIN_PAGE.format(
            n=n, w=SLIDE_W, h=SLIDE_H, label=label, cards="\n".join(cards),
            world_w=world_w, world_h=world_h, zoom_in=0.5), encoding="utf-8")
        pages[str(n)] = f"harness/{name}"
    hot = decks[0][0]
    (hdir / "hot.html").write_text(HOT_PAGE.format(
        w=SLIDE_W, h=SLIDE_H, src=f"../{hot.parent.name}/{hot.name}"), encoding="utf-8")
    pages["hot"] = "harness/hot.html"
    return pages


def find_playwright(cli_dir: str | None) -> tuple[Path | None, Path | None, str | None]:
    """Return (node_modules dir, playwright ESM entry, version)."""
    candidates = [Path(cli_dir).expanduser()] if cli_dir else []
    if os.environ.get("PLAYWRIGHT_NODE_MODULES"):
        candidates.append(Path(os.environ["PLAYWRIGHT_NODE_MODULES"]).expanduser())
    candidates.append(DEFAULT_PLAYWRIGHT_DIR)
    for nm in candidates:
        for pkg in ("playwright", "playwright-core"):
            entry = nm / pkg / "index.mjs"
            if entry.exists():
                try:
                    version = json.loads((nm / pkg / "package.json").read_text())["version"]
                except (OSError, ValueError, KeyError):
                    version = None
                return nm, entry, version
    return None, None, None


class ChromiumDriver:
    def __init__(self, runtime: str, script: Path, cfg_dir: Path, env: dict[str, str], base_cfg: dict[str, Any]):
        self.runtime, self.script, self.cfg_dir, self.env, self.base = runtime, script, cfg_dir, env, base_cfg
        self._n = 0

    def call(self, mode: str, timeout: float, **cfg: Any) -> tuple[Run, dict[str, Any]]:
        self._n += 1
        cfg_path = self.cfg_dir / f"cfg-{self._n:03d}-{mode}.json"
        cfg_path.write_text(json.dumps({**self.base, **cfg}))
        r = run([self.runtime, str(self.script), mode, str(cfg_path)],
                timeout=timeout, cwd=self.cfg_dir, env=self.env)
        payload: dict[str, Any] = {"ok": False, "error": f"no result (exit {r.returncode}"
                                   + (", timeout" if r.timed_out else "") + ")", "detail": r.tail()}
        for line in reversed(r.stdout.splitlines()):
            if line.startswith("__RESULT__ "):
                try:
                    payload = json.loads(line[len("__RESULT__ "):])
                except ValueError:
                    pass
                break
        _kill_marked_chrome()  # belt and braces: no stray browser outlives a step
        return r, payload


def bench_chromium(args, tmp: Path, decks: dict[int, list[Path]], pages: dict[str, str],
                   out: Path) -> dict[str, Any]:
    res: dict[str, Any] = {}
    runtime = shutil.which("bun") or shutil.which("node")
    nm, entry, pw_version = find_playwright(args.playwright_dir)
    if not runtime:
        return {"status": "skipped", "reason": "neither `bun` nor `node` found on PATH"}
    if not entry:
        return {"status": "skipped", "reason": "Playwright not found (looked in --playwright-dir, "
                f"$PLAYWRIGHT_NODE_MODULES, {DEFAULT_PLAYWRIGHT_DIR}); run `npm install playwright` in the repo root"}
    res.update(runtime=runtime, runtime_version=sh([runtime, "--version"]),
               playwright_module=str(entry), playwright_version=pw_version)

    work = tmp / "chromium-run"
    (work / "tmp").mkdir(parents=True)
    script = work / "driver.mjs"
    script.write_text(CHROMIUM_DRIVER, encoding="utf-8")
    env = dict(os.environ)
    env["NODE_PATH"] = str(nm)
    env["TMPDIR"] = str(work / "tmp")  # Playwright's throwaway profiles land in our temp dir
    base = {"playwright_module": str(entry), "marker": CHROME_MARKER, "vsync": args.chromium_vsync,
            "width": SLIDE_W, "height": SLIDE_H}
    drv = ChromiumDriver(runtime, script, work, env, base)

    _, probe = drv.call("probe", timeout=120)
    if not probe.get("ok"):
        return {**res, "status": "skipped", "reason": "Playwright probe failed", "detail": probe}
    executable = None
    source = None
    if args.chrome:
        executable, source = args.chrome, "--chrome"
    elif probe.get("bundled_exists"):
        executable, source = probe["bundled_executable"], "playwright-bundled"
    else:
        for c in SYSTEM_CHROMES:
            if Path(c).exists():
                executable, source = c, "system (Playwright's bundled Chromium is not installed)"
                break
    if not executable or not Path(executable).exists():
        return {**res, "status": "skipped",
                "reason": "no Chromium binary: Playwright's bundled build is not installed and no system "
                          "Chrome/Chromium found (pass --chrome PATH)"}
    drv.base["executable"] = executable
    res.update(status="ok", executable=executable, executable_source=source,
               launch_flags=[CHROME_MARKER] + ([] if args.chromium_vsync
                                               else ["--disable-frame-rate-limit", "--disable-gpu-vsync"]))

    # 1. cold single-slide PNG: fresh runtime + browser per run
    log(f"chromium: cold launch->screenshot x{args.runs} (+1 discarded warmup)")
    cold = []
    for i in range(args.runs + 1):
        png = out / f"chromium-shot-{i}.png"
        r, p = drv.call("cold-shot", timeout=180, slide=str(decks[4][0]), out=str(png))
        if not p.get("ok"):
            res["cold_shot"] = {"error": p.get("error"), "detail": p.get("detail")}
            break
        res.setdefault("browser_version", p.get("browser_version"))
        entry = {"wall_ms": r.wall_ms, "png_px": png_size(png),
                 "png_bytes": png.stat().st_size if png.exists() else None,
                 **{k: p[k] for k in ("launch_ms", "context_ms", "load_ms", "screenshot_ms", "close_ms",
                                      "in_script_total_ms")}}
        if i == 0:
            res["cold_shot_warmup"] = entry
        else:
            cold.append(entry)
    if cold:
        res["cold_shot"] = {"runs": cold, "wall_ms": summarize(c["wall_ms"] for c in cold),
                            **{k: summarize(c[k] for c in cold) for k in
                               ("launch_ms", "load_ms", "screenshot_ms", "in_script_total_ms")}}

    # 3. 20-slide PDF: fresh process per run (cold, like `napkin pdf`)
    log(f"chromium: 20-slide page.pdf x{args.runs}")
    pdf_dir = out / "chromium-pdf"
    pdf_dir.mkdir(exist_ok=True)
    pdf_runs = []
    for _ in range(args.runs):
        r, p = drv.call("pdf", timeout=900, slides=[str(s) for s in decks[20]], out_dir=str(pdf_dir))
        if not p.get("ok"):
            res["pdf20"] = {"error": p.get("error"), "detail": p.get("detail")}
            break
        pdf_runs.append({"wall_ms": r.wall_ms, "launch_ms": p["launch_ms"], "loop_ms": p["loop_ms"],
                         "pages": p["pages"]})
    if pdf_runs:
        files = sorted(pdf_dir.glob("chromium-*.pdf"))
        res["pdf20"] = {
            "runs": [{k: v for k, v in pr.items() if k != "pages"} for pr in pdf_runs],
            "wall_ms": summarize(pr["wall_ms"] for pr in pdf_runs),
            "loop_ms": summarize(pr["loop_ms"] for pr in pdf_runs),
            "per_page_pdf_ms": summarize(pg["pdf_ms"] for pr in pdf_runs for pg in pr["pages"]),
            "bytes": sum(f.stat().st_size for f in files), "files": len(files),
            "pages": sum(pdf_page_count(f) or 0 for f in files) or None,
        }

    # 2 + 5. warm screenshots across 20 slides, then hot reload / DOM mutation
    log("chromium: warm screenshots x20 + hot reload")
    _, p = drv.call("warm", timeout=900, slides=[str(s) for s in decks[20]], serve_root=str(tmp),
                    hot_page=pages["hot"], hot_slide=str(decks[0][0]), hot_iters=args.hot_iters)
    if p.get("ok"):
        res["warm_png"] = {
            "screenshot_ms": summarize(s["screenshot_ms"] for s in p["shots"]),
            "load_ms": summarize(s["load_ms"] for s in p["shots"]),
            "load_plus_screenshot_ms": summarize(s["load_ms"] + s["screenshot_ms"] for s in p["shots"]),
            "png_bytes_mean": statistics.fmean(s["png_bytes"] for s in p["shots"]),
            "slides": len(p["shots"]),
        }
        res["hot_reload"] = {
            "iframe_reload_ms": summarize(x["total_ms"] for x in p["reloads"]),
            "iframe_reload_automation_roundtrip_ms": summarize(x["automation_roundtrip_ms"] for x in p["reloads"]),
            "all_reloads_verified": all(x["verified"] for x in p["reloads"]) if p["reloads"] else False,
            "dom_text_mutation_ms": summarize(p["mutations"]),
            "iterations": args.hot_iters,
        }
    else:
        res["warm_png"] = res["hot_reload"] = {"error": p.get("error"), "detail": p.get("detail")}

    # 4 + 6. infinite canvas pan/zoom + process-tree RSS, fresh browser per size
    vw, vh = args.viewport
    res["canvas"] = {}
    for n in PAN_SIZES:
        log(f"chromium: {n}-artboard infinite canvas, {args.frames} rAF pan/zoom frames "
            f"({'headed' if args.headed else 'headless'})")
        _, p = drv.call("canvas", timeout=900, serve_root=str(tmp), canvas_page=pages[str(n)],
                        frames=args.frames, warmup=args.warmup_frames, vw=vw, vh=vh, dpr=args.dpr,
                        headed=args.headed, settle_ms=500)
        if not p.get("ok"):
            res["canvas"][str(n)] = {"error": p.get("error"), "detail": p.get("detail")}
            continue
        peak = max(p["rss_loaded"]["total_mb"], p["rss_after"]["total_mb"])
        res["canvas"][str(n)] = {
            "artboards": p["ready"]["artboards"], "artboards_rendered": p["ready"]["rendered"],
            "load_to_ready_ms": p["load_to_ready_ms"], "launch_ms": p["launch_ms"],
            "frame_ms": frame_summary(p["pan"]["deltas"]), "frames": len(p["pan"]["deltas"]),
            "viewport": [vw, vh], "dpr": args.dpr, "headed": p["headed"], "gpu": p["gpu"],
            "rss_loaded": p["rss_loaded"], "rss_after_panzoom": p["rss_after"],
            "rss_peak_sampled_mb": peak,
        }
    return res


# --------------------------------------------------------------------------
# Paper desktop: passive, read-only `ps` snapshot
# --------------------------------------------------------------------------


def paper_snapshot() -> dict[str, Any]:
    procs = _ps_table()
    root_re = re.compile(r"/Paper\.app/Contents/MacOS/Paper(?:\s|$)")
    roots = {p["pid"] for p in procs if root_re.search(p["args"])}
    if not roots:
        return {"status": "not running"}
    members = set(roots)
    grew = True
    while grew:
        grew = False
        for p in procs:
            if p["pid"] not in members and p["ppid"] in members:
                members.add(p["pid"])
                grew = True
    rows = [p for p in procs if p["pid"] in members]
    by_type: dict[str, float] = {}
    for p in rows:
        m = re.search(r"--type=(\S+)", p["args"])
        t = m[1] if m else ("main" if p["pid"] in roots else "other")
        by_type[t] = by_type.get(t, 0.0) + p["rss_kb"] / 1024
    snap: dict[str, Any] = {
        "status": "running",
        "total_rss_mb": sum(p["rss_kb"] for p in rows) / 1024,
        "process_count": len(rows),
        "by_type_mb": by_type,
        "largest_process_mb": max(p["rss_kb"] for p in rows) / 1024,
        "note": "observed snapshot of whatever Paper currently has open (uncontrolled workload); "
                "excludes the detached Squirrel ShipIt updater",
    }
    app = None
    m = re.search(r"^(.*?/Paper\.app)/Contents/MacOS/Paper", next(p["args"] for p in rows if p["pid"] in roots))
    if m:
        app = Path(m[1])
    if app:
        for key, plist in (("app_version", app / "Contents" / "Info.plist"),
                           ("electron_version", app / "Contents" / "Frameworks" / "Electron Framework.framework"
                            / "Resources" / "Info.plist")):
            try:
                with open(plist, "rb") as fh:
                    info = plistlib.load(fh)
                snap[key] = info.get("CFBundleShortVersionString") or info.get("CFBundleVersion")
            except (OSError, plistlib.InvalidFileException, ValueError):
                pass
    return snap


# --------------------------------------------------------------------------
# Report
# --------------------------------------------------------------------------


def g(d: Any, *path: Any) -> Any:
    for k in path:
        if isinstance(d, dict):
            d = d.get(k)
        else:
            return None
    return d


def bm(canvas: dict[str, Any], n: int, name: str) -> float | None:
    return g(canvas, "bench", str(n), "metrics", name, "value")


def build_comparison(canvas: dict[str, Any], chrom: dict[str, Any]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []

    def row(group: str, metric: str, unit: str, cv: Any, xv: Any, note: str = "", lower_is_better=True):
        ratio = None
        if isinstance(cv, (int, float)) and isinstance(xv, (int, float)) and cv > 0 and xv > 0:
            ratio = (xv / cv) if lower_is_better else (cv / xv)
        rows.append({"group": group, "metric": metric, "unit": unit, "napkin_canvas": cv, "chromium": xv,
                     "chromium_over_canvas": ratio, "note": note})

    row("Cold 1920x1080 PNG", "process wall time, median", "ms",
        g(canvas, "cold_shot", "wall_ms", "p50"), g(chrom, "cold_shot", "wall_ms", "p50"),
        "fresh process each run; Chromium includes runtime start + browser launch")
    row("Cold 1920x1080 PNG", "  Chromium: browser launch only", "ms", None,
        g(chrom, "cold_shot", "launch_ms", "p50"))
    row("Cold 1920x1080 PNG", "  Chromium: load + screenshot (no launch)", "ms", None,
        _sum(g(chrom, "cold_shot", "load_ms", "p50"), g(chrom, "cold_shot", "screenshot_ms", "p50")))

    row("Warm per-slide PNG", "render+encode, already-loaded slide (mean)", "ms",
        bm(canvas, 20, "warm_png_ms"), g(chrom, "warm_png", "screenshot_ms", "mean"),
        "napkin-canvas: `napkin bench` in-process; Chromium: page.screenshot over 20 slides")
    row("Warm per-slide PNG", "load/layout + render+encode (mean)", "ms",
        _sum(bm(canvas, 20, "layout_ms"), bm(canvas, 20, "warm_png_ms")),
        g(chrom, "warm_png", "load_plus_screenshot_ms", "mean"),
        "napkin-canvas derived = bench layout mean + PNG mean")

    row("20-slide vector PDF", "process wall time, median", "ms",
        g(canvas, "pdf20", "wall_ms", "p50"), g(chrom, "pdf20", "wall_ms", "p50"),
        "Chromium: one page.pdf per slide in a fresh browser")
    row("20-slide vector PDF", "in-process export (warm)", "ms",
        bm(canvas, 20, "pdf_total_ms"), g(chrom, "pdf20", "loop_ms", "p50"),
        "napkin-canvas from `napkin bench`; Chromium = goto+pdf loop, launch excluded")
    row("20-slide vector PDF", "output size", "KB",
        _kb(g(canvas, "pdf20", "bytes")), _kb(g(chrom, "pdf20", "bytes")),
        "napkin-canvas: 1 merged file; Chromium: sum of 20 single-page files (no merge)")

    for n in PAN_SIZES:
        c_mean, x = bm(canvas, n, "pan_mean_ms"), g(chrom, "canvas", str(n), "frame_ms")
        row(f"Pan/zoom {n} slides", "frame time mean", "ms", c_mean, g(x, "mean"))
        row(f"Pan/zoom {n} slides", "frame time p50", "ms", bm(canvas, n, "pan_p50_ms"), g(x, "p50"))
        row(f"Pan/zoom {n} slides", "frame time p95", "ms", bm(canvas, n, "pan_p95_ms"), g(x, "p95"))
        row(f"Pan/zoom {n} slides", "frame time p99", "ms", bm(canvas, n, "pan_p99_ms"), g(x, "p99"))
        c_fps = bm(canvas, n, "pan_fps") or (1000.0 / c_mean if c_mean else None)
        row(f"Pan/zoom {n} slides", "effective FPS (1000/mean)", "fps", c_fps, g(x, "fps_from_mean"),
            lower_is_better=False)

    row("Hot reload, 1 slide", "edit -> re-parse -> painted (median)", "ms",
        bm(canvas, 20, "hot_reload_ms"), g(chrom, "hot_reload", "iframe_reload_ms", "p50"),
        "Chromium: write file + iframe reload + next main-thread paint")
    row("Hot reload, 1 slide", "  Chromium: in-place DOM text edit (median)", "ms", None,
        g(chrom, "hot_reload", "dom_text_mutation_ms", "p50"),
        "incremental path, no re-parse; napkin-canvas has no equivalent in this run")

    for n in PAN_SIZES:
        c_rss = g(canvas, "bench", str(n), "time_l", "max_rss_mb") or bm(canvas, n, "peak_rss_mb")
        row(f"Memory, {n} slides", "peak RSS", "MB", c_rss, g(chrom, "canvas", str(n), "rss_peak_sampled_mb"),
            "napkin-canvas: /usr/bin/time -l max RSS of whole bench; Chromium: summed process-tree RSS")
    return rows


def _sum(*xs: Any) -> float | None:
    return sum(xs) if all(isinstance(x, (int, float)) for x in xs) else None


def _kb(b: Any) -> float | None:
    return b / 1024 if isinstance(b, (int, float)) else None


def fmt(v: Any, unit: str) -> str:
    if v is None:
        return "n/a"
    if not isinstance(v, (int, float)) or not math.isfinite(v):
        return str(v)
    if unit == "fps":
        return f"{v:,.0f} fps"
    digits = 2 if abs(v) < 10 else 1 if abs(v) < 100 else 0
    return f"{v:,.{digits}f} {unit}"


def print_table(rows: list[dict[str, Any]], paper: dict[str, Any], meta: dict[str, Any]) -> None:
    print()
    print("napkin-canvas vs Chromium DOM, identical generated HTML slides")
    print(f"  {meta.get('cpu', '?')} | macOS {meta.get('macos', '?')} | napkin-canvas {meta.get('canvas_version') or '?'}"
          f" | Chromium {meta.get('chromium_version') or 'n/a'}")
    head = f"{'Metric':<52} {'napkin-canvas':>14} {'Chromium DOM':>14} {'Chromium/canvas':>16}"
    print("=" * len(head))
    print(head)
    group = None
    for r in rows:
        if r["group"] != group:
            group = r["group"]
            print("-" * len(head))
            print(group)
        ratio = r["chromium_over_canvas"]
        rs = "" if ratio is None else f"{ratio:,.1f}x"
        if ratio is not None and r["unit"] == "fps":
            rs += " (fps)"
        chromium_only = r["napkin_canvas"] is None and r["metric"].lstrip().startswith("Chromium:")
        cv = "" if chromium_only else fmt(r["napkin_canvas"], r["unit"])
        print(f"  {r['metric']:<50} {cv:>14} {fmt(r['chromium'], r['unit']):>14} {rs:>16}")
    print("-" * len(head))
    if paper.get("status") == "running":
        types = ", ".join(f"{k} {v:,.0f}" for k, v in sorted(paper["by_type_mb"].items(), key=lambda kv: -kv[1]))
        ver = f" v{paper['app_version']}" if paper.get("app_version") else ""
        el = f", Electron {paper['electron_version']}" if paper.get("electron_version") else ""
        print(f"Paper desktop{ver}{el} (observed, uncontrolled workload): "
              f"{paper['total_rss_mb']:,.0f} MB RSS across {paper['process_count']} processes")
        print(f"  by type (MB): {types}")
    elif paper.get("status") == "skipped":
        print("Paper desktop: skipped (--skip-paper)")
    else:
        print("Paper desktop: not running (no observed footprint)")
    print("Ratios >1x mean napkin-canvas is faster / smaller (for fps: canvas fps / Chromium fps).")
    print()


CAVEATS = [
    "Both engines render byte-identical generated slide files (examples/demo-deck cycled to 4/20/50 copies, "
    "each with a unique trailing HTML comment so nothing can be deduplicated by content hash).",
    "Chromium is driven through Playwright (CDP). Cold timings therefore include the JS runtime start and "
    "Playwright import, and screenshot/PDF bytes cross the CDP pipe as base64; the launch/load/screenshot "
    "breakdown is reported separately so those costs can be discounted.",
    "Chromium gets its best case by default: --disable-frame-rate-limit and --disable-gpu-vsync, so rAF "
    "cadence measures throughput rather than display refresh. Pass --chromium-vsync for real-world pacing.",
    "Pan/zoom: napkin-canvas numbers come from `napkin bench` (its own camera path; `panZoom.backend` names what drew it). The "
    "Chromium page sweeps a comparable zoom-fit <-> 0.5x Lissajous path over N live iframes. rAF deltas "
    "reflect main-thread + commit/raster throughput; Chromium may still present low-res or checkerboarded "
    "tiles during motion, which rAF timing cannot see.",
    "GPU path: chromium.canvas.*.gpu.renderer records what Chromium actually used. On Apple Silicon, "
    "headless Chrome normally composites on the GPU via ANGLE/Metal; 'SwiftShader' there means software. "
    "`napkin bench` measures napkin-canvas on its own surface (see its output), so check both before "
    "reading the pan/zoom row as GPU-vs-GPU. Use --headed for Chromium in a visible window.",
    "Hot reload: napkin-canvas re-parses the whole file (in-process). Chromium's apples-to-apples path is "
    "file write + iframe reload + next main-thread paint; the in-place DOM text edit row is Chromium's "
    "incremental path (what Paper does while typing) and is shown for honesty, not compared.",
    "Memory: napkin-canvas is one process (peak RSS over the whole bench run). Chromium is the sum of RSS over "
    "its process tree, sampled after load and after pan/zoom; summed RSS double-counts shared framework "
    "pages, so it overstates Chromium somewhat. The Paper desktop figure is the same kind of sum for "
    "whatever Paper has open right now.",
    "Chromium PDF output is 20 single-page files (page.pdf cannot concatenate); no merge step is timed.",
]


def parse_viewport(s: str) -> tuple[int, int]:
    m = re.fullmatch(r"(\d+)[xX](\d+)", s)
    if not m:
        raise argparse.ArgumentTypeError("expected WIDTHxHEIGHT, e.g. 1440x900")
    return int(m[1]), int(m[2])


def main(argv: list[str] | None = None) -> int:
    global _KEEP_TEMP
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0],
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--json", metavar="PATH", help="write the full report as JSON")
    ap.add_argument("--canvas-bin", default=str(DEFAULT_CANVAS_BIN), help="canvas binary (default: %(default)s)")
    ap.add_argument("--deck", default=str(DEFAULT_DECK), help="source slide deck dir (default: %(default)s)")
    ap.add_argument("--runs", type=int, default=3, help="timed runs for cold/process metrics (default: 3)")
    ap.add_argument("--frames", type=int, default=120, help="pan/zoom frames per engine (default: 120)")
    ap.add_argument("--warmup-frames", type=int, default=10, help="discarded Chromium rAF warm-up frames")
    ap.add_argument("--hot-iters", type=int, default=10, help="hot-reload iterations (default: 10)")
    ap.add_argument("--viewport", type=parse_viewport, default=(1440, 900),
                    help="Chromium pan/zoom viewport, should match `napkin bench` (default: 1440x900)")
    ap.add_argument("--dpr", type=float, default=1.0, help="Chromium pan/zoom device scale factor (default: 1)")
    ap.add_argument("--playwright-dir", help=f"node_modules containing playwright (default: {DEFAULT_PLAYWRIGHT_DIR})")
    ap.add_argument("--chrome", help="Chromium/Chrome executable (default: Playwright's bundled build, else system Chrome)")
    ap.add_argument("--headed", action="store_true", help="run the Chromium pan/zoom test in a visible window (real GPU)")
    ap.add_argument("--chromium-vsync", action="store_true", help="keep Chromium's vsync/frame-rate limit on")
    ap.add_argument("--sizes", default="20,50",
                    help="comma-separated deck sizes for the pan/zoom and memory rows (default: 20,50)")
    ap.add_argument("--skip-canvas", action="store_true")
    ap.add_argument("--skip-chromium", action="store_true")
    ap.add_argument("--skip-paper", action="store_true")
    ap.add_argument("--keep-temp", action="store_true", help="keep generated decks, PNGs and PDFs for inspection")
    args = ap.parse_args(argv)
    global PAN_SIZES, DECK_SIZES
    try:
        PAN_SIZES = tuple(sorted({int(x) for x in args.sizes.split(",") if x.strip()}))
    except ValueError:
        ap.error("--sizes must be comma-separated integers, e.g. 20,50,200")
    if not PAN_SIZES or min(PAN_SIZES) < 1:
        ap.error("--sizes needs at least one positive integer")
    DECK_SIZES = tuple(sorted({4, 20, *PAN_SIZES}))
    _KEEP_TEMP = args.keep_temp
    if args.runs < 1 or args.frames < 2:
        ap.error("--runs must be >= 1 and --frames >= 2")

    binary = Path(args.canvas_bin).expanduser().resolve()
    if not args.skip_canvas and not binary.exists():
        print(f"error: napkin-canvas binary not found at {binary}\n"
              f"       build it first:  cd {REPO_ROOT} && scripts/build.sh\n"
              f"       (or pass --canvas-bin PATH, or --skip-canvas)", file=sys.stderr)
        return 2
    deck_src = Path(args.deck).expanduser().resolve()
    if not deck_src.is_dir():
        print(f"error: deck dir not found: {deck_src}", file=sys.stderr)
        return 2

    tmp = Path(tempfile.mkdtemp(prefix="bench-vs-chromium-"))
    _TEMP_DIRS.append(tmp)
    out = tmp / "out"
    out.mkdir()
    decks = build_decks(deck_src, tmp)
    pages = write_harness_pages(tmp, decks)
    log(f"generated decks of {', '.join(str(n) for n in DECK_SIZES)} slides from {deck_src} in {tmp}")

    report: dict[str, Any] = {
        "schema": "napkin-canvas/bench_vs_chromium/v1",
        "generated_at": _dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "run_id": RUN_ID,
        "environment": {
            "cpu": sh(["sysctl", "-n", "machdep.cpu.brand_string"]) or platform.processor(),
            "cores": sh(["sysctl", "-n", "hw.ncpu"]),
            "memory_gb": round(int(sh(["sysctl", "-n", "hw.memsize"]) or 0) / 2**30, 1),
            "macos": platform.mac_ver()[0] or platform.platform(),
            "python": platform.python_version(),
            "napkin_canvas_git": sh(["git", "-C", str(REPO_ROOT), "rev-parse", "--short", "HEAD"]),
            "napkin_canvas_dirty": bool(sh(["git", "-C", str(REPO_ROOT), "status", "--porcelain"])),
        },
        "config": {
            "source_deck": str(deck_src), "slide_px": [SLIDE_W, SLIDE_H], "runs": args.runs,
            "frames": args.frames, "chromium_warmup_frames": args.warmup_frames, "hot_iters": args.hot_iters,
            "chromium_viewport": list(args.viewport), "chromium_dpr": args.dpr, "headed": args.headed,
            "chromium_vsync": args.chromium_vsync,
        },
        "inputs": {str(n): [p.name for p in decks[n]] for n in DECK_SIZES},
    }

    try:
        if args.skip_canvas:
            report["napkin_canvas"] = {"status": "skipped"}
        else:
            report["napkin_canvas"] = bench_canvas(args, binary, decks, out)
        if args.skip_chromium:
            report["chromium"] = {"status": "skipped"}
        else:
            report["chromium"] = bench_chromium(args, tmp, decks, pages, out)
            if report["chromium"].get("status") == "skipped":
                log(f"chromium skipped: {report['chromium'].get('reason')}")
        report["paper_desktop"] = {"status": "skipped"} if args.skip_paper else paper_snapshot()
    except KeyboardInterrupt:
        print("\ninterrupted; cleaning up", file=sys.stderr)
        return 130

    report["comparison"] = build_comparison(report.get("napkin_canvas", {}), report.get("chromium", {}))
    report["caveats"] = CAVEATS
    if args.keep_temp:
        report["artifacts_dir"] = str(tmp)

    mapped = g(report, "napkin_canvas", "bench", "20", "metrics")
    if isinstance(mapped, dict) and isinstance(g(report, "napkin_canvas", "bench", "20", "raw"), dict):
        unmapped = sorted({"warm_png_ms", "hot_reload_ms", "pan_mean_ms", "pdf_total_ms"} - set(mapped))
        if unmapped:
            log(f"note: could not map `napkin bench --json` keys for {unmapped}; raw output is in the JSON report")

    meta = {**report["environment"], "canvas_version": g(report, "napkin_canvas", "version"),
            "chromium_version": g(report, "chromium", "browser_version")}
    print_table(report["comparison"], report["paper_desktop"], meta)
    for section in ("napkin_canvas", "chromium"):
        errs = _collect_errors(report.get(section))
        for where, msg in errs:
            print(f"! {section}.{where}: {msg}", file=sys.stderr)

    if args.json:
        path = Path(args.json).expanduser()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2, default=str) + "\n", encoding="utf-8")
        print(f"JSON report: {path}")
    return 0


def _collect_errors(d: Any, prefix: str = "") -> list[tuple[str, str]]:
    found: list[tuple[str, str]] = []
    if isinstance(d, dict):
        if "error" in d and isinstance(d["error"], str):
            found.append((prefix or "<root>", d["error"].splitlines()[0][:300]))
        for k, v in d.items():
            if k in ("raw", "detail"):
                continue
            found += _collect_errors(v, f"{prefix}.{k}" if prefix else k)
    return found


if __name__ == "__main__":
    sys.exit(main())
