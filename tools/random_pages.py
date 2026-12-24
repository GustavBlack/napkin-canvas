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


def select(m):
    """Rules of every kind over a small tree: selectors, layers, scopes, nesting, `!important`, variables."""
    def simple():
        return m.one("b", "i", "u", ".a", ".b", ".c", ".a", ".b", "[x]", "[x=one]", "[x~=two]", "[x^=O i]", "[x$=e]", "[x|=one]", "[x*=n]", ":first-child", ":last-child", ":only-child", ":empty", ":nth-child(2n+1)", ":nth-child(-n+2)",
                     ":nth-last-child(2)", ":nth-of-type(odd)", ":last-of-type", ":only-of-type", ":nth-child(2 of .a)", ":nth-last-child(1 of b)", ":lang(de)", ":dir(rtl)", ":not(.a)", ":not(b,.c)", ":not(.a .b)", ":is(.a,i)", ":is(.a > .b,u)",
                     ":where(.a,.b)", ":has(.a)", ":has(> b)", ":has(+ .b)", ":has(~ i)", ":not(:has(*))", ":is(:has(.c),.a)")

    def compound():
        parts = m.many(1, 3, simple)
        return "".join(sorted(set(parts), key=lambda s: not s[0].isalpha())[:1] + [s for s in sorted(set(parts)) if not s[0].isalpha()][:1 if m.r.random() < .5 else 0])

    def chain():
        out = compound()
        for _ in range(m.r.randrange(0, 3)): out += m.one(" ", " ", " > ", " + ", " ~ ") + compound()
        return out

    def says():
        strong = m.one("", "", "", "", "!important")
        return ";".join(d + strong for d in [m.one(m.color(), m.color(), m.color(), "background:var(--c,#444)", "background:inherit", "background:revert-layer"), *m.some(.4, "--c:" + m.one(*COLORS), "padding:5px", "border-left:4px solid #555", "margin-top:7px", "min-width:30px", "--c:initial", "padding:unset")])

    def rule():
        k, s, d = m.r.random(), ", ".join(m.many(1, 3, chain)), says()
        if k < .4: return f".r§ :is({s}){{{d}}}" if "," in s else f".r§ {s}{{{d}}}"
        if k < .55: return f".r§{{{m.one('', '& ', '> ')}{s}{{{d}}}}}" if "," not in s else f".r§{{{s}{{{d}}}}}"
        if k < .65: return f".r§ {compound()}{{{says()};{m.one('&' + '.b', '& + &', '.a &', ':is(&,.c)', '> *', '&:not(:first-child)')}{{{d}}}}}"
        if k < .8: return f"@scope (.r§{m.one('', ' .a', ' b')}){m.one('', ' to (.c)', ' to (:scope > i)')}{{{m.one(s, ':scope > ' + chain(), '& ' + chain(), ':scope')}{{{d}}}}}"
        if k < .92: return f"@layer {m.one('one', 'two', 'one.in')}§{{.r§ {chain()}{{{d}}}}}"
        return f"{m.one('@media (width > 1px)', '@media not print', '@media (width < 1px), screen', '@supports selector(:has(a))', '@supports not (colour:red)', '@media print')}{{.r§ {chain()}{{{d}}}}}"

    def item(deep=0):
        tag = m.one("b", "b", "i", "i", "u") + m.one("", " class=a", " class=b", " class='a b'", " class=c", " class='c a'") + m.one("", "", "", " x=one", " x='one two'", " x=one-more", " x=Ore") + m.one("", "", "", "", "", " lang=de", " dir=rtl", " lang=de-AT")
        return [tag, [], m.many(1, 4, lambda: item(deep + 1)) if deep < 3 and m.r.random() < .75 else []]
    base = ":where(.r§ *){display:inline-block;vertical-align:top;min-width:15px;min-height:15px;padding:2px;margin:1px;outline:1px solid #999;outline-offset:-1px}style{display:none!important}"
    return ["div class=r§", [GRAY], [["style", [], [base]]] + [["style", [], [rule()]] for _ in range(m.r.randrange(4, 11))] + m.many(3, 6, item)]


