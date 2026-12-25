#!/usr/bin/env -S uv run --quiet --with numpy --with pillow --with pymupdf --with pikepdf --with websockets python3
"""Compares the PDF of each page with our own picture of it: a PDF must show, say and link the same.

    tools/pdf_pages.py FOLDER                        # one line for each page
    tools/pdf_pages.py FOLDER deck-* -o out.json     # some pages, with everything that was found
    tools/pdf_pages.py FOLDER --chrome               # asks Chrome first for the words and links of the pages (FOLDER/.text)

`napkin shot` is the judge. MuPDF and poppler draw the PDF at the same size. Readers smooth edges in their own way, so a
pixel counts as far off only when it is unlike all nine pixels around its place in the other picture. What is far off in
both readers is ours; what is far off in one is most likely that reader's.

  mean   average difference of all pixels, 0 to 255: MuPDF/poppler
  far    pixels far off, in thousandths of the page: MuPDF/poppler/both. Those on letters are left out unless they fill a
         tenth of a square: strokes of letters are moved to whole pixels here and by no reader. `letters` is their share
  worst  the worst square of 32 px for both: its share of pixels far off, and where it is in CSS px
  flat   percent of the page that is a picture made for the PDF, because PDF has no words for what is there
  words  lost+added of the words of the page, the same for signs whatever the spaces between them, and how much of the
         order is kept (the better of the two readers); NAMELESS are glyphs copied as a control character

A page says its size in a comment `<!-- size W H [SCALE] -->`; or a picture NAME.png beside it has the size.
Pictures of pages that differ go to --keep. Every program started here is held to --mb of memory and --seconds."""
import argparse, collections, concurrent.futures, ctypes, difflib, fnmatch, json, os, pathlib, re, signal, subprocess, sys, tempfile, time, unicodedata

HERE = pathlib.Path(__file__).resolve().parent
NEAR, TILE = 40, 32
# A page is right below these: thousandths of the page, and the share of its worst square.
SHARE, WORST = 0.3, 0.10
PX = 2  # CSS px for one point of the PDF (PDF_POINTS_PER_CSS_PX).
MADE_AT = 150 / 72 / PX  # Pixels for one CSS px in pictures the export makes (PDF_RASTER_DPI).


def footprint(pid):
    """The most memory a process ever had by macOS's own count, in MB: without shared pages of the system, which resident
    memory has. Also of one that has ended, until it is waited for. None where there is no such count."""
    if sys.platform != "darwin":
        return None
    record = (ctypes.c_uint64 * 64)()  # rusage_info_v4; 30 is ri_lifetime_max_phys_footprint
    failed = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage(pid, 4, ctypes.byref(record))
    return None if failed else record[30] / (1 << 20)


def held(args, seconds, mb, env=None):
    """Runs a program in a group of its own and ends the group when it takes too long or too much.
    (exit code or why it was ended, output, MB resident at most, seconds, MB of `footprint`)"""
    with tempfile.TemporaryFile() as out:
        t = time.monotonic()
        # The limit of processor time holds even when this script is killed.
        p = subprocess.Popen(["sh", "-c", f'ulimit -t {int(seconds) * 4}; exec "$@"', "sh", *map(str, args)], stdin=subprocess.DEVNULL, stdout=out, stderr=out, env=env, start_new_session=True)
        why, look = None, t + 0.25
        while True:
            now = time.monotonic()
            if os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT):
                break
            if now - t > seconds:
                why = f"took over {seconds} s"
            elif now > look:
                look = now + 0.25
                rows = [l.split() for l in subprocess.run(["ps", "-axo", "pgid=,rss="], capture_output=True, text=True).stdout.splitlines()]
                if sum(int(r[1]) for r in rows if r[0] == str(p.pid)) > mb * 1024:
                    why = f"took over {mb} MB"
            if why:
                os.killpg(p.pid, signal.SIGKILL)
                os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOWAIT)
                break
            time.sleep(0.005)
        own = footprint(p.pid)
        _, status, used = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        peak = used.ru_maxrss / (1 << 20 if sys.platform == "darwin" else 1 << 10)
        return why or p.returncode, out.read().decode(errors="replace"), peak, time.monotonic() - t, own


