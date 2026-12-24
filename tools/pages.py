#!/usr/bin/env -S uv run --quiet --with numpy --with pillow --with websockets python3
"""Compares a folder of whole pages with Chrome: every box, every line of text, every pixel.

    blood build --release pkg/reftest -o target/release/reftest
    tools/pages.py FOLDER                   # what differs, and what got worse since the last --keep
    tools/pages.py FOLDER deck-* -v         # some pages, with every difference
    tools/pages.py FOLDER --keep            # remember this run as the one to compare with

A page says its size in a comment, `<!-- size 1920 1080 -->` or `<!-- size 390 844 2 -->` with a scale;
the part of its name before the first `-` is its kind. Chrome's answers are kept in FOLDER/.chrome until the
page changes; pictures beside each other are written to FOLDER/.out. A page is right when no box is off by
more than half a pixel, every line of text shows the same place and width, and the pictures are alike."""
import argparse, asyncio, base64, collections, fnmatch, io, json, math, os, pathlib, re, shutil, subprocess, sys, tempfile, time
import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import chrome_guard  # noqa: E402

# For one page.
SECONDS = 90
OFF = 0.51
# Differing pixels of a right page: this share of all, and of the worst 32x32 tile.
SHARE, TILE = 0.001, 0.12

READY = """(async()=>{for(const a of document.getAnimations())try{a.finish()}catch(e){}
await document.fonts.ready;await Promise.all([...document.images].map(i=>i.decode().catch(()=>0)));
await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));await document.fonts.ready;return 1})()"""
MEASURE = r"""(async()=>{
for(const e of document.querySelectorAll('*')){const c=getComputedStyle(e);
if(c.display==='inline'&&!['img','svg'].includes(e.localName))continue;
if(e.closest('svg')&&e.localName!=='svg')continue;
const s=(k,v)=>{e.style.setProperty('transition','none','important');e.style.setProperty(k,v,'important')};
if(c.transform!=='none')s('transform','translate(0px)');if(c.translate!=='none')s('translate','0px');
if(c.rotate!=='none')s('rotate','0deg');if(c.scale!=='none')s('scale','1')}
await document.fonts.ready;
const f=x=>+x.toFixed(3),out=[];
const walk=(e,p)=>{const r=e.getBoundingClientRect(),c=getComputedStyle(e);
if(c.display!=='contents'&&!e.checkVisibility())return;
if(c.display!=='none'&&c.display!=='contents')out.push(['B',p,f(r.x),f(r.y),f(r.width),f(r.height),e.localName,e.getAttribute('class')||''].join('\t'));
if(e.localName==='svg')return;
let k=0,i=0;for(const n of e.childNodes){
if(n.nodeType===1)walk(n,p+'/'+i++);
else if(n.nodeType===3&&!(e.localName==='details'&&!e.open)&&n.data.replace(/[ \t\n\f\r]/g,'')){const q=k++;if(c.display==='none')continue;const g=document.createRange();g.selectNodeContents(n);
const v=getComputedStyle(e).writingMode!=='horizontal-tb';if(v)continue;
for(const b of g.getClientRects())if(b.width>0)out.push(['T',p,q,f(b.x),f(b.y),f(b.width),f(b.height),n.data.replace(/\s+/g,' ').slice(0,60)].join('\t'))}}};
walk(document.documentElement,'0');return out.join('\n')})()"""


def size_of(page):
    m = re.search(r"<!-- size (\d+) (\d+)(?: ([\d.]+))? -->", page.read_text(encoding="utf-8", errors="replace"))
    return (int(m[1]), int(m[2]), float(m[3] or 1)) if m else (1920, 1080, 1.0)


def tile_of(page):
    """The size of Chrome's tiles for a page: in one piece, because Chrome cuts curves where its tiles of 256 px meet,
    which moves their edges a little. No larger than needed: each layer of a page takes at least one."""
    w, h, k = size_of(page)
    return tuple(max(1, math.ceil(x * k / 512)) * 512 for x in (w, h))