def values(m):
    """Lengths and colours that have to be worked out."""
    def number(deep=0):
        if deep > 1 or m.r.random() < .5: return m.one("2", "1.5", ".5", "3", "0.25", "pi", "e")
        a, b = number(deep + 1), number(deep + 1)
        return m.one(f"sqrt({a})", f"pow({a},2)", f"sin({a}*30deg)", f"cos({a})", f"max({a},{b})", f"({a} + {b})", f"abs({a} - {b})", f"exp({a}/2)", f"log({a} + 1,2)", f"sign({a})", f"tan(atan({a}))", f"mod({a}*7,3)", f"hypot({a},{b})", f"round(down,{a}*3)", f"sibling-index()")

    def length(deep=0):
        if deep > 2 or m.r.random() < .3: return m.one(m.px(5, 90), m.px(5, 90), "3em", "2rem", "20%", "35%", "6vw", "5vh", "4vmin", "3vmax", "1in", "2cm", "20mm", "30pt", "4pc", "50Q", "3lh", "2rlh", "10svw", "10cqw", "calc(sibling-index()*9px)")
        a, b, c = length(deep + 1), length(deep + 1), length(deep + 1)
        return m.one(f"calc({a} + {b})", f"calc({a} - {b}/2)", f"calc({a}*{number()})", f"calc({a}/max(1,{number()}))", f"min({a},{b})", f"max({a},{b}/2)", f"clamp({a},{b},{c})", f"clamp(none,{a},{b})", f"round({a},{m.px(3, 20)})", f"round(up,{a},{m.px(3, 20)})", f"round(to-zero,{a},{m.px(3, 20)})",
                     f"mod({a},{m.px(9, 40)})", f"rem({a},{m.px(9, 40)})", f"abs({a} - {b})", f"hypot({m.px(5, 60)},{m.px(5, 60)})", f"calc(sign({m.px(1, 9)} - 5px)*4px + {a})", f"var(--no,{a})", f"calc-size(auto,size + {m.px(5, 40)})" if not deep else a, f"calc({a}*({b}/{m.px(9, 90)})/2)" if "%" not in a + b else a)

    def color(deep=0):
        if deep > 1 or m.r.random() < .45:
            h, a, b = m.r.randrange(0, 720), m.r.randrange(0, 101), m.r.randrange(20, 90)
            return m.one(f"hsl({h} {a}% {b}%)", f"hwb({h} {a // 2}% {b // 2}%)", f"oklch({b}% {a / 400:.3f} {h})", f"oklab({b / 100} {(a - 50) / 200:.3f} {(b - 50) / 200:.3f})", f"lch({b}% {a} {h}deg)", f"lab({b} {a - 50} {b - 60})", f"rgb({a}% {b}% 40%/{b}%)", f"color(display-p3 .{b} .{a:02d} .5)",
                         f"color(srgb-linear .{b} .2 .{a:02d})", f"color(xyz-d50 .3 .{b} .2)", f"color(rec2020 .{b} .4 .2)", f"color(a98-rgb .{b} .5 .1)", f"color(prophoto-rgb .{b} .3 .3)", "rebeccapurple", "tomato", "#3b82f680", f"hsl(none {a}% 50%)", f"oklch(.{b} .1 none)", "light-dark(teal,orange)")
        a, b = color(deep + 1), color(deep + 1)
        space = m.one("oklab", "oklch", "srgb", "hsl", "hwb", "lab", "lch", "srgb-linear", "xyz", "display-p3", "oklch longer hue", "hsl decreasing hue", "lch increasing hue")
        return m.one(f"color-mix(in {space},{a},{b})", f"color-mix(in {space},{a} 30%,{b})", f"color-mix(in {space},{a} 20%,{b} 40%)", f"rgb(from {a} r g calc(b*.5))", f"rgb(from {a} b g r/80%)", f"hsl(from {a} calc(h + 90) s l)", f"hsl(from {a} h s calc(l*.8))",
                     f"oklch(from {a} calc(l*.7) c h)", f"oklch(from {a} l calc(c + .05) calc(h - 60))", f"lab(from {a} l b a)", f"hwb(from {a} h w b)", f"color(from {a} srgb g r b)", f"color(from {a} display-p3 r g b/.7)", f"contrast-color({a})", f"alpha(from {a}/.5)")

    def fill():
        ways = m.one("", " in oklab", " in oklch", " in hsl longer hue", " in lch", " in srgb-linear", " in lab", " in hwb")
        k = m.r.random()
        if k < .5: return "background:" + color()
        if k < .75: return f"background:linear-gradient({m.one('90deg', 'to right', '45deg')}{ways},{color()},{m.one('', '30%,', 'red 40%,')}{color()})"
        return m.one(f"background:radial-gradient(circle{ways},{color()},{color()})", f"background:conic-gradient(from 40deg{ways},{color()},{color()})", f"background:repeating-linear-gradient(90deg{ways},{color()} 0 10px,{color()} 30px)")

    def item():
        return ["div", ["width:" + length(), "height:" + m.one(m.px(12, 40), length()), "max-height:50px", fill(), *m.some(.3, "margin-left:" + length(1), "border-left:" + m.px(1, 9) + " solid " + color(), "padding-top:min(20px," + length(1) + ")", "font-size:" + m.one("20px", "1.3em", "120%", "larger", "small"), "border-radius:" + length(1), "line-height:" + number(1))], []]
    return ["div", [*m.some(.5, "font-size:17px", "line-height:1.2", "width:240px", "color-scheme:dark", "container-type:inline-size")], m.many(3, 7, item)]


