#!/usr/bin/env python3
"""Compares computed values with Chrome's: run from the repository root.

    pkg/css/tools/chrome_check.py [-v] [--bless] [page.html ...]

Without pages it takes `pkg/css/fixtures`. It runs the test "pages have Chrome's computed values" to
get ours, asks headless Chrome for `getComputedStyle` of every element (remembered in
`.scratch/chrome`), and prints what is not the same after spelling is evened out. `--bless` then
writes the `.expected` files from ours: look at the differences first."""
import collections, difflib, html, json, math, os, pathlib, re, shutil, subprocess, sys, tempfile

CHROME = os.environ.get("CHROME", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SCRATCH = ROOT / ".scratch"
# What `pages_tests.blood` computes with.
WINDOW = (1280, 713)
PROPS = re.findall(r'"([-a-z]+)"', re.search(r"PAGE_PROPS: \[str; \d+\] = \[(.*?)\n\]", (HERE.parent / "pages_tests.blood").read_text(), re.S)[1])

# The root is not displayed while values are read, so that they are computed and not used ones. A
# page with containers or animations has to be laid out, and there the properties that show used values are left out.
JS="""<script id="__ref">addEventListener('load',async()=>{const P=%s;const out=[];
for(const a of document.getAnimations({subtree:true})){if(!(a.timeline instanceof DocumentTimeline)){a.cancel();continue}if(a.playState==='paused')continue;const t=a.effect.getComputedTiming();if(t.endTime===Infinity){a.pause();a.currentTime=Math.max(0,t.delay)}else a.finish()}await new Promise(r=>{requestAnimationFrame(r);setTimeout(r,300)});
const TF=new Map();for(const e of document.querySelectorAll('*')){const c=getComputedStyle(e);if(c.translate==='none'&&c.rotate==='none'&&c.scale==='none')TF.set(e,c.transform)}
const LIVE=%d;if(!LIVE)document.documentElement.style.setProperty('display','none','important');const CQ=[];if(LIVE){let k=0;for(const e of document.querySelectorAll('*')){if(e.id==='__ref'||e.id==='__base')continue;const c=getComputedStyle(e);if(c.containerType!=='normal')CQ.push([k,parseFloat(c.width)-(c.boxSizing==='border-box'?parseFloat(c.paddingLeft)+parseFloat(c.paddingRight)+parseFloat(c.borderLeftWidth)+parseFloat(c.borderRightWidth):0),parseFloat(c.height)-(c.boxSizing==='border-box'?parseFloat(c.paddingTop)+parseFloat(c.paddingBottom)+parseFloat(c.borderTopWidth)+parseFloat(c.borderBottomWidth):0)].join(':'));k++}}
const one=(e,ps)=>{const c=getComputedStyle(e,ps||null);const o={n:e.localName+(ps||'')};for(const p of P)o[p]=c.getPropertyValue(p);o.content=c.content;o.transform=ps?'skip':(TF.get(e)??'skip');
if(e.namespaceURI.endsWith('svg')){o.fill=c.fill;o.stroke=c.stroke;o['stop-color']=c.stopColor}return o};
for(const e of document.querySelectorAll('*')){if(e.id==='__ref'||e.id==='__base')continue;out.push(one(e));
for(const ps of ['::before','::after']){const c=getComputedStyle(e,ps).content;if(c!=='none'&&c!=='normal')out.push(one(e,ps))}}
const s=document.createElement('script');s.type='application/json';s.id='__out';s.textContent=JSON.stringify({live:LIVE,cq:CQ.join(' '),dark:matchMedia('(prefers-color-scheme: dark)').matches,w:innerWidth,h:innerHeight,out}).replace(/</g,'\\\\u003c');
document.documentElement.append(s)})</script>"""


def live(src):
    return 1 if re.search(r"@container|\dcq[a-z]|@keyframes", src) else 0


USED=set('width height margin-top margin-right margin-bottom margin-left top right bottom left grid-template-columns grid-template-rows min-width min-height transform transform-origin inset perspective-origin line-height padding-top padding-right padding-bottom padding-left border-top-width'.split())-{'padding-top','padding-left','border-top-width','margin-top','line-height'}


def chrome(page, src):
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="css-"))
    try:
        head = f'<base id="__base" href="{html.escape(page.as_uri())}">'
        m = re.search(r"<head[^>]*>", src, re.I) or re.search(r"<!doctype[^>]*>", src, re.I)
        at = m.end() if m else 0
        (tmp / "p.html").write_text(src[:at] + head + src[at:] + JS % (json.dumps(PROPS), live(src)))
        # Without a picture the window keeps room for its own bars, how much depends on the version.
        high = WINDOW[1]
        for _ in range(4):
            r = subprocess.run([CHROME, "--headless=new", "--use-mock-keychain", "--disable-gpu", "--no-first-run", "--hide-scrollbars", "--allow-file-access-from-files",
                                "--force-device-scale-factor=1", f"--user-data-dir={tmp}/profile", f"--window-size={WINDOW[0]},{high}", "--virtual-time-budget=3000",
                                f"--blink-settings=preferredColorScheme={0 if '<!-- dark -->' in src else 1}", "--dump-dom", (tmp / "p.html").as_uri()],
                               capture_output=True, text=True, timeout=90)
            m = re.search(r'<script type="application/json" id="__out">(.*?)</script>', r.stdout, re.S)
            if not m:
                continue
            got = json.loads(m[1])
            if got["h"] == WINDOW[1]:
                return got
            high += WINDOW[1] - got["h"]
        sys.exit(f"Chrome gave no values for {page} in a window of {WINDOW}: {r.stderr[-500:]}")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


