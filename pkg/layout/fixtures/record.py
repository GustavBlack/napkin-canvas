#!/usr/bin/env python3
"""Records Chrome's border box of every element of layout fixtures.

    pkg/layout/fixtures/record.py [page.html ...]

Without arguments: every page in fixtures/pages, and the pages of examples/. Each page is loaded in an iframe
800x600 (1920x1080 for the examples, or what a `<!-- size W H -->` in the page says) of one headless
Chrome. Transforms are replaced by identities, because `layout` reports boxes before transforms.
Writes fixtures/boxes/NAME.txt: a line `W H scrollW scrollH`, then `path x y w h scrollW scrollH tag`
per element, path being the child index of each ancestor."""
import json, os, pathlib, re, shutil, subprocess, sys, tempfile

CHROME = os.environ.get("CHROME", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
HOST = """<!doctype html><body><script>
const pages=%s;
const one=p=>new Promise(done=>{const f=document.createElement('iframe');
f.style.cssText=`position:absolute;border:0;left:0;top:0;width:${p.w}px;height:${p.h}px`;
f.onload=async()=>{const d=f.contentDocument,w=f.contentWindow;
for(const e of d.querySelectorAll('*')){const c=w.getComputedStyle(e);
if(c.display==='inline'&&!['img','svg'].includes(e.localName))continue;
if(e.closest('svg')&&e.localName!=='svg')continue;
if(c.transform!=='none')e.style.setProperty('transform','translate(0px)','important');
if(c.translate!=='none')e.style.setProperty('translate','0px','important');
if(c.rotate!=='none')e.style.setProperty('rotate','0deg','important');
if(c.scale!=='none')e.style.setProperty('scale','1','important')}
await d.fonts.ready;await new Promise(r=>setTimeout(r,30));await d.fonts.ready;
const r=x=>+x.toFixed(3);const de=d.documentElement;
const out=[`${p.w} ${p.h} ${de.scrollWidth} ${de.scrollHeight}`];
const walk=(e,q)=>{const b=e.getBoundingClientRect();
out.push([q,r(b.x),r(b.y),r(b.width),r(b.height),e.scrollWidth,e.scrollHeight,e.localName].join(' '));
if(e.localName==='svg')return;[...e.children].forEach((c,i)=>walk(c,q+'/'+i))};
walk(de,'0');f.remove();done(out.join('\\n')+'\\n')};
f.src=p.url;document.body.append(f)});
(async()=>{const res={};for(const p of pages)res[p.name]=await one(p);
const s=document.createElement('script');s.type='application/json';s.id='__out';
s.textContent=JSON.stringify(res).replaceAll('<','\\\\u003c');document.body.append(s)})()
</script>"""


def main():
    given = [pathlib.Path(a).resolve() for a in sys.argv[1:]]
    files = given or sorted((HERE / "pages").glob("*.html")) + sorted(ROOT.glob("examples/*/*.html"))
    pages = []
    for f in files:
        size = re.search(r"<!-- size (\d+) (\d+) -->", f.read_text(encoding="utf-8"))
        example = ROOT / "examples" in f.parents
        w, h = map(int, size.groups()) if size else (1920, 1080) if example else (800, 600)
        name = f"{f.parent.name}-{f.stem}" if example else f.stem
        pages.append({"name": name, "url": f.as_uri(), "w": w, "h": h})
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="chrome-boxes-"))
    try:
        host = tmp / "host.html"
        host.write_text(HOST % json.dumps(pages), encoding="utf-8")
        r = subprocess.run(
            [CHROME, "--headless=new", "--use-mock-keychain", "--disable-gpu", "--no-first-run", "--hide-scrollbars",
             "--allow-file-access-from-files", "--force-device-scale-factor=1", f"--user-data-dir={tmp}/profile",
             "--window-size=1920,1080", f"--virtual-time-budget={4000 + 400 * len(pages)}", "--dump-dom", host.as_uri()],
            capture_output=True, text=True, timeout=300)  # its exit code is about shutting down, not the page
        m = re.search(r'<script type="application/json" id="__out">(.*?)</script>', r.stdout, re.S)
        if not m:
            sys.exit(f"Chrome gave no boxes (exit {r.returncode})\n{r.stderr[-2000:]}")
        got = json.loads(m.group(1))
        missing = [p["name"] for p in pages if p["name"] not in got]
        if missing:
            sys.exit(f"Chrome gave no boxes for {', '.join(missing)}")
        (HERE / "boxes").mkdir(exist_ok=True)
        for name, text in got.items():
            (HERE / "boxes" / f"{name}.txt").write_text(text, encoding="utf-8")
        print(f"{len(pages)} pages")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