def pseudo(m):
    """Boxes made by the style sheet: `::before`, `::after`, first letters and lines, lists, counters, quotes."""
    def text():
        return m.one("'ab'", "''", "'x' counter(n)", "counters(n,'.') ' '", "attr(x)", "open-quote", "close-quote", "counter(n,upper-roman)", "'one\\a two'", "linear-gradient(red,blue)", "attr(y,'none')", "'a' / 'alt'", "counter(n,decimal-leading-zero) ')'", "none", "normal")

    def looks():
        return ";".join([m.color(), *m.some(.4, "display:block", "display:inline-block", "display:flex", "display:table", "display:list-item", "display:contents"), *m.some(.35, "position:absolute;right:0;top:2px", "float:right", "float:left", "position:relative;top:4px", "vertical-align:middle", "vertical-align:super"),
                         *m.some(.45, "width:30px;height:12px", "padding:3px 8px", "margin:0 6px", "border:2px solid #555", "font-size:20px", "counter-increment:n 2", "white-space:pre")])

    def rule():
        k, who = m.r.random(), m.one("p", "li", ".a", "p:nth-of-type(2n)", "li:first-child", "div", "q")
        if k < .45: return f".r§ {who}::{m.one('before', 'after')}{{content:{text()};{looks()}}}"
        if k < .6: return f".r§ {m.one('p', 'li', '.a', 'div')}::first-letter{{{m.color()};{m.one('float:left;padding:4px;font-size:30px', 'font-size:26px', 'padding:0 5px', 'margin-right:9px', 'border:2px solid #555', 'font-weight:700;vertical-align:top', 'line-height:1;font-size:40px;float:left', 'initial-letter:2')}}}"
        if k < .7: return f".r§ {m.one('p', 'li', 'div')}::first-line{{{m.color()};{m.one('font-size:18px', 'letter-spacing:2px', 'font-weight:700', 'line-height:30px', 'word-spacing:6px', 'text-transform:uppercase')}}}"
        if k < .8: return f".r§ {m.one('li', 'li:nth-child(2)')}::marker{{{m.one('font-size:20px', 'content:counter(list-item) &quot;: &quot;'.replace('&quot;', chr(39)), 'content:none', 'font-weight:700', 'content:' + chr(39) + 'mark' + chr(39))}}}"
        return f".r§ {m.one('p', 'li', 'div', 'ol')}{{{m.one('counter-increment:n', 'counter-reset:n', 'counter-reset:n 4', 'counter-set:n 9', 'quotes:' + repr('<<') + ' ' + repr('>>'), 'list-style-position:inside', 'list-style-type:upper-alpha', 'list-style:none', 'display:list-item', 'text-indent:12px', 'list-style-type:' + repr('- '))}}}"

    def item(deep=0):
        k = m.r.random()
        if k < .4: return [m.one("p", "p class=a", "p x=hey", "div class=a"), [m.color(), *m.some(.4, "position:relative", "padding:4px", "text-align:center", "width:130px", "margin:5px 0")], [m.text(1, 12), *([["q", [m.color()], [m.text(1, 3)]]] if m.r.random() < .3 else []), *([["b", [m.color()], [m.text(1, 3)]]] if m.r.random() < .2 else [])]]
        if k < .75: return [m.one("ol", "ul", "ol start=5", "ol reversed", "menu"), [m.color(), *m.some(.4, "padding-left:30px", "margin:4px", "padding:0", "columns:2", "display:flex")],
                            [["li" + m.one("", "", "", " value=7", " class=a", " x=yo"), [m.color(), *m.some(.15, "margin:3px 0", "display:block", "display:flex", "overflow:hidden")], [m.text(1, 7), *([item(deep + 1)] if deep < 1 and m.r.random() < .25 else [])]] for _ in range(m.r.randrange(1, 5))]]
        return ["div", [m.color(), *m.some(.3, "display:flex", "display:grid", "display:inline-block")], m.many(1, 3, lambda: item(deep + 1)) if deep < 2 else [m.text(1, 5)]]
    return ["div class=r§", [GRAY], [["style", [], [rule()]] for _ in range(m.r.randrange(3, 8))] + m.many(2, 5, item)]


