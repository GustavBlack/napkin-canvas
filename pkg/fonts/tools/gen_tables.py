#!/usr/bin/env python3
"""Writes tables.blood: which fonts macOS falls back to, asked of CoreText once and kept as data.

  python3 -I gen_tables.py CORETEXT EMOJI_DATA SCRATCH OUT

CORETEXT is coretext.m built; EMOJI_DATA is emoji-data.txt of the Unicode Character Database. Run it on
the macOS whose choices are wanted, with only the fonts installed that came with it: families of
other makers fall under the general rule and are left out.
"""
import collections, itertools, os, re, struct, subprocess, sys, unicodedata

tool, emoji, scratch, out_path = sys.argv[1:5]
ROOTS = ["/System/Library/Fonts", "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Reserved"]
LANGS = ["en", "ja", "ko", "zh-Hant", "zh-HK", "zh-MO", "ur", "ar", "my"]


def u16(d, o): return struct.unpack_from(">H", d, o)[0]
def u32(d, o): return struct.unpack_from(">I", d, o)[0]


def coverage(t):
    best, rank = None, -1
    for i in range(u16(t, 2)):
        p, e, o = struct.unpack_from(">HHI", t, 4 + 8 * i)
        r = {(3, 10): 9, (0, 6): 8, (0, 4): 7, (3, 1): 6, (0, 3): 5, (0, 2): 4, (0, 1): 3, (0, 0): 2, (3, 0): 1}.get((p, e), -1)
        if r > rank and u16(t, o) in (4, 6, 12, 13): rank, best = r, o
    s = set()
    if best is None: return s
    f = u16(t, best)
    if f in (12, 13):
        for i in range(u32(t, best + 12)):
            a, b, g = struct.unpack_from(">III", t, best + 16 + 12 * i)
            s.update(range(a + (g == 0 and f == 12), b + 1))
    elif f == 6:
        a = u16(t, best + 6)
        s.update(a + i for i in range(u16(t, best + 8)) if u16(t, best + 10 + 2 * i))
    else:
        n = u16(t, best + 6) // 2
        for i in range(n):
            e, a = u16(t, best + 14 + 2 * i), u16(t, best + 16 + 2 * n + 2 * i)
            d, r = u16(t, best + 16 + 4 * n + 2 * i), u16(t, best + 16 + 6 * n + 2 * i)
            for c in range(a, min(e, 0xfffe) + 1):
                q = best + 16 + 6 * n + 2 * i + r + 2 * (c - a)
                g = c + d & 65535 if r == 0 else (u16(t, q) if q + 2 <= len(t) else 0)
                if g: s.add(c)
    return s


def family(t, ids=(1, 16)):
    best, rank = "", 0
    base = u16(t, 4)
    for i in range(u16(t, 2)):
        p, e, l, n, ln, o = struct.unpack_from(">6H", t, 6 + 12 * i)
        if n not in ids: continue
        r = (3 if (p, l) == (3, 0x409) else 2 if (p, l) == (1, 0) else 1) + (4 if n == 16 else 0)
        if r > rank: rank, best = r, t[base + o:base + o + ln].decode("mac_roman" if p == 1 else "utf-16-be", "replace")
    return best


# By PostScript name, the style ot reads; by family, the characters of the face nearest to regular.
FILE_STYLE = {}
COVER, NEAR = collections.defaultdict(set), {}
for root in ROOTS:
    for dp, _, fs in os.walk(root):
        for f in fs:
            d = open(os.path.join(dp, f), "rb").read()
            if d[:4] == b"ttcf": offs = [u32(d, 12 + 4 * i) for i in range(u32(d, 8))]
            elif d[:4] in (b"\0\1\0\0", b"OTTO", b"true"): offs = [0]
            else: continue
            for o in offs:
                t = {d[o + 12 + 16 * k:o + 16 + 16 * k]: (u32(d, o + 20 + 16 * k), u32(d, o + 24 + 16 * k)) for k in range(u16(d, o + 4))}
                if b"name" not in t or b"cmap" not in t: continue
                at, n = t[b"name"]; c, m = t[b"cmap"]
                fam = family(d[at:at + n])
                if b"fvar" not in t:
                    def g(tag, at, k=2): a, m_ = t.get(tag, (0, 0)); return int.from_bytes(d[a + at:a + at + k], "big") if at + k <= m_ else 0
                    w, wd, mac, sel = g(b"OS/2", 4), g(b"OS/2", 6), g(b"head", 44), g(b"OS/2", 62)
                    if t.get(b"OS/2", (0, 0))[1] < 8: w, wd = 400, 5
                    w = 400 if w == 0 else w * 100 if w < 10 else w
                    FILE_STYLE[family(d[at:at + n], (6,))] = (w, wd, int(bool(sel & 0x201 or mac & 2 or g(b"post", 4, 4) or g(b"hhea", 20))))
                far = abs(u16(d, t[b"OS/2"][0] + 4) - 400) if b"OS/2" in t else 0
                far += b"head" in t and (u16(d, t[b"head"][0] + 44) & 2)
                if far < NEAR.get(fam, 9999): NEAR[fam] = far; COVER[fam] = coverage(d[c:c + m])


