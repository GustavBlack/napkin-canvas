#!/usr/bin/env -S uv run --quiet --with numpy --with pillow python3
"""Compares screenshots and layout boxes of pages: this build, another build of `napkin`, and Chrome.

    tools/parity.py --napkin BIN [--reference BIN] [--chrome] [--out DIR] page.html...

For each pair it prints the share of pixels that differ by more than 24 of 255 in any channel, the
mean difference, and the largest box differences. Pictures are laid side by side in DIR."""
import argparse, json, os, pathlib, subprocess, sys
import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent


def shot(binary, page, out):
    r = subprocess.run([binary, "shot", str(page), "-o", str(out)], capture_output=True, text=True, env=ENV)
    if r.returncode:
        print(f"  {binary}: {r.stderr.strip()[:300]}")
    return r.returncode == 0


def elements(binary, page):
    r = subprocess.run([binary, "inspect", str(page), "--limit", "5000"], capture_output=True, text=True, env=ENV)
    return json.loads(r.stdout)["elements"] if r.returncode == 0 else []


def pixels(path):
    return np.asarray(Image.open(path).convert("RGB")).astype(np.int16)


def difference(a, b, out):
    x, y = pixels(a), pixels(b)
    if x.shape != y.shape:
        return f"size {x.shape[1]}x{x.shape[0]} against {y.shape[1]}x{y.shape[0]}"
    d = np.abs(x - y).max(axis=2)
    heat = np.stack([np.clip(d * 4, 0, 255)] * 3, axis=2)
    Image.fromarray(np.concatenate([x, y, heat], axis=1).astype(np.uint8)).save(out)
    return f"{(d > 24).mean() * 100:6.3f}% of pixels, mean {np.abs(x - y).mean():.3f}"


def box_differences(name, mine, theirs):
    """Pairs up elements in order; both lists leave out <head> and the inside of <svg>."""
    if len(mine) != len(theirs):
        print(f"  boxes against {name}: {len(mine)} elements against {len(theirs)}")
    worst = []
    for m, t in zip(mine, theirs):
        if m[0] != t[0]:
            print(f"  boxes against {name}: order differs at {m[1]} / {t[1]}")
            return
        worst.append((max(abs(p - q) for p, q in zip(m[2], t[2])), m[1], m[2], t[2]))
    worst.sort(key=lambda w: -w[0])
    off = [w for w in worst if w[0] > 0.51]
    print(f"  boxes against {name}: {len(off)} of {len(worst)} differ by more than half a pixel")
    for w in off[:6]:
        print(f"      {w[0]:8.2f}  {w[1]}  {[round(v, 1) for v in w[2]]}  {[round(v, 1) for v in w[3]]}")


def ours(found):
    return [(e["tag"], e["selector"], [e["rect"][k] for k in "xywh"]) for e in found]


def chrome_boxes(path):
    skip = {"head", "title", "link", "style", "meta", "script", "base", "template", "noscript"}
    out, inside = [], None
    for b in json.loads(path.read_text()):
        if inside and b["path"].startswith(inside + "/"):
            continue
        inside = b["path"] if b["tag"] == "svg" else None
        if b["tag"] not in skip:
            out.append((b["tag"], b["tag"] + "".join("." + c for c in b["class"].split()), [b[k] for k in "xywh"]))
    return out


a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument("--napkin", required=True)
a.add_argument("--reference")
a.add_argument("--chrome", action="store_true")
a.add_argument("--out", default="/tmp/parity")
a.add_argument("pages", nargs="+")
o = a.parse_args()
out = pathlib.Path(o.out)
out.mkdir(parents=True, exist_ok=True)
ENV = dict(os.environ, HOME=os.environ["HOME"], NAPKIN_HOME=str(out / "home"))
for page in map(pathlib.Path, o.pages):
    name = f"{page.parent.name}-{page.stem}"
    print(name)
    mine = out / f"{name}.ours.png"
    if not shot(o.napkin, page, mine):
        continue
    w, h = Image.open(mine).size
    boxes = ours(elements(o.napkin, page))
    if o.reference:
        theirs = out / f"{name}.other.png"
        if theirs.exists() or shot(o.reference, page, theirs):
            print("  pixels against reference:", difference(mine, theirs, out / f"{name}.vs-other.png"))
            box_differences("reference", boxes, ours(elements(o.reference, page)))
    if o.chrome:
        theirs, found = out / f"{name}.chrome.png", out / f"{name}.chrome.json"
        if not theirs.exists():
            subprocess.run([sys.executable, str(HERE / "chrome_ref.py"), str(page), "-W", str(w), "-H", str(h), "--png", str(theirs), "--boxes", str(found)], check=True)
        print("  pixels against Chrome:", difference(mine, theirs, out / f"{name}.vs-chrome.png"))
        box_differences("Chrome", boxes, chrome_boxes(found))