def inline(m):
    """Lines: what stands in them and how it is placed."""
    def piece(deep=0):
        k = m.r.random()
        if k < .4: return m.text(1, 5) + " "
        kids = m.many(1, 4, lambda: piece(deep + 1)) if deep < 2 else [m.text(1, 3)]
        if k < .75: return ["span", [m.color(), *m.some(.5, "padding:2px 6px", "border:2px solid #555", "margin:0 5px", "padding:3px;box-decoration-break:clone", "border-radius:6px", "margin:0 -4px"), *m.some(.35, "vertical-align:super", "vertical-align:sub", "vertical-align:middle", "vertical-align:top", "vertical-align:bottom", "vertical-align:5px", "vertical-align:text-top", "vertical-align:text-bottom", "vertical-align:-20%"),
                                                *m.some(.35, "font-size:20px", "font-size:9px", "line-height:1", "line-height:30px", "line-height:2", "font-family:Times New Roman", "font-weight:700"), *m.some(.2, "position:relative;top:5px", "white-space:nowrap", "letter-spacing:2px", "display:inline-flex", "display:contents", "direction:rtl", "white-space:pre")], kids]
        if k < .93: return ["i", [m.one("display:inline-block", "display:inline-block", "display:inline-flex", "display:inline-table", "float:left", "display:inline-grid"), m.color(), *m.some(.6, "width:30px;height:20px", "width:60px", "padding:4px", "margin:3px", "height:35px", "overflow:hidden", "max-width:50%"),
                                     *m.some(.4, "vertical-align:middle", "vertical-align:top", "vertical-align:bottom", "vertical-align:-6px", "vertical-align:text-bottom"), *m.some(.2, "font-size:18px", "line-height:26px")], kids if m.r.random() < .7 else []]
        return m.one("<br>", "<wbr>", "&shy;", "&nbsp;")

    def block():
        return ["p", [m.color(), *m.some(.6, "text-align:center", "text-align:right", "text-align:justify", "text-indent:20px", "text-indent:-10px", "text-align-last:end"), *m.some(.4, "line-height:1", "line-height:26px", "line-height:1.8", "line-height:normal"), *m.some(.35, "white-space:pre-wrap", "white-space:nowrap", "word-break:break-all", "overflow-wrap:anywhere;width:70px", "text-wrap:balance", "hyphens:manual", "line-break:anywhere"),
                       *m.some(.25, "font-size:16px", "padding:5px", "margin:6px 0", "width:60%", "direction:rtl", "text-overflow:ellipsis;overflow:hidden;white-space:nowrap", "letter-spacing:1px", "word-spacing:5px", "tab-size:3")], m.many(2, 7, piece)]
    return ["div", [GRAY], m.many(1, 4, block)]


