#!/usr/bin/env python3
"""Reference rendering of a page by Chrome: a PNG and the border box of every element.

    tools/chrome_ref.py page.html -W 1920 -H 1080 --png out.png --boxes out.json

Boxes are [{path, tag, id, class, x, y, w, h}] in document order; path is the child index of each
ancestor from <html>. Runs headless with a throwaway profile."""
import argparse, html, json, os, pathlib, re, shutil, subprocess, tempfile

CHROME = os.environ.get("CHROME", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
SCRIPT = """<script id="__ref">addEventListener('load',async()=>{await document.fonts.ready;
const out=[];const walk=(e,p)=>{if(e.id==='__ref'||e.id==='__out')return;const r=e.getBoundingClientRect();
out.push({path:p,tag:e.localName,id:e.id,class:e.getAttribute('class')||'',x:r.x,y:r.y,w:r.width,h:r.height});
[...e.children].forEach((c,i)=>walk(c,p+'/'+i))};walk(document.documentElement,'0');
const s=document.createElement('script');s.type='application/json';s.id='__out';s.textContent=JSON.stringify({inner:[innerWidth,innerHeight],out});
document.documentElement.append(s)})</script>"""


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("page")
    a.add_argument("-W", type=int, default=1920)
    a.add_argument("-H", type=int, default=1080)
    a.add_argument("--png")
    a.add_argument("--boxes")
    o = a.parse_args()
    page = pathlib.Path(o.page).resolve()
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="chrome-ref-"))
    base = [CHROME, "--headless=new", "--use-mock-keychain", "--disable-gpu", "--no-first-run", "--hide-scrollbars",
            "--allow-file-access-from-files", "--force-device-scale-factor=1", "--force-color-profile=srgb",
            f"--user-data-dir={tmp}/profile", f"--window-size={o.W},{o.H}", "--virtual-time-budget=3000"]
    try:
        if o.png:
            # Chrome can fail while shutting down, with the picture long written: only that counts.
            png = pathlib.Path(o.png).resolve()
            png.unlink(missing_ok=True)
            r = subprocess.run(base + [f"--screenshot={png}", page.as_uri()], capture_output=True, text=True, timeout=90)
            if not png.exists():
                raise SystemExit(f"Chrome made no picture of {page}: {r.stderr[-500:]}")
        if o.boxes:
            src = page.read_text(encoding="utf-8")
            head = f'<base href="{html.escape(page.as_uri())}">'
            # After the doctype, or the page would be in quirks mode.
            m = re.search(r"<head[^>]*>", src, re.I) or re.match(r"\s*<!doctype[^>]*>", src, re.I)
            src = src[: m.end()] + head + src[m.end():] if m else head + src
            copy = tmp / "page.html"
            copy.write_text(src + SCRIPT, encoding="utf-8")
            # Without a picture the window keeps room for its own bars, how much depends on the version
            # (200 px in 159): ask again for a window that much larger, or `vh` and percentages are wrong.
            size = [o.W, o.H]
            for _ in range(3):
                r = subprocess.run(base + [f"--window-size={size[0]},{size[1]}", "--dump-dom", copy.as_uri()], capture_output=True, text=True, timeout=90)
                m = re.search(r'<script type="application/json" id="__out">(.*?)</script>', r.stdout, re.S)
                if not m:
                    raise SystemExit(f"Chrome gave no boxes for {page}: {r.stderr[-500:]}")
                got = json.loads(m.group(1))
                if got["inner"] == [o.W, o.H]:
                    break
                size = [size[0] + o.W - got["inner"][0], size[1] + o.H - got["inner"][1]]
            else:
                raise SystemExit(f"Chrome's window for {page} is {got['inner']}, not {[o.W, o.H]}")
            boxes = [b for b in got["out"] if not (b["tag"] == "base")]
            pathlib.Path(o.boxes).write_text(json.dumps(boxes, indent=0))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
