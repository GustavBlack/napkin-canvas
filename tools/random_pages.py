#!/usr/bin/env -S uv run --quiet --with numpy --with pillow python3
"""Random small pages, ours against Chrome's: every box, and the pixels with the text left out.

    tools/random_pages.py --napkin BIN KIND... [--seed 1] [--count 100] [--reduce] [--out DIR]

KIND is one of the generators below (`grid`, `flex`, `nested`, `table`, ...) or `all`. The same kind,
seed and number always give the same page. With --reduce each page that differs is made as small as it
can be while it still does: elements and declarations are taken away one at a time. What is left is
written to DIR/reduced.txt with Chrome's boxes, pages with the same declarations only once, and side by side to
DIR/reduced.png in the same order.
$CHROME is the Chrome to compare with."""
import argparse, copy, json, os, pathlib, random, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
W, H, ACROSS, ON_SHEET = 320, 260, 4, 48
CSS = """*{box-sizing:border-box;color:transparent!important}body{margin:0;background:#fff}p,h4{margin:0}
.tile{position:absolute;width:%dpx;height:%dpx;overflow:hidden;contain:strict;font:13px/18px Arial;padding:6px}""" % (W - 4, H - 4)
COLORS = "#fca5a5 #fcd34d #86efac #67e8f9 #93c5fd #d8b4fe #f9a8d4".split()
WORDS = "design board paper canvas quick lines agent files draw page small note print".split()

# ---- pages: an element is [tag, declarations, children], a child is an element or a text


class Maker:
    def __init__(self, name):
        self.r, self.n = random.Random(name), 0

    def one(self, *options):
        return self.r.choice(options)

    def some(self, share, *options):
        """One of the declarations, or none: a list to be added to others."""
        return [self.r.choice(options)] if self.r.random() < share else []

    def px(self, low, high):
        return f"{self.r.randrange(low, high)}px"

    def text(self, low, high):
        return " ".join(self.r.choice(WORDS) for _ in range(self.r.randrange(low, high)))

    def color(self):
        self.n += 1
        return f"background:{COLORS[self.n % len(COLORS)]}"

    def many(self, low, high, make):
        return [make() for _ in range(self.r.randrange(low, high))]


GRAY = "background:#eee"


def grid(m):
    def line():
        return m.one("auto", "60px", "30%", "1fr", "minmax(40px,1fr)", "fit-content(80px)", "min-content", "max-content", "2fr")

    def item():
        return ["div", [m.color(), *m.some(.25, "grid-column:span 2", "grid-column:2", "grid-column:1/-1"), *m.some(.2, "grid-row:span 2"),
                        *m.some(.2, "padding:4px", "padding:9px"), *m.some(.15, "align-self:center", "align-self:end"), *m.some(.15, "margin:auto", "margin:5px"),
                        *m.some(.15, "min-width:0", "width:50%", "height:30px")], [m.text(1, 5)]]
    return ["div", ["display:grid", GRAY, "grid-template-columns:" + " ".join(m.many(2, 5, line)), *m.some(.7, "gap:4px", "gap:10px", "gap:8px 3px"),
                    *m.some(.4, "height:160px", "height:220px"), *m.some(.3, "align-content:center", "align-content:space-between", "align-content:start"),
                    *m.some(.2, "grid-auto-flow:dense"), *m.some(.3, "justify-items:center", "justify-items:end"), *m.some(.2, "grid-auto-rows:minmax(30px,auto)", "grid-auto-rows:1fr")], m.many(3, 8, item)]