def sizes(m, deep=0):
    """Plain blocks in each other: margins that meet, widths and heights of all sorts, ratios."""
    def item():
        length = lambda: m.one("50%", "80px", "120px", "fit-content", "min-content", "max-content", "calc(100% - 30px)", "clamp(40px,30%,90px)", "min(100%,150px)", "stretch", "30%")
        style = [*m.some(.6, m.color()), *m.some(.5, "margin:8px 0", "margin:12px", "margin-top:-6px", "margin-bottom:14px", "margin:0 auto", "margin:5% 0", "margin:0 -10px", "margin-left:auto", "margin-bottom:-8px", "margin-block:1em"),
                 *m.some(.3, "padding:6px", "padding:4px 12px", "padding-top:1px", "padding:5%", "border-top:2px solid #555", "border:1px solid #555"), *m.some(.35, "width:" + length()), *m.some(.15, "max-width:" + length()), *m.some(.15, "min-width:" + length()),
                 *m.some(.3, "height:40px", "height:50%", "min-height:30px", "max-height:20px", "height:0", "min-height:50%", "height:fit-content", "min-height:2lh"), *m.some(.12, "aspect-ratio:2", "aspect-ratio:1", "aspect-ratio:16/9"), *m.some(.1, "box-sizing:content-box"),
                 *m.some(.2, "overflow:hidden", "display:flow-root", "display:inline-block", "float:left", "float:right", "clear:both", "position:relative;top:4px", "display:table", "contain:layout")]
        kids = sizes(m, deep + 1)[2] if deep < 3 and m.r.random() < .55 else [m.text(1, 9)] if m.r.random() < .7 else []
        return [m.one("div", "div", "section", "p") if all(isinstance(k, str) for k in kids) else "div", style, kids]
    return ["div", [GRAY, *m.some(.4, "padding:8px", "height:200px", "width:220px", "display:flow-root")], m.many(1, 5, item)]


def layers(m, deep=0):
    """What lies over what: positions, `z-index`, opacity, blending, things that stick out."""
    def item():
        style = [m.color(), "width:" + m.one("90px", "60%", "140px"), "height:" + m.px(30, 80), *m.some(.6, "position:relative", "position:absolute", "position:relative;left:30px;top:-14px", "position:absolute;right:10px;top:12px", "position:absolute;inset:20px 40px"),
                 *m.some(.5, "z-index:1", "z-index:-1", "z-index:2", "z-index:0", "z-index:10"), *m.some(.4, "margin-top:-16px", "margin-left:24px", "margin:6px"), *m.some(.12, "float:left", "float:right", "display:inline-block"),
                 *m.some(.4, "opacity:.6", "opacity:.99", "transform:translate(10px,6px)", "mix-blend-mode:multiply", "mix-blend-mode:difference", "isolation:isolate", "filter:grayscale(1)", "will-change:transform", "overflow:hidden", "backdrop-filter:blur(3px)", "contain:paint", "clip-path:inset(4px)", "perspective:200px"),
                 *m.some(.3, "border:3px solid #555", "outline:4px solid #e11", "box-shadow:0 0 0 5px #36c8", "border-radius:14px", "box-shadow:0 8px 12px #0007")]
        return ["div", style, layers(m, deep + 1)[2] if deep < 2 and m.r.random() < .5 else [m.text(1, 4)]]
    return ["div", [GRAY, "padding:16px", *m.some(.5, "position:relative", "display:flex", "display:grid", "isolation:isolate", "position:relative;z-index:0")], m.many(2, 5, item)]


def lists(m, deep=0):
    kind = lambda: m.one("disc", "circle", "square", "decimal", "upper-roman", "lower-alpha", "none", "'- '", "decimal-leading-zero", "'\\1F449 '", "lower-greek")

    def item():
        kids = [m.text(1, 9)]
        if m.r.random() < .25: kids = [["p", m.some(.5, "margin:6px 0", "font-size:20px"), kids], ["p", [], [m.text(1, 6)]]]
        if deep < 2 and m.r.random() < .25: kids.append(lists(m, deep + 1)[2][0])
        return ["li" + m.one("", "", "", " value=7"), [*m.some(.5, m.color()), *m.some(.4, "margin:6px 0", "padding-left:10px", "display:flex", "list-style-position:inside", "font-size:18px", "line-height:30px", "text-align:right", "break-inside:avoid", "overflow:hidden", "position:relative", "display:block"), *m.some(.1, "list-style-type:" + kind())], kids]
    one = [m.one("ul", "ol", "ol reversed", "ol start=5"), [*m.some(.5, "list-style:" + kind(), "list-style:inside " + kind(), "list-style-type:" + kind()), *m.some(.5, "margin:0", "padding:0", "padding-left:20px", "margin:10px 0"), *m.some(.25, "columns:2", "display:flex;flex-wrap:wrap;gap:4px 24px", "display:grid;gap:6px", "direction:rtl", "display:grid;grid-template-columns:1fr 1fr")], m.many(2, 6, item)]
    return ["div", [GRAY], [one] + ([["dl", m.some(.5, "margin:4px"), [["dt", [m.color()], [m.text(1, 3)]], ["dd", m.some(.4, "margin:0 0 4px 12px"), [m.text(2, 9)]]]]] if m.r.random() < .2 else [])]