async def ask(held, pages, out, done):
    import websockets
    port = held.dir / "profile/DevToolsActivePort"
    for _ in range(300):
        if port.exists() and len(port.read_text().split("\n")) >= 2:
            break
        await asyncio.sleep(0.1)
    else:
        raise SystemExit("Chrome does not start")
    number, path = port.read_text().split("\n")[:2]
    async with websockets.connect(f"ws://127.0.0.1:{number}{path}", max_size=None, ping_interval=None) as ws:
        state = {"id": 0, "session": None}

        async def call(method, wait=SECONDS, **params):
            state["id"] += 1
            me = state["id"]
            msg = {"id": me, "method": method, "params": params}
            if state["session"]:
                msg["sessionId"] = state["session"]
            await ws.send(json.dumps(msg))
            while True:
                got = json.loads(await asyncio.wait_for(ws.recv(), wait))
                if got.get("id") == me:
                    if "error" in got:
                        raise RuntimeError(f"{method}: {got['error']}")
                    return got["result"]

        async def go(url):
            await call("Page.navigate", url=url)
            for _ in range(400):
                try:
                    if await js("document.readyState", 3) == "complete" and await js("location.href", 3) == url:
                        break
                except asyncio.TimeoutError:
                    pass  # Chrome 159 forgets what it is asked while one page gives way to the next.
                await asyncio.sleep(0.05)

        async def js(text, wait=SECONDS):
            r = await call("Runtime.evaluate", wait, expression=text, awaitPromise=True, returnByValue=True)
            if "exceptionDetails" in r:
                raise RuntimeError(json.dumps(r["exceptionDetails"])[:500])
            return r["result"].get("value")

        target = (await call("Target.createTarget", url="about:blank"))["targetId"]
        state["session"] = (await call("Target.attachToTarget", targetId=target, flatten=True))["sessionId"]
        await call("Page.enable")
        # Nothing from the net, and at once: a request that hangs keeps a page from ever being complete. Not by
        # `urls`, whose patterns are looked for anywhere: a drawing in a `data:` address names http://www.w3.org.
        await call("Network.enable")
        await call("Network.setBlockedURLs", urlPatterns=[dict(urlPattern=u, block=True) for u in ("http://*:*/*", "https://*:*/*")])
        await call("Emulation.setEmulatedMedia", features=[dict(name="prefers-color-scheme", value="light")])

        async def one(page):
            w, h, k = size_of(page)
            await call("Emulation.setDeviceMetricsOverride", width=w, height=h, deviceScaleFactor=1, mobile=False)
            await go(page.as_uri())
            await js(READY)
            if k != 1:
                # The scale enlarges the picture and not the layout, as here: Chrome on a dense screen lays
                # out in its smaller pixels, and rounds the heights of lines to them.
                host = held.dir / "host.html"
                host.write_text(f"""<!doctype html><body style="margin:0;overflow:hidden"><iframe id="f" src="{page.as_uri()}"
                    style="border:0;display:block;width:{w}px;height:{h}px;transform-origin:0 0;transform:scale({k})"></iframe>""")
                await call("Emulation.setDeviceMetricsOverride", width=round(w * k), height=round(h * k), deviceScaleFactor=1, mobile=False)
                await go(host.as_uri())
                await js(f"f.contentWindow.eval({json.dumps(READY)})")
            png = base64.b64decode((await call("Page.captureScreenshot", format="png"))["data"])
            (out / f"{page.stem}.png").write_bytes(png)
            if k != 1:
                await call("Emulation.setDeviceMetricsOverride", width=w, height=h, deviceScaleFactor=1, mobile=False)
                await go(page.as_uri())
                await js(READY)
            (out / f"{page.stem}.txt").write_text(await js(MEASURE), encoding="utf-8")

        for page in pages:
            await asyncio.wait_for(one(page), SECONDS)
            done.add(page)