def flex(m):
    def item():
        return ["div", [m.color(), *m.some(.6, "flex:1", "flex:0 0 40px", "flex:1 1 90px", "flex:2", "flex-shrink:0", "flex:none"),
                        *m.some(.6, "width:" + m.px(20, 140), "height:" + m.px(20, 60), "max-width:50%", "margin-left:auto", "align-self:flex-end", "font-size:20px",
                                "aspect-ratio:1", "padding:6px", "min-width:0", "margin:4px", "order:-1", "min-height:40px")], [m.text(1, 4)]]
    return ["div", ["display:flex", GRAY, *m.some(.5, "gap:6px"), *m.some(.7, "flex-flow:row wrap", "flex-flow:column", "flex-flow:row-reverse", "flex-flow:column wrap"),
                    *m.some(.6, "justify-content:center", "justify-content:space-between", "justify-content:space-evenly", "justify-content:end"),
                    *m.some(.6, "align-items:center", "align-items:end", "align-items:baseline", "align-items:start"), *m.some(.5, "height:150px", "height:210px"),
                    *m.some(.2, "align-content:center", "align-content:space-between")], m.many(2, 7, item)]


def table(m):
    n = m.r.randrange(2, 5)

    def row():
        left, cells = n, []
        while left > 0:
            wide = left > 1 and m.r.random() < .2
            left -= 2 if wide else 1
            cells.append(["td colspan=2" if wide else "td", [m.color(), *m.some(.6, "padding:5px", "width:30%", "width:70px", "height:36px", "vertical-align:bottom", "border:2px solid #555", "white-space:nowrap")], [m.text(1, 4)]])
        return ["tr", m.some(.1, "height:40px"), cells]
    return ["table", [GRAY, *m.some(.5, "width:100%", "width:70%", "width:200px"), *m.some(.5, "border-collapse:collapse"), *m.some(.5, "border-spacing:0", "border-spacing:5px"), *m.some(.3, "table-layout:fixed"), *m.some(.15, "height:180px")], m.many(2, 5, row)]


def columns(m):
    space = m.one("margin-bottom:6px", "margin-bottom:16px", "margin-top:8px", "margin:12px 0")
    kind = m.one("box", "card", "text", "mixed")

    def item():
        k = m.one("box", "card", "text") if kind == "mixed" else kind
        if m.r.random() < .12: return ["h4", ["column-span:all", m.color(), *m.some(.6, space, "padding:4px")], [m.text(1, 4)]]
        if k == "box": return ["div", ["break-inside:avoid", space, m.color(), "height:" + m.px(12, 90)], []]
        if k == "card": return ["div", ["break-inside:avoid", space, m.color(), "padding:5px"], [["p", [], [m.text(1, 3)]], ["p", m.some(.5, "margin-top:6px"), [m.text(2, 9)]]]]
        return ["p", [space, m.color(), *m.some(.2, "break-before:column", "break-after:avoid", "orphans:3", "padding:4px")], [m.text(3, 22)]]
    return ["div", [GRAY, m.one("columns:2", "columns:3", "columns:4", "columns:90px"), *m.some(.6, "column-gap:8px", "column-gap:20px"), *m.some(.3, "column-rule:2px solid #888"),
                    *m.some(.2, "height:140px", "max-height:120px"), *m.some(.1, "column-fill:auto")], m.many(3, 10, item)]


def floats(m):
    def item():
        k = m.r.random()
        if k < .4: return [m.one("i", "div"), [m.one("float:left", "float:right"), m.color(), "width:" + m.one("50px", "80px", "30%", "120px"), "height:" + m.px(15, 80), *m.some(.4, "margin:5px", "margin:0 8px 4px 0"), *m.some(.15, "clear:left", "clear:both"),
                                                         *m.some(.15, "border-radius:50%", "shape-outside:circle()", "shape-outside:inset(10px)")], []]
        if k < .55: return ["div", [m.one("overflow:hidden", "display:flow-root", "display:flex", "display:grid"), m.color(), *m.some(.3, "width:60%", "margin-left:10px")], [m.text(2, 10)]]
        if k < .65: return ["div", [m.one("clear:left", "clear:right", "clear:both"), m.color(), *m.some(.5, "margin-top:10px")], [m.text(1, 5)]]
        return ["p", [m.color(), *m.some(.4, "margin:8px 0", "padding:4px", "text-align:right", "text-indent:20px")], [m.text(4, 20)]]
    return ["div", [GRAY, *m.some(.3, "display:flow-root", "padding:5px", "width:240px")], m.many(3, 8, item)]