import math
def srgb(v): return 12.92*v if abs(v)<=.0031308 else math.copysign(1.055*abs(v)**(1/2.4)-.055,v)
def lin_out(r,g,b,a): 
    c=[max(0,min(255,round(255*srgb(x)+1e-4))) for x in (r,g,b)]
    a=float(a)
    return 'rgb(%d, %d, %d)'%tuple(c) if a>=1 else 'rgba(%d, %d, %d, %g)'%(*c,round(a,2))
def ok(L,A,B,a):
    l=(L+.3963377774*A+.2158037573*B)**3; m=(L-.1055613458*A-.0638541728*B)**3; s=(L-.0894841775*A-1.291485548*B)**3
    return lin_out(4.0767416621*l-3.3077115913*m+.2309699292*s,-1.2684380046*l+2.6097574011*m-.3413193965*s,-.0041960863*l-.7034186147*m+1.7076147010*s,a)
def lab(L,A,B,a):
    fy=(L+16)/116;fx=fy+A/500;fz=fy-B/200;k=24389/27;e=216/24389
    f=lambda t:t**3 if t**3>e else (116*t-16)/k
    X=f(fx)*.9642956764;Y=(fy**3 if L>8 else L/k);Z=f(fz)*.8251046025
    # Bradford D50->D65
    x=.9554734527*X-.0230985369*Y+.0632593086*Z;y=-.0283697069*X+1.0099954580*Y+.0210413989*Z;z=.0123140016*X-.0205076964*Y+1.3303659366*Z
    return lin_out(3.2409699419*x-1.5373831776*y-.4986107603*z,-.9692436363*x+1.8759675015*y+.0415550574*z,.0556300797*x-.2039769589*y+1.0569715142*z,a)
def fcol(m):
    f=m[1];a=[x for x in re.split(r'[\s/]+',m[2].strip()) if x]
    v=[0.0 if x=='none' else float(x) for x in a if re.match(r'^-?[\d.e-]+$|none$',x)]
    al=v[3] if len(v)>3 else 1
    if f=='oklab': return ok(*v[:3],al)
    if f=='oklch': h=math.radians(v[2]); return ok(v[0],v[1]*math.cos(h),v[1]*math.sin(h),al)
    if f=='lab': return lab(*v[:3],al)
    if f=='lch': h=math.radians(v[2]); return lab(v[0],v[1]*math.cos(h),v[1]*math.sin(h),al)
    if f=='color':
        sp=a[0]
        if sp=='srgb': return lin_out(*[ (x/12.92 if abs(x)<=.04045 else math.copysign(((abs(x)+.055)/1.055)**2.4,x)) for x in v[:3]],al)
        if sp=='srgb-linear': return lin_out(*v[:3],al)
        if sp=='display-p3':
            r,g,b=[(x/12.92 if x<=.04045 else ((x+.055)/1.055)**2.4) for x in v[:3]]
            return lin_out(1.2249401763*r-.2249401763*g,-.0420569547*r+1.0420569547*g,-.0196375546*r-.0786360456*g+1.0982736001*b,al)
    return m[0]