def images(m):
    """Drawings and gradients as pictures: how they are fitted, placed and repeated."""
    svg = lambda: m.one("viewBox='0 0 60 30'", "width='60' height='30'", "width='40' height='40' viewBox='0 0 20 20'", "viewBox='0 0 20 40' preserveAspectRatio='none'", "width='50'", "viewBox='0 0 30 30' preserveAspectRatio='xMinYMax slice'")
    url = lambda: "data:image/svg+xml," + f"<svg xmlns='http://www.w3.org/2000/svg' {svg()}><rect width='100%' height='100%' fill='%23fcd34d'/><rect width='14' height='14' fill='%23e11'/><circle cx='20' cy='15' r='8' fill='%2336c'/></svg>"
    place = lambda: m.one("center", "0 0", "100% 100%", "20px 30%", "right 10px bottom 5px", "left 20% top")
    size = lambda: m.one("cover", "contain", "auto", "40px", "50% 60%", "auto 30px", "100% 100%", "30px 20px")
    repeat = lambda: m.one("no-repeat", "repeat", "repeat-x", "space", "round", "round space")
    box = lambda: ["width:" + m.one("120px", "70%", "90px"), "height:" + m.px(40, 100), *m.some(.4, "border:5px solid #5558", "padding:8px", "border-radius:16px", "border:4px dashed #555"), *m.some(.3, "margin:6px")]

    def item():
        k = m.r.random()
        if k < .45: return [f'img src="{url()}"', [*m.some(.6, "width:" + m.one("100px", "50%", "auto")), *m.some(.6, "height:" + m.one("50px", "90px", "auto")), *m.some(.6, "object-fit:contain", "object-fit:cover", "object-fit:none", "object-fit:scale-down"), *m.some(.4, "object-position:" + place()),
                                                  *m.some(.3, "max-width:80px", "max-height:30px", "min-width:90px", "aspect-ratio:1", "aspect-ratio:auto 3/1"), *m.some(.3, "border:4px solid #555", "padding:6px", "border-radius:12px", "display:block", "vertical-align:middle", "display:block;margin:0 auto"), "background:#cde"], []]
        if k < .8: return ["div", [f'background:#cde url(&quot;{url()}&quot;) {place()}/{size()} {repeat()}', *m.some(.3, "background-origin:content-box", "background-clip:padding-box", "background-clip:content-box", "background-origin:border-box"), *box()], []]
        if k < .9: return ["div", [f'border:12px solid #999;border-image:url(&quot;{url()}&quot;) {m.one("8", "10 fill", "30%")} {m.one("stretch", "round", "repeat", "space")}', "width:120px", "height:70px"], []]
        return ["div", [f"background:linear-gradient({m.one('90deg', '30deg', 'to top right')},#6366f1,#f472b6 40%,#fde68a) {place()}/{size()} {repeat()}", *box()], []]
    return ["div", [GRAY, "padding:8px", *m.some(.3, "display:flex;gap:6px", "display:grid;gap:6px;grid-template-columns:1fr 1fr", "display:flex;align-items:center")], m.many(1, 5, item)]