def positioned(m):
    def item():
        side = lambda: m.one("0", "10px", "-6px", "20%", "auto")
        if m.r.random() < .35: return ["div", [m.color(), *m.some(.5, "position:relative", "margin:6px", "width:70%"), *m.some(.3, "left:12px", "top:-5px")], [m.text(1, 7)] + (m.many(0, 3, item) if m.r.random() < .4 else [])]
        return ["div", ["position:absolute", m.color(), *m.some(.6, "left:" + side()), *m.some(.5, "right:" + side()), *m.some(.5, "top:" + side()), *m.some(.5, "bottom:" + side()),
                        *m.some(.4, "width:40%", "width:60px", "width:fit-content"), *m.some(.3, "height:30px", "height:25%"), *m.some(.3, "margin:auto", "margin:4px"), *m.some(.2, "aspect-ratio:2", "max-width:80px"),
                        *m.some(.2, "place-self:center", "justify-self:end")], [m.text(1, 4)]]
    return ["div", ["position:relative", GRAY, m.one("height:200px", "min-height:120px", "padding:20px"), *m.some(.3, "display:flex", "display:grid", "border:4px solid #888")], m.many(2, 6, item)]


def sticky(m):
    def item():
        if m.r.random() < .35: return ["div", ["position:sticky", m.one("top:0", "top:8px", "bottom:0", "bottom:10px", "left:0"), m.color(), *m.some(.4, "padding:4px", "margin:5px", "height:30px", "width:50%")], [m.text(1, 4)]]
        return ["div", [m.color(), *m.some(.5, "height:" + m.px(20, 120), "margin:6px 0")], [m.text(1, 12)] + (m.many(1, 3, item) if m.r.random() < .3 else [])]
    return ["div", [GRAY, "height:" + m.px(100, 230), m.one("overflow:auto", "overflow:hidden", "overflow:clip", "overflow-y:scroll"), "scrollbar-width:none", *m.some(.3, "display:flex", "display:grid", "padding:10px", "border:3px solid #888")], m.many(3, 8, item)]


def container(m):
    rules = [f"@container {m.one('', 'side ')}({m.one('width > 140px', 'width < 200px', 'min-width:120px', 'width >= 40%', 'height > 60px', 'aspect-ratio > 2', 'orientation:portrait')}){{.a§{{{m.one('flex:2', 'width:50%', 'padding:9px', 'display:flex', 'font-size:20px', 'margin:8px')}}}}}" for _ in range(m.r.randrange(1, 4))]

    def item(deep=0):
        kids = [m.text(1, 6)] + (m.many(1, 4, lambda: item(deep + 1)) if deep < 2 and m.r.random() < .6 else [])
        return ["div class=a§" if m.r.random() < .7 else "div", [m.color(), *m.some(.4, "container-type:inline-size", "container:side/inline-size", "container-type:size", "container-type:normal"), *m.some(.5, "width:50cqw", "padding:2cqi", "height:60px", "font-size:6cqw", "width:70%", "margin:1cqmin")], kids]
    return ["div", [GRAY, *m.some(.5, "display:flex", "display:grid"), "container-type:inline-size"], [["style", [], [r]] for r in rules] + m.many(2, 5, item)]


