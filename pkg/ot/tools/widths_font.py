#!/usr/bin/env python3
"""Writes pkg/ot/testdata/widths.ttf, a variable font of a few squares that get wider by odd amounts from weight 400 to 900:

    uv run --with fonttools python3 pkg/ot/tools/widths_font.py"""
import pathlib

from fontTools.designspaceLib import AxisDescriptor, DesignSpaceDocument, SourceDescriptor
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.varLib import build

NAMES = [".notdef", "a", "b", "c"]


def master(wider):
    b = FontBuilder(1000, isTTF=True)
    b.setupGlyphOrder(NAMES)
    b.setupCharacterMap({ord(n): n for n in NAMES[1:]})
    glyphs, widths = {}, {}
    for i, n in enumerate(NAMES):
        w = 500 + wider * (7 + 6 * i)
        p = TTGlyphPen(None)
        for k, at in enumerate([(50, 0), (50, 500), (w - 50, 500), (w - 50, 0)]):
            (p.lineTo if k else p.moveTo)(at)
        p.closePath()
        glyphs[n], widths[n] = p.glyph(), (w, 50)
    b.setupGlyf(glyphs)
    b.setupHorizontalMetrics(widths)
    b.setupHorizontalHeader(ascent=800, descent=-200)
    b.setupNameTable({"familyName": "Widths", "styleName": "Regular"})
    b.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    b.setupPost()
    return b.font


d = DesignSpaceDocument()
d.addAxis(AxisDescriptor(tag="wght", name="Weight", minimum=400, default=400, maximum=900))
for i, w in enumerate((400, 900)):
    d.addSource(SourceDescriptor(font=master(i), location={"Weight": w}, name=str(w)))
font = build(d)[0]
font["head"].created = font["head"].modified = 0
font.recalcTimestamp = False
out = pathlib.Path(__file__).resolve().parent.parent / "testdata/widths.ttf"
font.save(out)
print(out, out.stat().st_size, "HVAR" in font)
