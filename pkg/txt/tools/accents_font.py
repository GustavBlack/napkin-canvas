#!/usr/bin/env python3
"""Writes pkg/txt/testdata/accents.ttf: letters that are all half an em wide, with an `ê` and an acute accent but no `ế`,
a hyphen-minus but none of the other hyphens, an `x` that is wider after a space or another such `x`, and the letters of
two Japanese texts:

    uv run --no-project --with fonttools python3 pkg/txt/tools/accents_font.py"""
import pathlib

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

CHARS = {"space": " ", "hyphen": "-", "ecircumflex": "ê", "acutecomb": "\u0301", "el": "л"}
CHARS |= {c: c for c in "abcdefghijklmnopqrstuvwxyz"} | {f"n{c}": c for c in "0123456789"}
CHARS |= {f"uni{ord(c):04X}": c for c in "東京へ行きましょうプライバシーポリーと利用規約に同意する"}
WIDTHS = {"space": 250, "hyphen": 300, "acutecomb": 0, "x.alt": 800}

names = [".notdef", *CHARS, "x.alt"]
b = FontBuilder(1000, isTTF=True)
b.setupGlyphOrder(names)
b.setupCharacterMap({ord(c): n for n, c in CHARS.items()})
glyphs = {}
for n in names:
    p = TTGlyphPen(None)
    if n != "space":
        for k, at in enumerate([(50, 0), (50, 400), (250, 400), (250, 0)]):
            (p.lineTo if k else p.moveTo)(at)
        p.closePath()
    glyphs[n] = p.glyph()
b.setupGlyf(glyphs)
b.setupHorizontalMetrics({n: (WIDTHS.get(n, 500), 0 if n == "space" else 50) for n in names})
b.setupHorizontalHeader(ascent=800, descent=-200)
b.setupNameTable({"familyName": "Accents", "styleName": "Regular"})
b.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
b.setupPost()
addOpenTypeFeaturesFromString(b.font, "feature calt { sub [space x.alt] x' by x.alt; } calt;")
b.font["head"].created = b.font["head"].modified = 0
b.font.recalcTimestamp = False
out = pathlib.Path(__file__).resolve().parent.parent / "testdata/accents.ttf"
b.font.save(out)
print(out, out.stat().st_size)