def transform(m):
    def one():
        return m.one("rotate(20deg)", "rotate(-90deg)", "scale(.7)", "scale(1.3,.8)", "translate(20px,10%)", "translate(-50%)", "skewX(15deg)", "rotateX(40deg)", "rotateY(-35deg)", "perspective(300px)", "translateZ(40px)", "matrix(1,.2,-.1,1,5,5)")

    def item(deep=0):
        kids = m.many(1, 3, lambda: item(deep + 1)) if deep < 2 and m.r.random() < .5 else [m.text(1, 4)]
        return ["div", [m.color(), "width:" + m.one("80px", "60%", "120px"), "height:" + m.px(25, 90), *m.some(.75, "transform:" + " ".join(m.many(1, 4, one)), "rotate:15deg", "scale:.8", "translate:10px 20%"),
                        *m.some(.3, "transform-origin:0 0", "transform-origin:right bottom", "transform-origin:20px 80%"), *m.some(.2, "transform-style:preserve-3d"), *m.some(.15, "perspective:200px"), *m.some(.1, "backface-visibility:hidden"),
                        *m.some(.2, "border:4px solid #555", "border-radius:12px", "opacity:.6", "overflow:hidden", "box-shadow:4px 4px 6px #0006")], kids]
    return ["div", [GRAY, "padding:30px", *m.some(.3, "perspective:400px", "display:flex", "transform:scale(.8)")], m.many(1, 4, item)]


def clip(m):
    def shape():
        return m.one("inset(10px)", "inset(10% 20px round 14px)", "circle()", "circle(40px at 30% 60%)", "circle(farthest-side)", "ellipse(50% 30%)", "ellipse(40px 20px at right top)", "polygon(50% 0,100% 100%,0 80%)",
                     "polygon(evenodd,0 0,100% 0,100% 100%,20% 20%,0 100%)", "path('M10 10H90V60Q40 90 10 60Z')", "xywh(10px 5px 60% 50% round 8px)", "rect(5px 90% 80% 10px)", "shape(from 10% 10%,line to 90% 20%,curve to 20% 90% with 90% 90%,close)")

    def item(deep=0):
        kids = m.many(1, 3, lambda: item(deep + 1)) if deep < 2 and m.r.random() < .45 else [m.text(1, 8)]
        return ["div", [m.color(), *m.some(.5, "width:" + m.one("120px", "70%")), "height:" + m.px(40, 110), *m.some(.6, "clip-path:" + shape(), "clip-path:" + shape() + " " + m.one("content-box", "padding-box", "margin-box", "border-box")),
                        *m.some(.5, "overflow:hidden", "overflow:clip", "overflow:clip;overflow-clip-margin:8px", "overflow-x:clip", "contain:paint", "overflow:clip;overflow-clip-margin:content-box 4px"),
                        *m.some(.5, "border-radius:20px", "border-radius:50%", "border-radius:30px 0 60px 10px/20px"), *m.some(.4, "border:6px solid #555", "padding:10px", "border:solid #555;border-width:2px 12px"), *m.some(.4, "margin:8px", "margin:-10px 12px", "position:relative;left:15px", "transform:rotate(8deg)"),
                        *m.some(.15, "box-shadow:0 0 0 6px #0008", "outline:3px solid red", "opacity:.7")], kids]
    return ["div", [GRAY, "padding:14px"], m.many(1, 4, item)]


def mask(m):
    def image():
        return m.one("linear-gradient(#000,#0000)", "linear-gradient(90deg,#000 50%,#0000 0)", "radial-gradient(circle,#000 40%,#0000 42%)", "radial-gradient(circle at 0 0,#0000 20px,#000 21px)", "conic-gradient(#000 30%,#0000 0 60%,#0008 0)",
                     "repeating-linear-gradient(45deg,#000 0 8px,#0000 0 16px)", "linear-gradient(#000 0 0) content-box", "linear-gradient(#000 0 0) padding-box")

    def layer():
        place = m.one("", "", " 0 0/40px 30px", " center/60% 50% no-repeat", " right 10px bottom 5px/50px 50px no-repeat", " 0 0/30% 40% round", " 0 0/35px 35px space")
        a = image()
        return a + (place if not a.endswith("box") else "")

    def item(deep=0):
        kids = m.many(1, 3, lambda: item(deep + 1)) if deep < 1 and m.r.random() < .4 else [m.text(1, 8)]
        return ["div", [m.color(), *m.some(.4, "width:" + m.one("120px", "70%")), "height:" + m.px(40, 110), *m.some(.75, "mask:" + ",".join(m.many(1, 4, layer))), *m.some(.4, "mask-composite:intersect", "mask-composite:exclude", "mask-composite:subtract", "mask-composite:add"),
                        *m.some(.15, "mask-mode:luminance", "mask-clip:content-box", "mask-origin:content-box"), *m.some(.4, "border:6px solid #555", "padding:10px", "border-radius:20px"), *m.some(.3, "margin:8px", "transform:rotate(8deg)", "opacity:.6", "filter:blur(2px)", "box-shadow:0 4px 8px #0008")], kids]
    return ["div", [GRAY, "padding:14px"], m.many(1, 4, item)]