def record(pages, out):
    """Asks Chrome for the picture and the places of each page. A page it cannot draw is skipped, and `NAME.why` says why."""
    groups = collections.defaultdict(list)
    for p in pages:
        groups[tile_of(p)].append(p)
        for end in ("txt", "why"):
            (out / f"{p.stem}.{end}").unlink(missing_ok=True)
    for (w, h), left in groups.items():
        tries = 0
        while left:
            done, why = set(), None
            # Put together as with a graphics card, only in software: without one Chrome fades blurred backdrops at the right and at the
            # bottom when a page has more pixels than CSS px. Letters and shapes are drawn as without.
            with chrome_guard.Chrome("pages", [
                    "--use-angle=swiftshader", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist", "--disable-gpu-rasterization",
                    "--headless=new", "--use-mock-keychain", "--no-first-run", "--hide-scrollbars",
                    "--host-resolver-rules=MAP * ~NOTFOUND", "--font-render-hinting=none", "--disable-lcd-text", "--allow-file-access-from-files",
                    *(f"--{a}-{b}={v}" for a in ("default-tile", "max-untiled-layer") for b, v in (("width", w), ("height", h))),
                    "--force-color-profile=srgb", "--remote-debugging-port=0", "about:blank"]) as held:
                try:
                    asyncio.run(ask(held, left, out, done))
                except Exception as e:  # noqa: BLE001 - whatever it was, the next page may do
                    why = repr(e)
            left = [p for p in left if p not in done]
            tries = 1 if done else tries + 1
            if left and why and (held.too_much() or tries == 2 or "TimeoutError" in why):
                why = f"too much memory: {held.too_much()} MB" if held.too_much() else why
                print(f"Chrome cannot draw {left[0].name}: {why}", file=sys.stderr)
                (out / f"{left[0].stem}.why").write_text(why)
                left, tries = left[1:], 0


def newest(page, folder):
    """When the page or one of the files beside it that it names last changed."""
    text = page.read_text(encoding="utf-8", errors="replace")
    times = [page.stat().st_mtime]
    for ref in re.findall(r"""(?:href|src)=["']?([^"'#> ]+)""", text) + re.findall(r"""@import ["'](?:url\()?([^"')]+)""", text):
        f = page.parent / ref
        if "://" not in ref and len(ref) < 300 and f.is_file():
            times.append(f.stat().st_mtime)
    return max(times)


def read(path):
    boxes, texts, notes, cut = {}, collections.defaultdict(list), [], set()
    for line in path.read_text(encoding="utf-8").split("\n"):
        f = line.split("\t")
        if f[0] == "B":
            boxes[f[1]] = ([float(v) for v in f[2:6]], f[6], f[7] if len(f) > 7 else "")
        elif f[0] == "T":
            texts[f[1], f[2]].append(f[3:])
        elif f[0] in ("O", "N"):
            notes.append("  ".join(f))
        elif f[0] == "C":
            cut.add(f[1])
    return boxes, texts, notes, cut


def our_lines(runs):
    """[x, y, w] of each line a text shows, from its runs, which are split by font as well."""
    lines = collections.OrderedDict()
    for line, x, y, w, text in runs:
        x, y, w = float(x), float(y), float(w)
        if w <= 0:
            continue
        m = lines.setdefault((line, round(y)), [x, y, x + w, ""])
        m[0], m[2], m[3] = min(m[0], x), max(m[2], x + w), m[3] + text
    return [[a, y, b - a, t] for a, y, b, t in lines.values()]


def their_lines(rects):
    lines = []
    for x, y, w, _h, text in rects:
        x, y, w = float(x), float(y), float(w)
        # Parts of one line that directions or wrapped white space split.
        if lines and abs(lines[-1][1] - y) < 0.6:
            m = lines[-1]
            a, b = min(m[0], x), max(m[0] + m[2], x + w)
            m[0], m[2] = a, b - a
        else:
            lines.append([x, y, w, text])
    return lines