def spans(m):
    """Columns with headings across them, also deep in other boxes, with lists, tables, floats and pictures between them."""
    across = lambda: ["h4", ["column-span:all", m.color(), *m.some(.6, "margin:8px 0", "margin-top:14px", "padding:4px", "margin:0 0 10px", "border-bottom:2px solid #555")], [m.text(1, 5)]]

    def item(deep=0):
        k = m.r.random()
        if k < .16: return across()
        if k < .3 and deep < 2: return [m.one("div", "section", "article"), [*m.some(.5, m.color()), *m.some(.6, "margin:10px 0", "padding:5px", "border:2px solid #555", "margin-bottom:12px")], m.many(1, 4, lambda: item(deep + 1))]
        if k < .4: return ["ul", m.some(.6, "margin:6px 0", "padding-left:18px"), m.many(2, 5, lambda: ["li", m.some(.4, m.color(), "break-inside:avoid", "margin:4px 0"), [m.text(1, 7)]])]
        if k < .5: return ["div", [m.one("float:left", "float:right"), m.color(), "width:" + m.one("30px", "40%"), "height:" + m.px(15, 50), *m.some(.5, "margin:4px")], []]
        if k < .57: return ["div", ["display:" + m.one("flex", "grid"), m.color(), "gap:4px", *m.some(.5, "break-inside:avoid")], m.many(1, 4, lambda: ["div", [m.color()], [m.text(1, 3)]])]
        if k < .65: return ["div", ["height:" + m.px(20, 70), m.color(), *m.some(.6, "margin:6px 0", "break-inside:avoid")], []]
        if k < .7: return ["div", ["position:relative", m.color()], [m.text(1, 6), ["i", ["position:absolute", "right:2px", "top:2px", "width:10px", "height:10px", m.color()], []]]]
        return ["p", [*m.some(.7, m.color()), *m.some(.6, "margin:8px 0", "margin-bottom:10px", "margin-top:12px"), *m.some(.15, "break-after:column", "break-before:column", "break-after:avoid", "break-inside:avoid", "text-indent:12px")], [m.text(3, 20)]]
    return ["div", [GRAY, m.one("columns:2", "columns:3", "columns:100px", "columns:2 120px"), *m.some(.6, "column-gap:8px", "column-gap:24px"), *m.some(.35, "column-rule:1px solid #888", "column-rule:4px dotted #36c"), *m.some(.2, "padding:6px", "height:200px", "max-height:150px")], m.many(3, 9, item)]