def decor(m):
    def item():
        return ["div", ["height:" + m.px(20, 70), *m.some(.5, "width:" + m.one("100px", "70%")), m.one(m.color(), "background:linear-gradient(120deg,#6366f1,#f472b6)", "background:radial-gradient(circle at 30% 20%,#fde68a,#f97316)", "background:conic-gradient(from 45deg,#22d3ee,#818cf8,#22d3ee)",
                                                                                        "background:repeating-linear-gradient(-45deg,#ddd 0 6px,#fff 0 12px)", "background:linear-gradient(#fff,#fff) padding-box,linear-gradient(90deg,red,blue) border-box", "background:linear-gradient(red,blue) 10px 5px/40px 20px"),
                        *m.some(.6, "border:3px solid #555", "border:5px dashed #555", "border:6px dotted #555", "border:7px double #555", "border:8px outset #59c", "border:solid;border-width:2px 9px 5px 0;border-color:#c33 #3c3 #33c #cc3", "border:4px solid #0000"),
                        *m.some(.5, "border-radius:9px", "border-radius:99px", "border-radius:50% 0", "border-radius:12px 40px/30px 10px"), *m.some(.5, "box-shadow:0 6px 14px -4px #0008", "box-shadow:inset 0 0 0 4px #fff,0 0 0 3px #36c", "box-shadow:inset 0 5px 9px #0007", "box-shadow:8px 8px 0 #0003"),
                        *m.some(.2, "outline:2px solid #e11", "outline:3px dashed #e11;outline-offset:3px", "opacity:.5", "filter:drop-shadow(3px 3px 2px #0009)", "filter:hue-rotate(80deg) saturate(2)", "mix-blend-mode:multiply"), "margin:" + m.one("6px", "10px 4px")], []]
    return ["div", [GRAY, "padding:8px"], m.many(2, 5, item)]


