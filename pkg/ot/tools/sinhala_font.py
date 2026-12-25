#!/usr/bin/env python3
"""Writes pkg/ot/testdata/sinhala.ttf: a few boxes for Sinhala letters, two of which a rule puts together with a vowel sign
into one that hangs lower, and a Latin script without a single language, as Noto Sans Sinhala has it:

    uv run --with fonttools python3 pkg/ot/tools/sinhala_font.py"""
import pathlib

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables import otTables

# Name, code, bottom, top
GLYPHS = [(".notdef", 0, 0, 600), ("pa", 0xDB4, 0, 600), ("tta", 0xDA7, 0, 600), ("ta", 0xDAD, 0, 600), ("ba", 0xDB6, 0, 600), ("u", 0xDD4, -250, -50),
          ("ta_u", 0, -250, 600), ("ba_u", 0, -250, 600)]

b = FontBuilder(1000, isTTF=True)
b.setupGlyphOrder([g[0] for g in GLYPHS])
b.setupCharacterMap({g[1]: g[0] for g in GLYPHS if g[1]})
glyphs = {}
for name, _, low, high in GLYPHS:
    p = TTGlyphPen(None)
    for k, at in enumerate([(50, low), (50, high), (450, high), (450, low)]):
        (p.lineTo if k else p.moveTo)(at)
    p.closePath()
    glyphs[name] = p.glyph()
b.setupGlyf(glyphs)
b.setupHorizontalMetrics({g[0]: (500, 50) for g in GLYPHS})
b.setupHorizontalHeader(ascent=800, descent=-300)
b.setupNameTable({"familyName": "Sinhala Boxes", "styleName": "Regular"})
b.setupOS2(sTypoAscender=800, sTypoDescender=-300, usWinAscent=800, usWinDescent=300)
b.setupPost()
font = b.font
addOpenTypeFeaturesFromString(font, "languagesystem sinh dflt; feature blws { sub ta u by ta_u; sub ba u by ba_u; } blws;")
record = otTables.ScriptRecord()
record.ScriptTag = "latn"
record.Script = otTables.Script()
record.Script.DefaultLangSys, record.Script.LangSysRecord, record.Script.LangSysCount = None, [], 0
scripts = font["GSUB"].table.ScriptList
scripts.ScriptRecord = sorted([*scripts.ScriptRecord, record], key=lambda r: r.ScriptTag)
scripts.ScriptCount = len(scripts.ScriptRecord)
font["head"].created = font["head"].modified = 0
font.recalcTimestamp = False
out = pathlib.Path(__file__).resolve().parent.parent / "testdata/sinhala.ttf"
font.save(out)
print(out, out.stat().st_size, [r.ScriptTag for r in scripts.ScriptRecord])
