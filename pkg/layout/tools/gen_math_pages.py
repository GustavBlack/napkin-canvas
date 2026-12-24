#!/usr/bin/env python3
"""Two small fonts for formulas, one with a `MATH` table, and the pages of `fixtures/pages` that are set in them.

    uv run --no-project --with fonttools python pkg/layout/tools/gen_math_pages.py
    CHROME=... pkg/layout/fixtures/record.py pkg/layout/fixtures/pages/math-*.html

Every letter is a rectangle of a size of its own, so all systems put the boxes in the same places."""
import html, pathlib, re, sys

from fontTools.fontBuilder import FontBuilder
from fontTools.otlLib.builder import buildMathTable
from fontTools.pens.t2CharStringPen import T2CharStringPen

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from math_corpus import F, NEST, PLAIN

OUT = pathlib.Path(__file__).resolve().parents[1] / "fixtures" / "pages"
EM, X_HEIGHT = 1024, 470
TALL, BIG, WIDE = "()[]{}|‖⌊⌋⌈⌉⟨⟩√", "∑∏∫∮∬∭⋃⋂", "→⟶⏞⏟¯^~˜ˇ⟹"
# Not what the defaults without a table are, and no two alike.
CONSTANTS = dict(
    ScriptPercentScaleDown=75, ScriptScriptPercentScaleDown=50, DelimitedSubFormulaMinHeight=1500, DisplayOperatorMinHeight=1500, MathLeading=150, AxisHeight=260, AccentBaseHeight=450,
    FlattenedAccentBaseHeight=660, SubscriptShiftDown=190, SubscriptTopMax=370, SubscriptBaselineDropMin=170, SuperscriptShiftUp=380, SuperscriptShiftUpCramped=310, SuperscriptBottomMin=130,
    SuperscriptBaselineDropMax=230, SubSuperscriptGapMin=150, SuperscriptBottomMaxWithSubscript=370, SpaceAfterScript=43, UpperLimitGapMin=105, UpperLimitBaselineRiseMin=120, LowerLimitGapMin=95,
    LowerLimitBaselineDropMin=610, StackTopShiftUp=450, StackTopDisplayStyleShiftUp=690, StackBottomShiftDown=355, StackBottomDisplayStyleShiftDown=695, StackGapMin=145, StackDisplayStyleGapMin=355,
    StretchStackTopShiftUp=120, StretchStackBottomShiftDown=610, StretchStackGapAboveMin=95, StretchStackGapBelowMin=165, FractionNumeratorShiftUp=405, FractionNumeratorDisplayStyleShiftUp=685,
    FractionDenominatorShiftDown=355, FractionDenominatorDisplayStyleShiftDown=695, FractionNumeratorGapMin=62, FractionNumDisplayStyleGapMin=170, FractionRuleThickness=74, FractionDenominatorGapMin=52,
    FractionDenomDisplayStyleGapMin=160, SkewedFractionHorizontalGap=350, SkewedFractionVerticalGap=70, OverbarVerticalGap=185, OverbarRuleThickness=66, OverbarExtraAscender=81, UnderbarVerticalGap=175,
    UnderbarRuleThickness=66, UnderbarExtraDescender=91, RadicalVerticalGap=83, RadicalDisplayStyleVerticalGap=171, RadicalRuleThickness=68, RadicalExtraAscender=78, RadicalKernBeforeDegree=65,
    RadicalKernAfterDegree=-335, RadicalDegreeBottomRaisePercent=60)