def nested(m, deep=0, around=""):
    """Grids, flex boxes and blocks in each other, with the rarer ways to size and place things."""
    def track():
        return m.one("auto", "1fr", "50px", "25%", "minmax(0,1fr)", "minmax(min-content,60px)", "minmax(30px,max-content)", "fit-content(50%)", "calc(20% + 10px)")

    def tracks():
        return m.one(" ".join(m.many(1, 5, track)), " ".join(m.many(1, 5, track)), "repeat(auto-fill,minmax(60px,1fr))", "repeat(auto-fit,minmax(70px,1fr))", "repeat(auto-fill,45px)", "repeat(2,1fr 30px)", "[a] 1fr [b] 60px [a] auto [b]", "subgrid" if "grid" in around else "auto 1fr")
    kind = m.one("grid", "grid", "flex", "flex", "block", "inline-flex", "inline-grid")
    own = [f"display:{kind}" if kind != "block" else "display:flow-root", m.color()]
    if "grid" in kind:
        own += ["grid-template-columns:" + tracks(), *m.some(.4, "grid-template-rows:" + tracks(), "grid-auto-rows:minmax(20px,auto)", "grid-auto-columns:40px"), *m.some(.2, "grid-auto-flow:column", "grid-auto-flow:dense"),
                *m.some(.3, "justify-content:space-around", "justify-content:end", "align-content:space-evenly", "place-content:center"), *m.some(.3, "place-items:center", "align-items:baseline", "justify-items:self-end", "align-items:last baseline")]
    elif "flex" in kind:
        own += [*m.some(.7, "flex-flow:row wrap", "flex-direction:column", "flex-flow:wrap-reverse", "flex-direction:column-reverse"), *m.some(.4, "justify-content:space-around", "justify-content:flex-end", "justify-content:center"),
                *m.some(.5, "align-items:center", "align-items:baseline", "align-items:flex-end", "align-items:safe center", "align-content:space-around")]
    own += [*m.some(.4, "gap:5px", "gap:2% 6px"), *m.some(.35, "padding:6px", "padding:5%", "border:3px solid #555"), *m.some(.12, "direction:rtl"), *m.some(.04, "writing-mode:vertical-rl", "writing-mode:vertical-lr")]
    if deep:
        own += [*m.some(.3, "flex:1", "flex:1 1 0", "flex:0 1 auto", "flex:3 0 20%", "flex-basis:content", "order:1"), *m.some(.3, "grid-column:2/span 2", "grid-column:-2/-1", "grid-row:2", "grid-area:a", "grid-column:span 3", "grid-row:1/3"),
                *m.some(.2, "align-self:start", "align-self:baseline", "justify-self:center", "place-self:end stretch"), *m.some(.2, "margin:-4px", "margin:0 auto", "margin:5%", "margin-top:auto"), *m.some(.08, "position:absolute;right:0;bottom:4px", "position:absolute", "position:relative;top:4px", "float:right")]
    own += [*m.some(.35, "width:50%", "width:110px", "width:min-content", "width:fit-content", "max-width:90px", "min-width:60%"), *m.some(.35, "height:70px", "height:100%", "min-height:50px", "max-height:40px", "height:min-content"), *m.some(.1, "aspect-ratio:2/1", "aspect-ratio:1"), *m.some(.1, "overflow:hidden", "overflow:auto;scrollbar-width:none"),
            *m.some(.1, "font-size:19px", "line-height:1", "white-space:nowrap", "text-align:center")]
    if deep >= 3 or deep and m.r.random() < .45: return ["div", own, [m.text(1, 6)]]
    return ["div", own, m.many(1, 5, lambda: nested(m, deep + 1, kind)) + ([m.text(1, 4)] if m.r.random() < .15 else [])]


KINDS = {f.__name__: f for f in (grid, flex, nested, table, columns, floats, positioned, sticky, container, transform, clip, mask, decor)}


def markup(node):
    if isinstance(node, str): return node
    tag, style, kids = node
    css = f' style="{";".join(style)}"' if style else ""
    return f"<{tag}{css}>{''.join(map(markup, kids))}</{tag.split()[0]}>"


# ---- comparing