def norm(p, v):
    v=re.sub(r'file://[^")]*/','',v.strip())
    v=re.sub(r'\b(oklab|oklch|lab|lch|color)\(([^()]*)\)',fcol,v)
    v=re.sub(r'(?<=, )(0?\.\d+)\)',lambda m:'%.2f)'%float(m[1]),v)
    if p=='font-family': v=v.replace('"','').replace("'",'').replace('Times New Roman','Times').replace('BlinkMacSystemFont','system-ui')
    if p.startswith(('align','justify')): v=v.replace('flex-start','flow-start').replace('flex-end','flow-end')
    if p=='clip-path': v=re.sub(r'(?<=[A-Za-z]) (?=[-\d])','',v)
    if p in('column-gap','row-gap'): v={'0px':'normal'}.get(v,v)
    if p=='letter-spacing' and v=='0px': v='normal'
    if p=='font-size' or 'px' in v or '%' in v or 'fr' in v or 'deg' in v or 'matrix' in v or p in('flex-grow','opacity','aspect-ratio','line-height','filter'):
        v=re.sub(r'-?\d*\.?\d+(?:e-?\d+)?',lambda m:'%g'%(round(float(m[0]),2) if abs(float(m[0]))<1000 else round(float(m[0]),1)),v)
    if p=='text-wrap-style' and v=='stable': v='auto'
    if p=='mask-image' or p=='background-image' or p=='list-style-image' or 'url(' in v: v=v.replace('"','').replace("'",'')
    if p=='background-image' or p=='mask-image': v=v.replace(' 0deg','').replace('to right,','90deg,').replace('to left,','270deg,').replace('to top,','0deg,').replace('to bottom,','').replace(' in oklab,',',').replace('(in oklab, ','(').replace('( ','(')
    if p in('background-position','background-size','background-repeat','background-clip'):
        parts=v.split(', ')
        if len(set(parts))==1: v=parts[0]
        if p=='background-size' and v=='auto auto': v='auto'
    if p.startswith('text-decoration-color') : pass
    return v


def main():
    flags = {a for a in sys.argv[1:] if a.startswith("-")}
    pages = [pathlib.Path(a).resolve() for a in sys.argv[1:] if not a.startswith("-")] or sorted((HERE.parent / "fixtures").glob("*.html"))
    (SCRATCH / "chrome").mkdir(parents=True, exist_ok=True)
    theirs = {}
    for page in pages:
        src = page.read_text()
        kept = SCRATCH / "chrome" / (re.sub(r"\W", "_", str(page))[-90:] + ".json")
        if not kept.exists() or kept.stat().st_mtime < page.stat().st_mtime:
            kept.write_text(json.dumps(chrome(page, src)))
        c = theirs[page] = json.loads(kept.read_text())
        if c["cq"]:
            now = re.sub(r"\n?<!-- containers .*? -->", "", src).rstrip("\n") + f"\n<!-- containers {c['cq']} -->\n"
            if now != src:
                page.write_text(now)
                kept.touch()
    out = pathlib.Path(tempfile.mkdtemp(prefix="css-", dir=SCRATCH))
    r = subprocess.run(["blood", "test", "pkg/css", "-k", "pages have"], cwd=ROOT, capture_output=True, text=True,
                       env={**os.environ, "CSS_OUT": str(out), "CSS_PAGES": " ".join(map(str, pages))})
    if "passed=1" not in r.stdout + r.stderr:
        sys.exit(r.stdout + r.stderr)
    total = wrong = 0
    for page in pages:
        name = str(page).replace("/", "_")
        c, o = theirs[page], json.loads((out / f"{name}.json").read_text())
        a, b = [x["n"] for x in c["out"]], [x["n"] for x in o]
        blocks = difflib.SequenceMatcher(None, a, b, autojunk=False).get_matching_blocks()
        pairs = [(i + k, c["out"][i + k], o[j + k]) for i, j, n in blocks for k in range(n)]
        if a != b:
            print(f"  {page.name}: elements differ", [l for l in difflib.unified_diff(a, b, lineterm="", n=0)][2:12])
        found, count = collections.defaultdict(list), 0
        for i, x, y in pairs:
            for p in PROPS + ["content", "fill", "stroke"]:
                if skip(p, x, y, c["live"]):
                    continue
                count += 1
                if norm(p, x[p]) != norm(p, y[p]):
                    found[p].append((i, x["n"], x[p], y[p]))
        bad = sum(map(len, found.values()))
        total, wrong = total + count, wrong + bad
        print(f"{page.name}: {len(pairs)} styles, {count} values, {bad} differ")
        for p, l in sorted(found.items(), key=lambda k: -len(k[1])):
            seen = set()
            for i, tag, x, y in l:
                if (x, y) not in seen and len(seen) < (40 if "-v" in flags else 3):
                    seen.add((x, y))
                    print(f"   {p} ({len(l)}) #{i} {tag}: Chrome {x[:400]!r}, ours {y[:400]!r}")
        if "--bless" in flags and page.parent == HERE.parent / "fixtures":
            shutil.copy(out / f"{name}.expected", page.with_suffix(".expected"))
    print(f"{total} values, {wrong} differ")
    shutil.rmtree(out)


def skip(p, x, y, live):
    """What cannot be compared, or says the same in another way."""
    svg = x.get("fill") is not None
    return (x.get(p, "") == "" or p not in y
            or x["n"] == "html" and p == "display"
            or p == "content" and "::" not in x["n"]
            or p in ("fill", "stroke") and "url" in x[p]
            or p in ("min-width", "min-height") and x[p] == "0px" and y[p] == "auto"
            or p == "outline-width" and y["outline-style"] == "none"
            or p in ("width", "height") and svg and x["n"] != "svg"
            or live and p in USED
            or p == "transform" and (x[p] == "skip" or svg))


main()