def font(chars, name, table):
    """Rectangles for `chars`; with `table` those that grow do."""
    boxes, cmap, order = {".notdef": (500, 0, 0)}, {}, [".notdef"]

    def add(glyph, w, lo, hi):
        boxes[glyph] = (w, lo, hi); order.append(glyph)
        return glyph

    tall, wide, slants = {}, {}, {}
    for c in sorted(chars):
        u = ord(c); g = f"u{u:05X}"; cmap[u] = g
        # Letters have a height by kind and a width of their own.
        k = u * 37 % 11
        if c.isspace(): add(g, 256 if u != 0x2009 else 170, 0, 0)
        elif c in TALL: add(g, 330 + k * 9, -190 - k, 745 + k)
        elif c in BIG: add(g, 700 + k * 20, -220, 730)
        elif c in WIDE: add(g, 610 + k * 10, 520, 680) if c not in "→⟶⟹" else add(g, 900 + k * 10, 90, 430)
        # Chrome takes `ex` from this letter on macOS, and from the font's table elsewhere.
        elif c == "x": add(g, 500, 0, X_HEIGHT)
        else: add(g, 440 + k * 23, -200 if k % 4 == 0 else -12, 470 if k % 3 == 0 else 690)
        w, lo, hi = boxes[g]
        if c in TALL:
            mid = (lo + hi) // 2
            sizes = [g] + [add(f"{g}.{n}", w + n * 40, mid - h // 2, mid + h // 2) for n, h in ((1, 1300), (2, 1900), (3, 2700))]
            # The lowest piece of the root reaches below its place, as in STIX Two Math.
            parts = [(add(f"{g}.b", w + 90, -30 if c == "√" else 0, 900), 0, 0, 200), (add(f"{g}.x", w + 90, 0, 500), 1, 250, 250), (add(f"{g}.t", w + 90, 0, 900), 0, 200, 0)]
            tall[g] = sizes, ([(p, f, a, b, boxes[p][2]) for p, f, a, b in parts], 0) if c not in "⟨⟩" else None
        elif c in BIG:
            tall[g] = [g, add(f"{g}.1", w + 330, -460, 1040)], None
            if c in "∫∮∬∭": slants[g], slants[f"{g}.1"] = 130, 210
        elif c in WIDE:
            wide[g] = [g] + [add(f"{g}.{n}", v, lo, hi + n * 20) for n, v in ((1, 1500), (2, 2600), (3, 5200))], None
    b = FontBuilder(EM, isTTF=False); b.setupGlyphOrder(order); b.setupCharacterMap(cmap)
    strings = {}
    for g, (w, lo, hi) in boxes.items():
        p = T2CharStringPen(w, None)
        # Side bearings of nothing: a stretched arrow reaches from edge to edge.
        if hi > lo: p.moveTo((0, lo)); p.lineTo((w, lo)); p.lineTo((w, hi)); p.lineTo((0, hi)); p.closePath()
        strings[g] = p.getCharString()
    b.setupCFF(name, {"FullName": name}, strings, {})
    b.setupHorizontalMetrics({g: (v[0], 0) for g, v in boxes.items()}); b.setupHorizontalHeader(ascent=832, descent=-256)
    b.setupNameTable({"familyName": name, "styleName": "Regular"}); b.setupPost(underlinePosition=-120, underlineThickness=60)
    b.setupOS2(sTypoAscender=832, sTypoDescender=-256, usWinAscent=832, usWinDescent=256, sxHeight=X_HEIGHT, sCapHeight=690)
    if table:
        cover = lambda of: {g: ([(v, boxes[v][0] if of is wide else boxes[v][2] - boxes[v][1]) for v in s]) for g, (s, _) in of.items()}
        joined = lambda of: {g: a for g, (_, a) in of.items() if a}
        buildMathTable(b.font, constants=CONSTANTS, italicsCorrections=slants, minConnectorOverlap=60, vertGlyphVariants=cover(tall), horizGlyphVariants=cover(wide), vertGlyphAssembly=joined(tall))
    b.font["head"].created = b.font["head"].modified = 0; b.font.recalcTimestamp = False
    b.save(OUT / f"{name}.otf")


def main():
    pages = {}
    for title, items, stacked in (("math-formulas", F, True), ("math-formulas-inline", F, False), ("math-nested", NEST, True), ("math-odd", PLAIN, True), ("math-plain", {**F, **NEST}, True)):
        cells = "\n".join(f'<div id={k}>{"" if stacked else "so "}<math{" display=block" if stacked else ""}>{v}</math>{"" if stacked else " it is"}</div>' for k, v in items.items())
        pages[title] = f"""<!doctype html><meta charset=utf-8><!-- size 1200 900 --><title>{title}</title>
<style>@font-face{{font-family:T;src:url({"MathPlain" if title == "math-plain" else "MathTest"}.otf)}}
*{{box-sizing:border-box}}body{{margin:0;font:28px/1.4 T;display:grid;grid-template-columns:repeat(3,400px)}}math{{font-family:T}}div{{overflow:hidden;padding:4px}}</style>
{cells}
"""
    chars = set(html.unescape(re.sub(r"<[^>]*>", "", "".join([*F.values(), *NEST.values(), *PLAIN.values()])))) | set("so it is") | {"√"}
    # The slanted letters that `<mi>` shows.
    for i, c in enumerate("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"):
        if c in chars: chars.add("\u210e" if c == "h" else chr(0x1d434 + i))
    for at, first, n in ((0x391, 0x1d6e2, 25), (0x3b1, 0x1d6fc, 25)):
        for i in range(n):
            if chr(at + i) in chars: chars.add(chr(first + i))
    chars |= {"\U0001d6a4", "\U0001d6a5"}
    font(chars, "MathTest", True); font(chars, "MathPlain", False)
    for name, text in pages.items(): (OUT / f"{name}.html").write_text(text, encoding="utf-8")


if __name__ == "__main__":
    main()
