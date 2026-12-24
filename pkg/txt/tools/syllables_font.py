#!/usr/bin/env python3
"""Writes pkg/txt/testdata/syllables-0.ttf and -1.ttf, a square each for three Khmer letters, one of them a vowel sign that
takes room of its own. The second font makes one glyph of a letter and its vowel sign, as many Khmer fonts do:

    uv run --no-project --with fonttools python3 pkg/txt/tools/syllables_font.py"""
import pathlib

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

LETTERS = {"sa": 0x179F, "ha": 0x17A0, "aa": 0x17B6}
WIDTHS = {".notdef": 500, "sa": 500, "ha": 500, "aa": 500, "sa_aa": 1000, "ha_aa": 1000}
JOIN = """languagesystem DFLT dflt;
languagesystem khmr dflt;
feature ccmp { sub sa aa by sa_aa; sub ha aa by ha_aa; } ccmp;"""

for joined in (0, 1):
    b = FontBuilder(1000, isTTF=True)
    b.setupGlyphOrder(list(WIDTHS))
    b.setupCharacterMap({c: n for n, c in LETTERS.items()})
    glyphs = {}
    for n, w in WIDTHS.items():
        p = TTGlyphPen(None)
        for k, at in enumerate([(50, 0), (50, 500), (w - 50, 500), (w - 50, 0)]):
            (p.lineTo if k else p.moveTo)(at)
        p.closePath()
        glyphs[n] = p.glyph()
    b.setupGlyf(glyphs)
    b.setupHorizontalMetrics({n: (w, 50) for n, w in WIDTHS.items()})
    b.setupHorizontalHeader(ascent=800, descent=-200)
    b.setupNameTable({"familyName": f"Syllables {joined}", "styleName": "Regular"})
    b.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    b.setupPost()
    if joined:
        b.addOpenTypeFeatures(JOIN)
    b.font["head"].created = b.font["head"].modified = 0
    b.font.recalcTimestamp = False
    out = pathlib.Path(__file__).resolve().parent.parent / f"testdata/syllables-{joined}.ttf"
    b.font.save(out)
    print(out, out.stat().st_size)
