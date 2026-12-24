#!/usr/bin/env python3
"""Writes ../charset_tables.blood from the indexes and labels of the Encoding Standard.

    gen_charsets.py DIR      (a folder; what is missing is fetched from https://encoding.spec.whatwg.org/)"""
import json, pathlib, sys, urllib.request

where = pathlib.Path(sys.argv[1])
WIDE = {"big5": "BIG5", "euc-kr": "EUC_KR", "gb18030": "GB", "jis0208": "JIS"}


def get(name):
    f = where / name
    if not f.exists(): f.write_bytes(urllib.request.urlopen(f"https://encoding.spec.whatwg.org/{name}").read())
    return f.read_text(encoding="utf-8")


def index(name):
    rows = [q.split("\t") for q in get(f"index-{name}.txt").split("\n") if q and q[0] != "#"]
    return {int(q[0]): int(q[1], 16) for q in rows}


def lit(codes):
    out = []
    for c in codes:
        ch = chr(c)
        plain = c > 0xff and ch.isprintable() and not 0xe000 <= c < 0xf900
        # What combines or turns the direction of a line is better read as a number.
        out.append(ch if plain and not 0x300 <= c < 0x370 and not 0x590 <= c < 0x700 else f"\\u{{{c:x}}}")
    return "".join(out)


names, singles = [], []
for group in json.loads(get("encodings.json")):
    for e in group["encodings"]:
        name = e["name"].lower()
        if name in ("replacement", "x-user-defined", "iso-2022-jp"): continue
        if "single-byte" in group["heading"] and name != "iso-8859-8-i": singles.append(name)
        names.append((name.removesuffix("-i"), [q for q in e["labels"]]))
out = ["namespace doc\n\n// Written by tools/gen_charsets.py from the Encoding Standard.\n",
       "/// Encodings with all of their names, the own one first.\npriv const CHARSETS: str = \"" + "|".join(" ".join([n] + [q for q in all_ if q != n]) for n, all_ in names) + "\"",
       "/// Encodings of one byte in the order of `SINGLE_BYTES`, which has what 128 to 255 stand for in each.\npriv const SINGLES: str = \"" + " ".join(singles) + "\""]
text = []
for n in singles:
    t = index(n); text += [t.get(i, 0xfffd) for i in range(128)]
out.append(f'priv const SINGLE_BYTES: str = "{lit(text)}"')
for name, const in WIDE.items():
    t = index(name); runs = []
    for p in sorted(t):
        if runs and runs[-1][0] + runs[-1][1] == p: runs[-1][1] += 1
        else: runs.append([p, 1])
    nums = [str(x) for r in runs for x in r]
    rows = "\n".join("    " + ", ".join(nums[i:i + 24]) + "," for i in range(0, len(nums), 24))
    out.append(f"/// First pointer and length of each run of `{const}_TEXT`.\npriv const {const}_RUNS: [u16; {len(nums)}] = [\n{rows}\n]\npriv const {const}_TEXT: str = \"{lit(t[p] for p in sorted(t))}\"")
r = sorted(index("gb18030-ranges").items()); nums = [str(x) for q in r for x in q]
rows = "\n".join("    " + ", ".join(nums[i:i + 24]) + "," for i in range(0, len(nums), 24))
out.append(f"/// Pointer and character that the runs of GB 18030's four bytes begin with.\npriv const GB_RANGES: [u32; {len(nums)}] = [\n{rows}\n]")
pathlib.Path(__file__).resolve().parents[1].joinpath("charset_tables.blood").write_text("\n\n".join(out) + "\n", encoding="utf-8")