def size_of(page):
    m = re.search(r"<!-- size (\d+) (\d+)(?: ([\d.]+))? -->", page.read_text(encoding="utf-8", errors="replace"))
    if m:
        return int(m[1]), int(m[2]), float(m[3] or 1)
    png = page.with_suffix(".png")
    if png.exists():
        head = png.read_bytes()[16:24]
        return int.from_bytes(head[:4], "big"), int.from_bytes(head[4:], "big"), 1.0
    return None


# ---- In a process of its own: reading one PDF


def around(a, pick):
    import numpy as np
    for axis in (0, 1):
        b = np.pad(a, [(1, 1) if i == axis else (0, 0) for i in range(3)], mode="edge")
        n = a.shape[axis]
        a = pick(pick(b.take(range(0, n), axis), b.take(range(1, n + 1), axis)), b.take(range(2, n + 2), axis))
    return a


def far(a, b):
    import numpy as np
    low, high = np.minimum, np.maximum
    x = (a > around(b, high) + NEAR) | (a < around(b, low) - NEAR) | (b > around(a, high) + NEAR) | (b < around(a, low) - NEAR)
    return x.any(2)


def squares(bad, k):
    """The worst square: (share, x, y) in CSS px."""
    import numpy as np
    n = max(1, round(TILE * k))
    h, w = bad.shape
    t = np.pad(bad, ((0, -h % n), (0, -w % n))).reshape(-(-h // n), n, -(-w // n), n).mean((1, 3))
    y, x = np.unravel_index(t.argmax(), t.shape)
    return [round(float(t[y, x]), 3), int(x * n / k), int(y * n / k)]


def crowded(bad, k):
    """Where the square around a pixel is a tenth full of such pixels."""
    import numpy as np
    n = max(1, round(TILE * k))
    h, w = bad.shape
    t = np.pad(bad, ((0, -h % n), (0, -w % n))).reshape(-(-h // n), n, -(-w // n), n).mean((1, 3)) > WORST
    return t.repeat(n, 0).repeat(n, 1)[:h, :w]


def covered(rects, w, h):
    """The share of a page of w by h that rectangles cover together, on a grid of 2 px."""
    import numpy as np
    g = np.zeros((h // 2 + 1, w // 2 + 1), bool)
    for l, t, r, b in rects:
        g[max(0, round(t / 2)):max(0, round(b / 2)), max(0, round(l / 2)):max(0, round(r / 2))] = True
    return float(g.mean())


def read(pdf, shot, ppm, words, keep, k):
    import numpy as np, pikepdf, pymupdf
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None
    r = {}
    top = Image.open(shot).convert("RGBA")
    white = Image.new("RGBA", top.size, "white")
    want = np.asarray(Image.alpha_composite(white, top).convert("RGB")).astype(np.int16)
    h, w = want.shape[:2]
    pymupdf.TOOLS.reset_mupdf_warnings()
    pymupdf.TOOLS.mupdf_display_errors(False)
    doc = pymupdf.open(pdf)
    page = doc[0]
    r["size"] = [round(page.rect.width * PX, 2), round(page.rect.height * PX, 2)]
    m = page.get_pixmap(matrix=pymupdf.Matrix(w / page.rect.width, h / page.rect.height), alpha=False)
    got = {"mupdf": np.frombuffer(m.samples, np.uint8).reshape(m.h, m.w, 3).astype(np.int16), "poppler": np.asarray(Image.open(ppm).convert("RGB")).astype(np.int16)}
    bad, letters = {}, {}
    on = np.zeros((h, w), bool)
    zx, zy = w / page.rect.width, h / page.rect.height
    for q in page.get_text("words"):
        on[max(0, int(q[1] * zy) - 2):int(q[3] * zy) + 3, max(0, int(q[0] * zx) - 2):int(q[2] * zx) + 3] = True
    for n, a in got.items():
        if a.shape != want.shape:
            r[n] = {"wrong": f"{a.shape[1]}x{a.shape[0]} for {w}x{h}"}
            continue
        bad[n] = far(want, a)
        letters[n] = bad[n] & on & ~crowded(bad[n], k)
        bad[n] &= ~letters[n]
        r[n] = {"mean": round(float(np.abs(want - a).mean()), 3), "far": round(float(bad[n].mean()) * 1000, 3), "worst": squares(bad[n], k), "letters": round(float(letters[n].mean()) * 1000, 3)}
    if len(bad) == 2:
        both = bad["mupdf"] & bad["poppler"]
        r["both"] = {"far": round(float(both.mean()) * 1000, 3), "worst": squares(both, k)}
        if keep and (max(r[n]["far"] for n in bad) > SHARE or max(r[n]["worst"][0] for n in bad) > WORST):
            marks = np.stack([255 - 255 * bad["poppler"], 255 - 255 * both, 255 - 255 * bad["mupdf"]], 2).astype(np.uint8)
            row = [want.astype(np.uint8), got["mupdf"].astype(np.uint8), got["poppler"].astype(np.uint8), marks]
            Image.fromarray(np.concatenate(row, 1)).save(keep)
    r["says"] = pymupdf.TOOLS.mupdf_warnings()[:300]
    # Pictures
    made, real = [], []
    for i in page.get_image_info():
        a, b, c, d = i["transform"][:4]
        wide, tall = (abs(a) + abs(b)) * PX, (abs(c) + abs(d)) * PX
        box = [x * PX for x in i["bbox"]]
        # As many pixels as the export gives a picture it makes, and not those of an image in its own size.
        ours = all(abs(n - x * MADE_AT) < 1.6 and abs(n - x) > 0.05 for n, x in ((i["width"], wide), (i["height"], tall)))
        (made if ours else real).append(box)
    r["flat"] = round(covered(made, int(w / k), int(h / k)) * 100, 2)
    r["made"], r["made_at"] = len(made), sorted([[round(x) for x in b] for b in made], key=lambda b: -(b[2] - b[0]) * (b[3] - b[1]))[:12]
    r["images"] = len(real)
    r["big"] = sorted(((len(file_stream), str(o.get("/Subtype") or o.get("/Type") or "")) for o, file_stream in streams(pdf)), reverse=True)[:3]
    # Fonts
    r["fonts"], r["loose"] = 0, []
    file = pikepdf.open(pdf)
    for o in file.objects:
        if not isinstance(o, pikepdf.Dictionary) or o.get("/Type") != "/Font" or o.get("/Subtype") in ("/CIDFontType0", "/CIDFontType2"):
            continue
        r["fonts"] += 1
        if o.Subtype == "/Type3":
            r["type3"] = r.get("type3", 0) + 1
            continue
        d = o.DescendantFonts[0].get("/FontDescriptor") if "/DescendantFonts" in o else o.get("/FontDescriptor")
        if d is None or not any(f in d for f in ("/FontFile", "/FontFile2", "/FontFile3")):
            r["loose"].append(str(o.get("/BaseFont")))
    r["links"] = sorted({l["uri"] for l in page.get_links() if l.get("uri")})
    if words:
        said = json.loads(pathlib.Path(words).read_text())
        texts = {"mupdf": page.get_text(), "poppler": held(["pdftotext", "-enc", "UTF-8", pdf, "-"], 60, 1000)[1]}
        r["asks"] = said.get("asks")
        r["text"] = {n: against(said["text"], t) for n, t in texts.items()}
        want = {u.rstrip("/") for u in said["links"]}
        have = {u.rstrip("/") for u in r["links"]}
        r["links_lost"], r["links_added"] = sorted(want - have)[:20], sorted(have - want)[:20]
    print("\n" + json.dumps(r))


def tokens(text):
    """Words; signs of scripts without spaces one by one."""
    out = []
    # Not the case: `::first-line` and the like change it.
    for w in text.casefold().split():
        part = ""
        for c in w:
            if "\u2e80" <= c <= "\u9fff" or "\uac00" <= c <= "\ud7af" or "\uf900" <= c <= "\ufaff" or "\uff00" <= c <= "\uffef" or c >= "\U00020000":
                if part:
                    out.append(part)
                out.append(c)
                part = ""
            elif unicodedata.category(c) not in ("Cf", "Cc") and c != "\ufffd":
                part += c
        if part:
            out.append(part)
    return out


def streams(pdf):
    import pikepdf
    file = pikepdf.open(pdf)
    return [(o, o.read_raw_bytes()) for o in file.objects if isinstance(o, pikepdf.Stream)]


def against(want, got):
    a, b = tokens(want), tokens(got)
    ca, cb = collections.Counter(a), collections.Counter(b)
    lost, added = ca - cb, cb - ca
    la, lb = collections.Counter("".join(a)), collections.Counter("".join(b))
    # The order of the words both have, whatever else is lost.
    both = ca & cb
    def common(s):
        left, o = both.copy(), []
        for x in s:
            if left[x] > 0:
                left[x] -= 1
                o.append(x)
        return o
    x, y = common(a), common(b)
    kept = sum(m.size for m in difflib.SequenceMatcher(None, x, y, autojunk=False).get_matching_blocks()) / len(x) if x else 1.0
    return {"words": len(a), "lost": sum(lost.values()), "added": sum(added.values()), "order": round(kept, 3), "signs_lost": sum((la - lb).values()),
            "signs_added": sum((lb - la).values()), "nameless": sum(unicodedata.category(c) == "Cc" and c not in "\n\r\t\f" or c == "\ufffd" for c in got), "lost_words": list(lost)[:12], "added_words": list(added)[:12]}


# ---- What Chrome says is on the page

SAID = r"""(async()=>{await document.fonts.ready;const out=[],links=new Set(),W=innerWidth,H=innerHeight;
const room=e=>{let b=[0,0,W,H];for(let p=e;p&&p.nodeType===1;p=p.parentElement){const c=getComputedStyle(p);
if(p!==document.documentElement&&p!==document.body&&(c.overflowX!=='visible'||c.overflowY!=='visible')&&c.display!=='inline'){const r=p.getBoundingClientRect();
b=[Math.max(b[0],r.left),Math.max(b[1],r.top),Math.min(b[2],r.right),Math.min(b[3],r.bottom)]}
if(c.position==='fixed')break}return b};
const inside=(r,b)=>{const x=(r.left+r.right)/2,y=(r.top+r.bottom)/2;return r.width>0&&x>b[0]&&x<b[2]&&y>b[1]&&y<b[3]};
const seen=e=>e.checkVisibility({visibilityProperty:true,opacityProperty:true});
const walk=n=>{if(n.nodeType===1){const t=n.localName;if(['script','style','template','noscript','title','desc','defs','symbol','head','option','iframe','metadata'].includes(t))return;
if(['input','textarea'].includes(t)){if(seen(n)&&!['checkbox','radio','range','color','hidden','file','password'].includes(n.type)&&inside(n.getBoundingClientRect(),room(n)))out.push(n.value||n.placeholder||'');return}
if(t==='select'){if(seen(n)&&n.selectedOptions[0]&&inside(n.getBoundingClientRect(),room(n)))out.push(n.selectedOptions[0].text);return}
if(t==='a'&&seen(n)){const u=n.href&&n.href.baseVal!==undefined?n.href.baseVal:n.href;if(/^(https?|mailto|tel):/.test(u)){const b=room(n);if([...n.getClientRects(),...[...n.querySelectorAll('*')].flatMap(x=>[...x.getClientRects()])].some(r=>r.right>b[0]&&r.left<b[2]&&r.bottom>b[1]&&r.top<b[3]&&r.width>0&&r.height>0))links.add(u)}}
for(const c of n.childNodes)walk(c);if(n.shadowRoot)for(const c of n.shadowRoot.childNodes)walk(c);return}
if(n.nodeType!==3)return;if(!n.data.trim()){out.push(' ');return}const e=n.parentElement;if(!e||!seen(e))return;const c=getComputedStyle(e),b=room(e),v=c.writingMode!=='horizontal-tb';
if(parseFloat(c.fontSize)===0)return;
const g=document.createRange();let s='',last=null;const seg=[...new Intl.Segmenter().segment(n.data)];
for(const q of seg){g.setStart(n,q.index);g.setEnd(n,q.index+q.segment.length);const r=[...g.getClientRects()].find(r=>r.width>0&&r.height>0);
if(!r||!inside(r,b)){if(/\s/.test(q.segment))s+=' ';continue}
const line=v?r.left:r.top;if(last!==null&&Math.abs(line-last)>Math.max(3,(v?r.width:r.height)*.6))s+='\n';last=line;s+=q.segment}
const t=c.textTransform;s=t.includes('uppercase')?s.toLocaleUpperCase(document.documentElement.lang||'en'):t.includes('lowercase')?s.toLowerCase():t.includes('capitalize')?s.replace(/(^|[\s(\-])(\p{L})/gu,(m,a,z)=>a+z.toUpperCase()):s;
if(!s.trim())return;const nl=e.closest('svg')?'\n':'';out.push(nl+(/^\s/.test(s)?' ':'')+s.trim()+(/\s$/.test(s)?' ':'')+nl);
};
const block=n=>{if(n.nodeType===1){const d=getComputedStyle(n).display;return !(d==='inline'||d==='contents')||n.localName==='br'}return false};
// A new line wherever a box begins or ends.
const go=n=>{if(n.nodeType===1&&block(n)){out.push('\n');const k=out.length;if(n.localName==='svg'||n.closest&&n.closest('svg')){walk(n)}else if(['input','textarea','select'].includes(n.localName)){walk(n)}else{if(n.localName==='a')mark(n);for(const c of n.childNodes)go(c)}out.push('\n')}
else if(n.nodeType===1&&!['script','style','template','noscript','title'].includes(n.localName)&&!n.closest('svg')){if(n.localName==='a')mark(n);for(const c of n.childNodes)go(c)}else walk(n)};
const mark=n=>{if(!seen(n)||!/^(https?|mailto|tel):/.test(n.href))return;const b=room(n);if([n,...n.querySelectorAll('*')].flatMap(x=>[...x.getClientRects()]).some(r=>r.right>b[0]&&r.left<b[2]&&r.bottom>b[1]&&r.top<b[3]&&r.width>0&&r.height>0))links.add(n.href)};
go(document.body);
const asks={};for(const e of document.querySelectorAll('*')){const c=getComputedStyle(e),r=e.getBoundingClientRect();if(!r.width||!r.height)continue;for(const [k,v] of [['filter',c.filter],['backdrop',c.backdropFilter],['blend',c.mixBlendMode==='normal'?'none':c.mixBlendMode]])if(v&&v!=='none'){const n=k+' '+(v.match(/[a-z-]+(?=\()/g)||[v]).filter(x=>!/^(rgba?|color|oklch|oklab|lab|hsla?)$/.test(x)).join('+');asks[n]=(asks[n]||0)+1}}
return JSON.stringify({asks,text:out.join('').replace(/[ \t]*\n\s*/g,'\n').trim(),links:[...links]})})()"""


def ask_chrome(pages, out):
    import asyncio, websockets
    sys.path.insert(0, str(HERE))
    import chrome_guard

    async def talk(held_chrome, todo):
        port = held_chrome.dir / "profile/DevToolsActivePort"
        for _ in range(300):
            if port.exists() and len(port.read_text().split("\n")) >= 2:
                break
            await asyncio.sleep(0.1)
        number, path = port.read_text().split("\n")[:2]
        async with websockets.connect(f"ws://127.0.0.1:{number}{path}", max_size=None, ping_interval=None) as ws:
            n, session = 0, None

            async def call(method, **params):
                nonlocal n
                n += 1
                await ws.send(json.dumps({"id": n, "method": method, "params": params} | ({"sessionId": session} if session else {})))
                while True:
                    got = json.loads(await asyncio.wait_for(ws.recv(), 20))
                    if got.get("id") == n:
                        if "error" in got or "exceptionDetails" in got.get("result", {}):
                            raise RuntimeError(str(got)[:400])
                        return got["result"]

            target = (await call("Target.createTarget", url="about:blank"))["targetId"]
            session = (await call("Target.attachToTarget", targetId=target, flatten=True))["sessionId"]
            await call("Page.enable")
            # Nothing from the web: a page that asks for a font there would wait for it.
            await call("Network.enable")
            await call("Network.setBlockedURLs", urlPatterns=[dict(urlPattern=u, block=True) for u in ("http://*:*/*", "https://*:*/*")])
            while todo:
                page = todo[0]
                w, h, _ = size_of(page) or (1920, 1080, 1)
                await call("Emulation.setDeviceMetricsOverride", width=w, height=h, deviceScaleFactor=1, mobile=False)
                await call("Page.navigate", url=page.as_uri())
                for _ in range(200):
                    try:
                        r = await call("Runtime.evaluate", expression="document.readyState+location.href", returnByValue=True)
                        if r["result"].get("value") == "complete" + page.as_uri():
                            break
                    except asyncio.TimeoutError:
                        pass
                    await asyncio.sleep(0.05)
                r = await call("Runtime.evaluate", expression=SAID, awaitPromise=True, returnByValue=True)
                (out / f"{page.stem}.json").write_text(r["result"]["value"], encoding="utf-8")
                todo.pop(0)

    out.mkdir(exist_ok=True)
    todo = [p for p in pages if not (out / f"{p.stem}.json").exists() or (out / f"{p.stem}.json").stat().st_mtime < p.stat().st_mtime]
    failed = collections.Counter()
    while todo:
        first = todo[0]
        try:
            with chrome_guard.Chrome("words", ["--headless=new", "--remote-debugging-port=0", "--use-mock-keychain", "--no-first-run", "--hide-scrollbars", "--mute-audio", "--allow-file-access-from-files",
                                               "--disable-background-networking", "--no-sandbox", "about:blank"]) as c:
                asyncio.run(talk(c, todo))
        except Exception as e:
            page = todo[0]
            failed[page] += 1
            if failed[page] >= 3:
                print(f"no words from Chrome for {page.name}: {type(e).__name__} {str(e)[:200]}", flush=True)
                todo.pop(0)


# ---- Everything about one page


def one(page, a, tmp):
    r = {"page": page.stem}
    size = size_of(page)
    k = size[2] if size else 1.0
    at = ["--width", size[0], "--height", size[1]] if size else []
    pdf, png, ppm = (tmp / f"{page.stem}.{x}" for x in ("pdf", "png", "drawn"))
    home = tmp / "home"
    env = dict(os.environ, HOME=str(home), NAPKIN_HOME=str(home / ".napkin"))
    code, said, *_ = held([a.napkin, "shot", page, "-o", png, "--scale", k, *at], a.seconds, a.mb, env)
    if code or not png.exists():
        return r | {"wrong": f"shot: {code} {said[-200:]}"}
    code, said, r["mb"], _, r["own_mb"] = held([a.napkin, "pdf", page, "-o", pdf, "--json", "--compression", a.compression, *at], a.seconds, a.mb, env)
    if code or not pdf.exists():
        return r | {"wrong": f"pdf: {code} {said[-200:]}"}
    m = re.search(r'"renderMs":\s*([\d.]+)', said)
    r["ms"], r["bytes"] = float(m[1]) if m else None, pdf.stat().st_size
    w, h = (int.from_bytes(png.read_bytes()[i:i + 4], "big") for i in (16, 20))
    code, said, *_ = held(["pdftoppm", "-singlefile", "-scale-to-x", w, "-scale-to-y", h, pdf, ppm], a.seconds, a.mb)
    r["poppler_says"] = said.strip()[:300]
    if code or not (tmp / f"{ppm.name}.ppm").exists():
        return r | {"wrong": f"poppler: {code} {said[-200:]}"}
    words = page.parent / ".text" / f"{page.stem}.json"
    keep = a.keep and a.keep / f"{page.stem}.png"
    code, said, *_ = held([sys.executable, os.path.abspath(__file__), "--read", pdf, png, tmp / f"{ppm.name}.ppm", words if words.exists() else "", keep or "", k], a.seconds, a.mb)
    if code:
        return r | {"wrong": f"read: {code} {said[-300:]}"}
    r |= json.loads(said.strip().split("\n")[-1])
    if size and [round(x) for x in r["size"]] != list(size[:2]):
        r["wrong"] = f"the page is {r['size']} for {size[:2]}"
    for f in (pdf, png, tmp / f"{ppm.name}.ppm"):
        if a.keep_pdf and f == pdf:
            f.rename(a.keep / f.name)
        else:
            f.unlink()
    return r


def verdict(r):
    if "wrong" in r or any("wrong" in r.get(n, {}) for n in ("mupdf", "poppler")):
        return "FAILS"
    off = [n for n in ("both", "mupdf", "poppler") if r[n]["far"] > SHARE or r[n]["worst"][0] > WORST]
    return "OURS" if "both" in off else off[0] if len(off) == 1 else "readers" if off else "ok"


def line(r):
    v = verdict(r)
    if v == "FAILS":
        return f"{v:8}{r['page']:26} {r.get('wrong') or [r[n].get('wrong') for n in ('mupdf', 'poppler')]}"
    m, p, b = r["mupdf"], r["poppler"], r["both"]
    s = f"{v:8}{r['page']:26} mean {m['mean']:.2f}/{p['mean']:.2f}  far {m['far']:.2f}/{p['far']:.2f}/{b['far']:.2f}  letters {m['letters']:.2f}/{p['letters']:.2f}  worst {b['worst'][0]:.2f} at {b['worst'][1]},{b['worst'][2]}"
    s += f"  flat {r['flat']:.0f}% in {r['made']}  fonts {r['fonts']}{' NOT EMBEDDED ' + ','.join(r['loose']) if r['loose'] else ''}  {r['bytes'] // 1024} kB  {r['ms']:.0f} ms  {r['mb']:.0f} MB" + (f" ({r['own_mb']:.0f} its own)" if r['own_mb'] else "")
    if "text" in r:
        t = min(r["text"].values(), key=lambda t: (t["lost"] + t["added"], -t["order"]))
        s += f"  words {t['words']}-{t['lost']}+{t['added']} signs -{t['signs_lost']}+{t['signs_added']} order {t['order']:.2f}"
        if n := max(t["nameless"] for t in r["text"].values()):
            s += f" NAMELESS {n}"
        if r["links_lost"] or r["links_added"]:
            s += f"  links -{len(r['links_lost'])}+{len(r['links_added'])}"
    return s


def main():
    if sys.argv[1:2] == ["--read"]:
        pdf, png, ppm, words, keep, k = sys.argv[2:]
        return read(pdf, png, ppm, words, keep, float(k))
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("folder", type=pathlib.Path)
    p.add_argument("names", nargs="*", help="only these pages, like deck-*")
    p.add_argument("--napkin", default="target/release/napkin", type=pathlib.Path)
    p.add_argument("--compression", default="original")
    p.add_argument("--chrome", action="store_true", help="ask Chrome for the words and links first")
    p.add_argument("--keep", type=pathlib.Path, help="a folder for pictures: ours, MuPDF's, poppler's, and what is far off")
    p.add_argument("--keep-pdf", action="store_true", help="keep the PDFs there too")
    p.add_argument("-o", dest="out", type=pathlib.Path, help="everything as JSON")
    p.add_argument("-j", type=int, default=3)
    p.add_argument("--mb", type=int, default=2048)
    p.add_argument("--seconds", type=int, default=90)
    a = p.parse_args()
    a.napkin = a.napkin.resolve()
    folder = a.folder.resolve()
    pages = sorted(f for f in folder.glob("*.html") if not a.names or any(fnmatch.fnmatch(f.stem, n) for n in a.names))
    if not pages:
        raise SystemExit("no pages")
    if a.chrome:
        ask_chrome(pages, folder / ".text")
    if a.keep:
        a.keep.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pdf-pages-") as tmp, concurrent.futures.ThreadPoolExecutor(a.j) as ex:
        tmp = pathlib.Path(tmp)
        (tmp / "home").mkdir()
        found = []
        for r in ex.map(lambda f: one(f, a, tmp), pages):
            found.append(r)
            print(line(r), flush=True)
    print(len(found), "pages:", ", ".join(f"{n} {v}" for v, n in collections.Counter(map(verdict, found)).most_common()))
    if a.out:
        a.out.write_text(json.dumps(found, indent=1, ensure_ascii=False))
    sys.exit(any(verdict(r) in ("OURS", "FAILS") for r in found))


if __name__ == "__main__":
    main()