def run(*a): return subprocess.run([tool, *a], check=True, capture_output=True, text=True).stdout.splitlines()


def unique(l): return list(dict.fromkeys(l))


# ---- the cascades

names_file = os.path.join(scratch, "families.txt")
open(names_file, "w").write("".join(f + "\n" for f in sorted(COVER) if f and not f.startswith(".") and f != "System Font"))
lists = collections.defaultdict(dict)
for line in run("lists", names_file, *LANGS):
    lang, name, _, members = line.split("\t")
    lists[name][lang] = unique(members.split("|"))
classes, of_class = [], {}


def fits(name, master): return all([x for x in master[l] if x != name] == [x for x in lists[name][l] if x != name] for l in LANGS)


# The general rule first: it is what a font nobody knows gets.
order = ["Arial", "Georgia", "Papyrus", "Zapfino", "Herculanum", "Menlo", "Courier New"]
order += sorted(lists, key=lambda n: (-len(lists[n]["en"]), n))
for name in order:
    for i, m in enumerate(classes):
        if fits(name, m): of_class[name] = i; break
    else:
        of_class[name] = len(classes)
        classes.append(lists[name])

# ---- the fonts without a file

virtual = collections.defaultdict(dict)
for line in run("virtual"):
    v, a, b, f = line.split("\t")
    for c in range(int(a, 16), int(b, 16) + 1): virtual[v][c] = f
made = {}
for v, chars in virtual.items():
    want = {c: f for c, f in chars.items() if f not in ("Bodoni Ornaments", "Apple Color Emoji", "Symbol", v)}
    members = unique(want.values())
    alias = {".SF NS": "System Font"}
    if len(members) > 6 or v == ".AppleIndicFont": best = members
    else: best = min(itertools.permutations(members), key=lambda o: sum(next((f for f in o if c in COVER[alias.get(f, f)]), None) != want[c] for c in want))
    wrong = [c for c in want if next((f for f in best if c in COVER[alias.get(f, f)]), None) != want[c]]
    union = set().union(*(COVER[alias.get(f, f)] for f in best))
    extra = len(union - set(chars))
    print(f"{v}: {list(best)}, {len(wrong)} of {len(want)} from another member, {extra} characters more", [hex(c) for c in wrong[:8]])
    made[v] = (list(best), set(chars) if extra > 40 else None)

# ---- beyond the cascades: one answer whatever the font, so every class adds what it lacks

real = lambda f: COVER.get({".SF NS": "System Font"}.get(f, f), set())
def reach(m):
    out = set()
    for f in m["en"]: out |= (made[f][1] or set().union(*(real(x) for x in made[f][0]))) if f in made else real(f)
    return out


chars_file = os.path.join(scratch, "beyond.txt")
every = [c for c in range(0x21, 0x110000) if unicodedata.category(chr(c)) not in ("Cn", "Co", "Cs", "Cc")]
answers = {}
for i, m in enumerate(classes):
    rep = next(n for n, c in of_class.items() if c == i)
    lacks = set(every) - reach(m) - real(rep)
    open(chars_file, "w").write("".join("%d\n" % c for c in sorted(lacks - answers.keys()) + sorted(lacks & answers.keys())[::50]))
    odd, before = 0, set(answers)
    for line in run("beyond", chars_file, rep, "0", "0"):
        _, a, b, f = line.split("\t")
        for c in range(int(a, 16), int(b, 16) + 1):
            if c in answers and answers[c] != f: odd += 1
            answers.setdefault(c, f)
    print("beyond", rep, len(lacks), "characters,", odd, "of", len(lacks & before), "/ 50", "with another answer than before")
# Bold, italic and thin fonts of a cascade may lack what the regular ones have.
rep = "Helvetica Neue"
m = classes[of_class[rep]]["en"]
for weight, slant in (("0.4", "0"), ("0", "1"), ("-0.8", "0")):
    open(chars_file, "w").write("".join("%d\n" % c for c in every if c not in answers))
    more = collections.Counter()
    for line in run("beyond", chars_file, rep, weight, slant):
        _, a, b, f = line.split("\t")
        if f in m or f == rep: continue
        for c in range(int(a, 16), int(b, 16) + 1): more[f] += 1; answers.setdefault(c, f)
    print("   ", weight, slant, dict(more))
beyond = []
for c, f in sorted(answers.items()):
    if f in (".LastResort", "LastResort"): continue
    if beyond and beyond[-1][2] == f and all(answers.get(x, f) == f for x in range(beyond[-1][1] + 1, c)): beyond[-1][1] = c
    else: beyond.append([c, c, f])

# ---- styles that CoreText reads differently from the files