def compare(name, ours, chrome, out):
    """(boxes off, lines off, share of pixels, worst tile, [what is off])"""
    if not (ours / f"{name}.txt").exists() or not (ours / f"{name}.png").exists():
        return 9999, 9999, 1.0, 1.0, ["nothing was drawn"], []
    if not (chrome / f"{name}.txt").exists():
        why = chrome / f"{name}.why"
        return 9999, 9999, 1.0, 1.0, ["Chrome cannot draw it: " + (why.read_text() if why.exists() else "no answer")], []
    a, at, notes, cut = read(ours / f"{name}.txt")
    b, bt, _, _ = read(chrome / f"{name}.txt")
    said, boxes, lines = [], 0, 0
    # Of a <br> we keep no box; nothing looks at it.
    skip = {"head", "title", "link", "style", "meta", "script", "base", "template", "br"}
    for path, (r, tag, cls) in b.items():
        if tag in skip:
            continue
        label = f"{path} <{tag}{' ' + cls[:60] if cls else ''}>"
        if path not in a:
            if r[2] or r[3]:
                boxes += 1
                said.append(f"box  {label} is missing, Chrome has {r}")
            continue
        m = a[path][0]
        if path in cut:
            r = r[:2] + m[2:3] + r[3:]
        if max(abs(p - q) for p, q in zip(m, r)) > OFF:
            boxes += 1
            said.append(f"box  {label} {[round(v, 2) for v in m]} Chrome {[round(v, 2) for v in r]}")
    for path, (r, tag, _) in a.items():
        if path not in b and tag not in skip and r[2] and r[3] and not any(path.startswith(p + "/") and v[1] == "svg" for p, v in b.items()):
            boxes += 1
            said.append(f"box  {path} <{tag}> {r}, not in Chrome")
    for key, rects in bt.items():
        m, t = our_lines(at.get(key, [])), their_lines(rects)
        if b.get(key[0], (0, ""))[1] in ("option", "textarea"):
            continue
        if len(m) != len(t):
            lines += 1
            said.append(f"text {key[0]}#{key[1]} {len(m)} lines, Chrome {len(t)}: {rects[0][-1]!r}")
            continue
        # A first letter with a style of its own is the last run of its text for us and the first for Chrome.
        if len(m) > 1 and abs(m[0][0] - t[0][0]) > OFF:
            m, t = (sorted(v, key=lambda r: (round(r[1] / 4), r[0])) for v in (m, t))
        for i, (p, q) in enumerate(zip(m, t)):
            # Chrome counts a space that hangs at the end of a line in some places, we in others.
            if key[0] in cut and p[2] < q[2]:
                q[2] = p[2]
            if abs(p[0] - q[0]) > OFF or abs(p[2] - q[2]) > OFF and i == len(t) - 1 or abs(p[2] - q[2]) > 12 or abs(p[1] - q[1]) > 1.01:
                lines += 1
                said.append(f"text {key[0]}#{key[1]} line {i} {[round(v, 2) for v in p[:3]]} Chrome {[round(v, 2) for v in q[:3]]}: {p[3][:50]!r}")
                break
    x = np.asarray(Image.open(ours / f"{name}.png").convert("RGB")).astype(np.int16)
    y = np.asarray(Image.open(chrome / f"{name}.png").convert("RGB")).astype(np.int16)
    if x.shape != y.shape:
        return boxes, lines, 1.0, 1.0, said + [f"size {x.shape} Chrome {y.shape}"], notes
    d = np.abs(x - y).max(axis=2)
    bad = d > 24
    h, w = bad.shape
    pad = np.pad(bad, ((0, -h % 32), (0, -w % 32)))
    tiles = pad.reshape(pad.shape[0] // 32, 32, pad.shape[1] // 32, 32).mean(axis=(1, 3))
    faint = np.pad((d > 3) & ~bad, ((0, -h % 32), (0, -w % 32))).reshape(pad.shape[0] // 32, 32, -1, 32).mean(axis=(1, 3))
    share, worst = float(bad.mean()), float(tiles.max())
    if share > SHARE or worst > TILE:
        top = sorted(((tiles[j, i], i * 32, j * 32) for j, i in zip(*np.nonzero(tiles > TILE / 2))), reverse=True)[:5]
        said.append(f"pixels {share * 100:.3f}%, worst at " + " ".join(f"{i},{j}({v * 100:.0f}%)" for v, i, j in top))
    if (faint > 0.9).sum() >= 3:
        j, i = np.unravel_index(faint.argmax(), faint.shape)
        said.append(f"shade {(faint > 0.9).sum()} tiles of a slightly different colour, at {i * 32},{j * 32}: "
                    f"{x[j * 32 + 16 if j * 32 + 16 < h else j * 32, i * 32 + 16 if i * 32 + 16 < w else i * 32].tolist()} Chrome "
                    f"{y[j * 32 + 16 if j * 32 + 16 < h else j * 32, i * 32 + 16 if i * 32 + 16 < w else i * 32].tolist()}")
        worst = max(worst, 0.5)
    heat = np.stack([np.clip(d * 4, 0, 255)] * 3, axis=2)
    Image.fromarray(np.concatenate([x, y, heat], axis=1).astype(np.uint8)).save(out / f"{name}.png")
    return boxes, lines, share, worst, said, notes


def right(r):
    return r[0] == 0 and r[1] == 0 and r[2] <= SHARE and r[3] <= TILE


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("folder")
    a.add_argument("only", nargs="*")
    a.add_argument("-v", action="store_true")
    a.add_argument("--keep", action="store_true")
    a.add_argument("--reftest", default=str(HERE.parent / "target/release/reftest"))
    a.add_argument("--notes", action="store_true", help="reported overflows and files that did not load")
    o = a.parse_args()
    folder = pathlib.Path(o.folder).resolve()
    pages = [p for p in sorted(folder.glob("*.html")) if not o.only or any(fnmatch.fnmatch(p.stem, g) for g in o.only)]
    chrome, out, ours = folder / ".chrome", folder / ".out", folder / ".ours"
    for d in (chrome, out, ours):
        d.mkdir(exist_ok=True)
    def answer(p):
        return max((f.stat().st_mtime for f in (chrome / f"{p.stem}.txt", chrome / f"{p.stem}.why") if f.exists()), default=0)
    stale = [p for p in pages if answer(p) < newest(p, folder)]
    if stale:
        record(stale, chrome)
    for p in pages:
        for end in ("png", "txt"):
            (ours / f"{p.stem}.{end}").unlink(missing_ok=True)
    listing = ours / "list"
    listing.write_text("".join(f"{p.stem}\t{p}\t{w}\t{h}\t{k}\n" for p in pages for w, h, k in [size_of(p)]))
    r = subprocess.run([o.reftest, "--pages", str(listing), str(ours)], capture_output=True, text=True, timeout=1200)
    if r.returncode or r.stderr.strip():
        print(f"reftest: exit {r.returncode}\n{r.stderr.strip()[-3000:]}")
    kept_file = folder / ".kept.json"
    kept = json.loads(kept_file.read_text()) if kept_file.exists() else {}
    kinds, worse = collections.OrderedDict(), []
    for p in pages:
        res = compare(p.stem, ours, chrome, out)
        k = kinds.setdefault(p.stem.split("-")[0], [0, 0])
        k[0] += 1
        k[1] += right(res)
        old = kept.get(p.stem)
        if old and (res[0] > old[0] or res[1] > old[1] or res[2] > old[2] * 1.05 + 0.0002 or right(old) and not right(res)):
            worse.append(f"{p.stem}: boxes {old[0]}->{res[0]}, lines {old[1]}->{res[1]}, pixels {old[2] * 100:.3f}->{res[2] * 100:.3f}%")
        kept[p.stem] = res[:4]
        if not right(res) or o.v:
            print(f"{'ok ' if right(res) else 'BAD'} {p.stem}: {res[0]} boxes, {res[1]} lines, {res[2] * 100:.3f}% pixels, worst tile {res[3] * 100:.0f}%")
            for s in res[4][: None if o.v else 5]:
                print("     ", s)
        if o.notes and res[5]:
            print(f"    {p.stem} notes:")
            for s in res[5]:
                print("     ", s)
    print("\n".join(f"{k:14} {n:3} pages {g:3} right" for k, (n, g) in kinds.items()))
    print(f"{'all':14} {sum(n for n, _ in kinds.values()):3} pages {sum(g for _, g in kinds.values()):3} right")
    if worse:
        print("WORSE than kept:\n  " + "\n  ".join(worse))
    if o.keep:
        kept_file.write_text(json.dumps(kept, indent=0))
    sys.exit(1 if worse else 0)


if __name__ == "__main__":
    main()