def sheet(at, pages):
    """The boxes and pixels of some pages, drawn together by both. Answers what differs in each."""
    d = OUT / f"sheet{at}"
    d.mkdir(parents=True, exist_ok=True)
    rows = (len(pages) + ACROSS - 1) // ACROSS
    tiles = "".join(f'<div class=tile style="left:{i % ACROSS * W}px;top:{i // ACROSS * H}px">{markup(p).replace("§", str(i))}</div>' for i, p in enumerate(pages))
    page = d / "page.html"
    page.write_text(f"<!DOCTYPE html><html lang=en><head><meta charset=utf-8><style>{CSS}</style></head><body>{tiles}</body></html>")
    size = [str(ACROSS * W), str(rows * H)]
    env = dict(os.environ, NAPKIN_HOME=str(OUT / "home"))
    run = lambda *c: subprocess.run([o.napkin, *c, "--width", size[0], "--height", size[1]], capture_output=True, text=True, env=env, timeout=300)
    r = run("shot", str(page), "-o", str(d / "ours.png"))
    if r.returncode: sys.exit(f"{page}: {r.stderr[-600:]}")
    r = run("inspect", str(page), "--limit", "20000")
    if r.returncode: sys.exit(f"{page}: {r.stderr[-600:]}")
    mine = split([(e["tag"], e["selector"], [e["rect"][k] for k in "xywh"]) for e in json.loads(r.stdout)["elements"]])
    subprocess.run([sys.executable, str(HERE / "chrome_ref.py"), str(page), "-W", size[0], "-H", size[1], "--png", str(d / "chrome.png"), "--boxes", str(d / "chrome.json")], check=True, capture_output=True)
    theirs = split([(b["tag"], b["tag"] + "." + b["class"], [b[k] for k in "xywh"]) for b in json.loads((d / "chrome.json").read_text()) if b["tag"] not in ("head", "style", "meta")])
    a, b = (np.asarray(Image.open(d / n).convert("RGB")).astype(np.int16) for n in ("ours.png", "chrome.png"))
    out = []
    for i in range(len(pages)):
        x, y = i % ACROSS * W, i // ACROSS * H
        p, q = mine[i], theirs[i]
        off = max([max(abs(u - v) for u, v in zip(m[2], t[2])) for m, t in zip(p, q)] or [0]) if [m[0] for m in p] == [t[0] for t in q] else 9999
        dots = int((np.abs(a[y:y + H, x:x + W] - b[y:y + H, x:x + W]).max(axis=2) > o.levels).sum())
        out.append({"off": round(off, 2), "dots": dots, "boxes": [(t[0], *(round(v, 2) for v in (t[2][0] - x, t[2][1] - y, t[2][2], t[2][3]))) for t in q], "ours": [(t[0], *(round(v, 2) for v in (t[2][0] - x, t[2][1] - y, t[2][2], t[2][3]))) for t in p],
                    "picture": (d, x, y)})
    return out