def page(m):
    """Pieces of real pages: bars, cards, badges, buttons, prices, quotes, forms, as people write them."""
    round_ = lambda: m.one("border-radius:6px", "border-radius:12px", "border-radius:999px")
    shade = lambda: m.one("box-shadow:0 1px 3px #0003", "box-shadow:0 10px 25px -5px #0004", "border:1px solid #d4d4d8")
    words = lambda a, b, *s: [m.one("p", "span", "div"), [*s], [m.text(a, b)]]
    badge = lambda: ["span", ["display:" + m.one("inline-block", "inline-flex", "inline"), m.color(), "padding:2px 8px", "font-size:11px", round_(), *m.some(.3, "position:absolute;top:-8px;right:8px", "margin-left:6px", "vertical-align:middle", "line-height:1", "text-transform:uppercase;letter-spacing:.08em")], [m.text(1, 3)]]
    button = lambda: [m.one("a", "button", "button"), [m.color(), "padding:" + m.one("6px 14px", "8px", ".5em 1em"), "border:0", round_(), *m.some(.5, "display:inline-flex;align-items:center;gap:6px", "display:block;width:100%", "font:inherit", "white-space:nowrap", "margin-top:auto", "flex-shrink:0")], [*([["i", ["width:12px", "height:12px", "border-radius:50%", "background:#555", *m.some(.6, "display:inline-block", "flex:none")], []]] if m.r.random() < .3 else []), m.text(1, 3)]]
    title = lambda: [m.one("h2", "h3", "h4"), [m.one("margin:0", "margin:0 0 8px", "margin:.5em 0"), "font-size:" + m.one("22px", "clamp(16px,6cqw,28px)", "1.4em", "18px"), "line-height:" + m.one("1.1", "1.25", "normal"), *m.some(.4, "text-wrap:balance", "letter-spacing:-.02em", "max-width:12ch", "font-weight:500")], [m.text(1, 7)]]
    avatar = lambda: ["i", ["width:28px", "height:28px", "flex:none", "border-radius:50%", m.color(), *m.some(.5, "margin-left:-8px", "border:2px solid #fff", "outline:2px solid #fff"), *m.some(.4, "display:inline-block", "display:block")], []]

    def bar():
        return ["nav", ["display:flex", "align-items:center", *m.some(.8, "gap:12px", "justify-content:space-between", "gap:4px 16px;flex-wrap:wrap"), "padding:" + m.one("8px 12px", "10px", "0"), *m.some(.5, m.color(), shade()), *m.some(.2, "position:sticky;top:0")],
                [words(1, 2, "font-weight:700", *m.some(.5, "margin-right:auto")), ["ul", ["display:flex", "gap:10px", "list-style:none", "margin:0", "padding:0"], m.many(2, 4, lambda: ["li", [], [["a", m.some(.4, "padding:4px 6px", "border-bottom:2px solid #36c", "display:block"), [m.text(1, 2)]]]])], *([button()] if m.r.random() < .6 else [])]]

    def card():
        parts = [title(), words(3, 12, *m.some(.5, "margin:4px 0 10px", "color:#555", "font-size:12px", "overflow:hidden;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical", "overflow:hidden;text-overflow:ellipsis;white-space:nowrap")), *m.many(0, 2, badge), *m.many(0, 2, button)]
        if m.r.random() < .35: parts.insert(0, ["div", ["aspect-ratio:" + m.one("16/9", "3/1", "2"), "background:linear-gradient(120deg,#6366f1,#f472b6)", *m.some(.6, "margin:-12px -12px 10px", "border-radius:6px")], []])
        return ["article", ["padding:12px", "background:#fff", round_().replace("999px", "10px"), shade(), *m.some(.4, "position:relative", "overflow:hidden", "display:flex;flex-direction:column;gap:6px", "display:flex;flex-direction:column;align-items:flex-start", "border-left:4px solid #36c")], parts]

    def piece():
        k = m.r.random()
        if k < .2: return bar()
        if k < .4: return card()
        if k < .55: return ["div", ["display:grid", "grid-template-columns:" + m.one("repeat(auto-fit,minmax(90px,1fr))", "1fr 1fr", "2fr 1fr", "repeat(3,1fr)"), "gap:" + m.one("8px", "12px", "1px")], m.many(2, 4, card)]
        if k < .65: return ["div", ["display:flex", "align-items:center", *m.some(.6, "gap:8px", "flex-wrap:wrap", "justify-content:center")], [*m.many(1, 4, avatar), words(1, 6, *m.some(.5, "flex:1;min-width:0", "margin-left:auto")), *m.many(0, 2, badge)]]
        if k < .75: return ["blockquote", [m.one("margin:0", "margin:8px 0"), "padding:4px 0 4px 14px", "border-left:3px solid #36c", *m.some(.4, "font-size:17px;line-height:1.4", "font-style:italic")], [words(4, 14), ["footer", ["margin-top:6px", "font-size:11px"], [m.text(1, 4)]]]]
        if k < .85: return ["form", ["display:" + m.one("flex", "grid", "block"), "gap:6px", *m.some(.4, "max-width:220px", "align-items:end")], [["label", ["display:" + m.one("block", "grid", "inline")], [m.text(1, 2), ["input", [m.one("width:100%", "width:120px", "display:block"), "padding:6px 8px", "border:1px solid #aaa", "border-radius:6px", "font:inherit"], []]]], button()]]
        if k < .93: return ["div", ["display:flex", "align-items:baseline", "gap:4px"], [["span", ["font-size:30px", "font-weight:700", *m.some(.5, "line-height:1")], ["$" + str(m.r.randrange(9, 99))]], ["span", ["font-size:12px"], ["/month"]], *m.many(0, 2, badge)]]
        return ["hr", m.some(.7, "border:0;border-top:1px solid #aaa", "margin:12px 0", "border:0;height:1px;background:#aaa", "width:40px;margin:10px auto"), []]
    return ["main", ["container-type:inline-size", *m.some(.7, "padding:12px", "display:grid;gap:10px", "display:flex;flex-direction:column;gap:12px"), *m.some(.5, "background:#f4f4f5")], m.many(1, 4, piece)]


KINDS = {f.__name__: f for f in (grid, flex, nested, table, columns, floats, positioned, sticky, container, transform, clip, mask, decor, select, values, pseudo, inline, sizes, layers, lists, images, spans, page)}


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
        off = max([max(abs(u - v) for u, v in zip(m[2], t[2])) for m, t in zip(p, q) if shows(m, t)] or [0]) if [m[0] for m in p] == [t[0] for t in q] else 9999
        dots = int((np.abs(a[y:y + H, x:x + W] - b[y:y + H, x:x + W]).max(axis=2) > o.levels).sum())
        out.append({"off": round(off, 2), "dots": dots, "boxes": [(t[0], *(round(v, 2) for v in (t[2][0] - x, t[2][1] - y, t[2][2], t[2][3]))) for t in q], "ours": [(t[0], *(round(v, 2) for v in (t[2][0] - x, t[2][1] - y, t[2][2], t[2][3]))) for t in p],
                    "picture": (d, x, y)})
    return out


def shows(ours, chrome):
    """Where an empty inline box or a line break would be is nothing a page can show."""
    return ours[0] not in ("br", "wbr") and not (ours[0] in ("span", "i", "b", "em", "a") and ours[2][2] == chrome[2][2] == 0)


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
