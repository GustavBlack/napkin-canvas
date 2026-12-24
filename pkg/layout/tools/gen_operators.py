#!/usr/bin/env python3
"""Writes ../operators.blood from the operator dictionary of the MathML Core specification.

    gen_operators.py mathml-core.html      (https://w3c.github.io/mathml-core/)"""
import html, pathlib, re, sys

text = html.unescape(re.sub(r"<[^>]+>", " ", pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")))
table = re.search(r"716\s+entries\s+\(236\s+ranges.*?Figure\s+27", text, re.S).group(0)
runs = [(int(a, 16), int(b or a, 16)) for a, b in re.findall(r"0x([0-9A-F]{4})(?:–0x([0-9A-F]{4}))?", table)]
assert len(runs) == 236 and sum(b - a + 1 for a, b in runs) == 716
assert [a % 0x4000 for a, _ in runs] == sorted(a % 0x4000 for a, _ in runs)
axis = re.search(r"intrinsic\s+stretch\s+axis\s+a?\s*Unicode\s+character\s+c\s+is\s+inline(.*?)Figure\s+28", text, re.S).group(1)
wide = [int(x, 16) for x in re.findall(r"U\+([0-9A-F]{4,5})\b", axis)]
assert len(wide) == 246 and wide == sorted(wide)
spans = []
for c in wide:
    if spans and spans[-1][1] == c - 1: spans[-1][1] = c
    else: spans.append([c, c])
pairs = re.findall(r"'([^']{2})'", re.search(r"Operators_2_ascii_chars\s+18 entries(.*?)Operators_fence", text, re.S).group(1))
assert len(pairs) == 18


def rows(xs, per):
    return "\n".join("    " + ", ".join(xs[i:i + per]) + "," for i in range(0, len(xs), per))


out = f"""namespace layout

// Written by tools/gen_operators.py from the tables of MathML Core.

/// First and last entry of each run of operators, by `entry % 0x4000`: the character with 0x1c00 taken off
/// from U+2000 on, 0x1000 more for a prefix and 0x2000 more for a postfix. `entry >> 12` is the category.
priv const OPERATORS: [u32; {len(runs) * 2}] = [
{rows([f"0x{x:04x}" for r in runs for x in r], 16)}
]
/// First and last of each run of characters that stretch along the line.
priv const WIDE_OPERATORS: [u32; {len(spans) * 2}] = [
{rows([f"0x{x:04x}" for r in spans for x in r], 16)}
]
/// Operators of two characters, which are looked up as U+0320 and on.
priv const PAIR_OPERATORS: [str; {len(pairs)}] = [{", ".join('"' + p + '"' for p in pairs)}]
"""
(pathlib.Path(__file__).parent.parent / "operators.blood").write_text(out)
print(len(runs), "runs", len(spans), "spans", pairs)