def picture(results, name):
    """Ours beside Chrome's, three pages in a row."""
    out = Image.new("RGB", (2 * W * 3 + 20, max(1, (len(results) + 2) // 3) * (H + 6)), "#888")
    for j, r in enumerate(results):
        at, x, y = r["picture"]
        for side, file in enumerate(("ours.png", "chrome.png")):
            with Image.open(at / file) as im: out.paste(im.convert("RGB").crop((x, y, x + W, y + H)), (j % 3 * (2 * W + 10) + side * W, j // 3 * (H + 6)))
    out.save(OUT / name)


def split(boxes):
    """The boxes in each tile."""
    out = []
    for b in boxes:
        if re.search(r"^div\.tile[^ ]*$", b[1]): out.append([])
        elif out: out[-1].append(b)
    return out


def compare(pages):
    parts = [pages[i:i + ON_SHEET] for i in range(0, len(pages), ON_SHEET)]
    with ThreadPoolExecutor(o.jobs) as pool:
        return [r for part in pool.map(sheet, range(len(parts)), parts) for r in part]


def differs(r):
    """`boxes` when a box is elsewhere, `pixels` when only the picture differs."""
    return "boxes" if r["off"] > .51 else "pixels" if r["dots"] > o.dots else ""


# ---- reducing


def smaller(page):
    """The page with one thing less, once for each thing."""
    def paths(node, at=()):
        yield at, node
        for i, k in enumerate(node[2]):
            if not isinstance(k, str): yield from paths(k, at + (i,))

    def edit(at, change):
        p = copy.deepcopy(page); n = p
        for i in at: n = n[2][i]
        change(n)
        return p
    for at, node in paths(page):
        for i, k in enumerate(node[2]):
            # An element whose text is taken away is another page altogether: a text only gets shorter.
            if not isinstance(k, str) or len(node[2]) > 1 or node[0] == "style": yield edit(at, lambda n: n[2].pop(i))
            if isinstance(k, str) and " " in k and node[0] != "style":
                words = k.split()
                yield edit(at, lambda n: n[2].__setitem__(i, " ".join(words[:len(words) // 2])))
                yield edit(at, lambda n: n[2].__setitem__(i, " ".join(words[:-1])))
            elif not isinstance(k, str) and k[0] != "style":
                # What is in it instead of itself.
                yield edit(at, lambda n: n[2].__setitem__(slice(i, i + 1), n[2][i][2]))
        for i in range(len(node[1])):
            yield edit(at, lambda n: n[1].pop(i))


def reduce(bad):
    """Every page made smaller step by step; a step tries all ways for all pages at once."""
    done = [False] * len(bad)
    for step in range(60):
        tries = [(i, p) for i, (page, kind, _) in enumerate(bad) if not done[i] for p in smaller(page)]
        if not tries: break
        found = compare([p for _, p in tries])
        for i in range(len(bad)):
            if done[i]: continue
            still = [(len(markup(p)), n, p, r) for n, ((k, p), r) in enumerate(zip(tries, found)) if k == i and differs(r) == bad[i][1]]
            if still:
                _, _, p, r = min(still, key=lambda t: t[:2])
                bad[i] = (p, bad[i][1], r)
            else: done[i] = True
        print(f"  step {step + 1}: {len(tries)} pages tried, {done.count(False)} still shrinking", file=sys.stderr, flush=True)
    return bad


def cause(page):
    """Pages with the same declarations most likely differ for the same reason."""
    text = markup(page)
    return tuple(sorted({re.sub(r"[\d.]+", "0", s) for s in re.findall(r"[\w-]+:[^;\"]+", text) if not s.startswith("background:#")}))


a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
a.add_argument("kinds", nargs="+", metavar="KIND")
a.add_argument("--napkin", required=True)
a.add_argument("--seed", default="1")
a.add_argument("--count", type=int, default=100)
a.add_argument("--reduce", action="store_true")
a.add_argument("--only", choices=["boxes", "pixels"], help="only pages that differ in this way")
a.add_argument("--levels", type=int, default=40, help="how far a colour may be off")
a.add_argument("--dots", type=int, default=25, help="how many pixels may be off by more")
a.add_argument("--jobs", type=int, default=4)
a.add_argument("--out", default="/tmp/random-pages")
o = a.parse_args()
OUT = pathlib.Path(o.out)
kinds = list(KINDS) if o.kinds == ["all"] else o.kinds
if set(kinds) - set(KINDS): sys.exit(f"the kinds are {', '.join(KINDS)}")
names = [(k, i) for k in kinds for i in range(o.count)]
pages = [KINDS[k](Maker(f"{k} {o.seed} {i}")) for k, i in names]
found = compare(pages)
bad = []
for k in kinds:
    own = [(n, p, r) for n, p, r in zip(names, pages, found) if n[0] == k]
    off = [(n, p, differs(r), r) for n, p, r in own if differs(r) and o.only in (None, differs(r))]
    print(f"{k}: {len(own) - len(off)} of {len(own)} alike; boxes differ in {sum(d == 'boxes' for _, _, d, _ in off)}, only pixels in {sum(d == 'pixels' for _, _, d, _ in off)}")
    bad += off
picture([r for *_, r in bad[:60]], "different.png")
for n, p, d, r in bad[:40]: print(f"  {n[0]} {n[1]}: {d}, {r['off']} px, {r['dots']} pixels")
if o.reduce and bad:
    small = reduce([(p, d, r) for _, p, d, r in bad])
    seen, text, least = {}, [], []
    for (n, *_), (p, d, r) in zip(bad, small):
        seen.setdefault((d, cause(p)), []).append((len(markup(p)), n, p, r))
    for (d, _), same in sorted(seen.items(), key=lambda s: -len(s[1])):
        _, n, p, r = min(same, key=lambda t: t[0])
        text.append(f"== {len(same)} pages, first {n[0]} {n[1]} (seed {o.seed}): {d}, {r['off']} px, {r['dots']} pixels\n{markup(p)}\n" + "".join(
            f"   {t[0]:6} Chrome {t[1:]}" + ("" if u == t else f"   ours {u[1:]}") + "\n" for t, u in zip(r["boxes"], r["ours"])))
        least.append(p)
    (OUT / "reduced.txt").write_text("\n".join(text))
    picture(compare(least[:60]), "reduced.png")
    print(f"{len(seen)} causes at most, in {OUT / 'reduced.txt'}")