POINTS = [(-1, 0), (-.8, 100), (-.6, 200), (-.4, 300), (0, 400), (.23, 500), (.3, 600), (.4, 700), (.56, 800), (.62, 900), (1, 1000)]
styles = {}
for line in run("styles", *ROOTS):
    ps, w, wd, sl = line.split("\t")
    w = float(w)
    if ps not in FILE_STYLE or ps in styles: continue
    (a, b), (c, e) = next((p, q) for p, q in zip(POINTS, POINTS[1:]) if w <= q[0])
    got = (int(b + (e - b) * (w - a) / (c - a) + 1e-3), int(5 + float(wd) * 10), int(float(sl) != 0))
    if got != FILE_STYLE[ps]: styles[ps] = got

# ---- writing

names = []
def number(f):
    if f not in names: names.append(f)
    return names.index(f)


flat, starts = [], []
for m in classes:
    for l in LANGS:
        got = [number(f) for f in m[l]]
        starts.append((len(flat), len(got)))
        flat += got
special = sorted((n, c) for n, c in of_class.items() if c != 0)
sets, fakes = [], []
for v, (members, chars) in made.items():
    at = len(sets)
    if chars:
        run_ = []
        for c in sorted(chars):
            if run_ and run_[-1][1] == c - 1: run_[-1][1] = c
            else: run_.append([c, c])
        sets += [x for r in run_ for x in r]
    fakes.append((number(v), [number(f) for f in members], at, len(sets) - at))
early = []
for line in open(emoji):
    m = re.match(r"([0-9A-F]+)(?:\.\.([0-9A-F]+))?\s*; Emoji_Presentation", line)
    if m:
        a, b = int(m[1], 16), int(m[2] or m[1], 16)
        if early and early[-1] == a - 1: early[-1] = b
        else: early += [a, b]
listed = set(subprocess.run([tool, "families"], check=True, capture_output=True, text=True).stdout.splitlines())
hidden = sorted(f for f in COVER if f and not f.startswith(".") and f not in listed)
past = [x for a, b, f in beyond for x in (a, b, number(f))]
assert len(names) < 256


def rows(v, n=16): return "".join("    " + ", ".join(str(x) for x in v[i:i + n]) + ",\n" for i in range(0, len(v), n))
def table(doc, name, kind, v): return f"/// {doc}\npriv const {name}: [{kind}; {len(v)}] = [\n{rows(v)}]\n"


o = f"""/// Generated by tools/gen_tables.py from the answers of CoreText on macOS {os.popen('sw_vers -productVersion').read().strip()}. Do not edit.
namespace fonts

/// The families the tables below number.
priv const NAMES: str = "{'|'.join(names)}"
priv const LANGS: u64 = {len(LANGS)}
"""
o += table(f"For each class of fonts and each of {', '.join(LANGS)}: where its cascade starts in `CASCADES`, and how long it is.", "CASCADE_AT", "u16", [x for s in starts for x in s])
o += table("Families to try, in order.", "CASCADES", "u8", flat)
o += f"/// Families of another class than 0, with their class.\npriv const SPECIAL: str = \"{'|'.join(f'{n}={c}' for n, c in special)}\"\n"
o += table("Fonts made of others: name, how many members, the members, and where in `SETS` their characters are and how many numbers that is.", "MADE", "u16", [x for a, m, s, n in fakes for x in (a, len(m), *m, s, n)])
o += table("Characters of those that do not have all of their members': first and last of each run.", "SETS", "u32", sets)
o += table("What has the characters that no cascade has: first, last, family.", "BEYOND", "u32", past)
o += table("Characters that are pictures unless asked otherwise: first and last of each run.", "PICTURES", "u32", early)
# CoreText says nothing about its hidden fonts by name; these are twins of others.
for k in range(10):
    for a, b in ((f".HiraKakuInterface-W{k}", f"HiraginoSans-W{k}"), (f".HiraginoSansGBInterface-W{k}", f"HiraginoSansGB-W{k}")):
        if a in FILE_STYLE and b in FILE_STYLE: styles[a] = styles.get(b, FILE_STYLE[b])
# The system font does not go by that: it takes W4 for regular text and W5 for medium, W2 already for thin. And in Korean its
# ExtraBold is for the weight after Heavy. Chrome 159's pictures of every weight say so.
for k, w in enumerate((1, 150, 240, 350, 400, 600)): styles[f".HiraKakuInterface-W{k}"] = (w, 5, 0)
styles[".AppleSDGothicNeoI-Heavy"], styles[".AppleSDGothicNeoI-ExtraBold"] = (800, 5, 0), (900, 5, 0)
marks = "|".join(f"{n}={w}/{d}/{i}" for n, (w, d, i) in sorted(styles.items()))
o += f"/// Fonts whose style the system takes to be another than the file says: PostScript name, weight, width, italic.\npriv const STYLES: str = \"{marks}\"\n"
o += f"/// Families that macOS finds by name but did not list when this was made: they come last in a fallback.\npriv const UNLISTED: str = \"{'|'.join(hidden)}\"\n"
open(out_path, "w").write(o)
print(len(names), "names,", len(classes), "classes,", len(flat), "cascade entries,", len(sets) // 2, "runs in sets,", len(beyond), "runs beyond,", len(hidden), "unlisted,", len(styles), "styles")
for i, m in enumerate(classes): print(i, sum(1 for c in of_class.values() if c == i), m["en"][:3])
