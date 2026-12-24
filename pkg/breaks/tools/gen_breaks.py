#!/usr/bin/env python3
"""The tables of this package, from what Chrome ships and what Unicode publishes.

    python3 -I tools/gen_breaks.py ICUDTL.dat UCD_DIR OUT_DIR

ICUDTL.dat is the ICU data in a Chrome build: its rules for lines (line*.brk, compiled by ICU) and its word lists for
scripts without spaces (*.dict). UCD_DIR holds LineBreak.txt, Scripts.txt, DerivedGeneralCategory.txt,
DerivedBidiClass.txt, BidiBrackets.txt and UnicodeData.txt of https://www.unicode.org/Public/17.0.0/ucd/."""
import struct, sys

DAT, UCD, OUT = sys.argv[1:4]
sys.setrecursionlimit(100000)

# --- ICU's archive: a table of names and places, each file with a header of its own -------------------------------
raw = open(DAT, "rb").read()
base = struct.unpack_from("<H", raw, 0)[0]
count = struct.unpack_from("<I", raw, base)[0]
toc = [struct.unpack_from("<2I", raw, base + 4 + 8 * i) for i in range(count)] + [(0, len(raw) - base)]
files = {}
for (n, a), (_, b) in zip(toc, toc[1:]):
    name = raw[base + n : raw.index(b"\0", base + n)].decode()
    files[name.split("/")[-1]] = raw[base + a : base + b]


def body(name):
    d = files[name]
    return d[struct.unpack_from("<H", d, 0)[0] :]


# --- line rules ---------------------------------------------------------------------------------------------------
def trie(b):
    """ICU's UCPTrie, read whole."""
    _, opt, il, dl, _, _, hs = struct.unpack_from("<I6H", b, 0)
    small, dl, high = (opt >> 6) & 3, dl | (opt & 0xF000) << 4, hs << 9
    ix = struct.unpack_from(f"<{il}H", b, 16)
    da = struct.unpack_from(f"<{dl}" + "HIB"[opt & 7], b, 16 + 2 * il)

    def get(c):
        if c < (0x1000 if small else 0x10000):
            return da[ix[c >> 6] + (c & 63)]
        if c >= high:
            return da[dl - 2]
        a, k = ix[ix[(c >> 14) + (64 if small else 0x3FC)] + ((c >> 9) & 31)], (c >> 4) & 31
        if a & 0x8000:
            a = (a & 0x7FFF) + (k & ~7) + (k >> 3)
            return da[((ix[a] << (2 + 2 * (k & 7))) & 0x30000 | ix[a + 1 + (k & 7)]) + (c & 15)]
        return da[ix[a + k] + (c & 15)]

    return get


RULES = ["line_normal", "line_normal_cj", "line_loose", "line_loose_cj", "line"]
G = []
for name in RULES:
    b = body(name + ".brk")
    h = struct.unpack_from("<I4B10I", b, 0)
    assert h[0] == 0xB1A0 and h[1] == 6
    ft, tr, trl = h[7], h[11], h[12]
    states, row, dic, look, flags = struct.unpack_from("<5I", b, ft)
    assert flags & 6 == 0, "16-bit rows, no start of text"
    rows = [struct.unpack_from(f"<{row // 2}H", b, ft + 20 + i * row) for i in range(states)]
    G.append((rows, dic, look, trie(b[tr : tr + trl])))
assert G[0][0] == G[4][0], "strict is the normal table with other classes"
LOOKS = max(g[2] for g in G)

# One set of classes for all five.
seen, classes = {}, []
for c in range(0x110000):
    classes.append(seen.setdefault(tuple(g[3](c) for g in G), len(seen)))
# Those of the scripts that need a word list go last.
need = lambda k: k[0] >= G[0][1]
assert all(all((v >= g[1]) == need(k) for v, g in zip(k, G)) for k in seen)
order = sorted(seen, key=lambda k: (need(k), seen[k]))
renum = {seen[k]: i for i, k in enumerate(order)}
classes = [renum[x] for x in classes]
FIRST_LISTED = sum(not need(k) for k in order)
STRICT = []
for k in order:
    STRICT.append(next(i for i, j in enumerate(order) if j[0] == k[4]) if k[4] != k[0] else order.index(k))


# --- Unicode ------------------------------------------------------------------------------------------------------
def ucd(name):
    for l in open(f"{UCD}/{name}", encoding="utf-8"):
        f = [x.strip() for x in l.split("#")[0].split(";")]
        if len(f) > 1:
            a, _, b = f[0].partition("..")
            yield int(a, 16), int(b or a, 16), f[1:]


def those(name, want):
    return {c for a, b, f in ucd(name) if want(f[0]) for c in range(a, b + 1)}


SA = those("LineBreak.txt", lambda v: v == "SA")
MARKS = those("DerivedGeneralCategory.txt", lambda v: v in ("Mn", "Mc", "Me"))
CATEGORY = {c: f[0] for a, b, f in ucd("DerivedGeneralCategory.txt") for c in range(a, b + 1)}
LINE = {c: f[0] for a, b, f in ucd("LineBreak.txt") for c in range(a, b + 1)}
# What `word-break: break-all` adds to the rules, measured: every two characters of Latin-1, and three characters of
# every class of UAX 14 before three of every other, each pair in a box without width in Chrome 150, once with
# break-all and once without. Per class of the first character, before which classes break-all always breaks, where the
# rules do not, or not in every text. BA stands for the vertical line, and for all of its class with `line-break: loose`. A plus
# sign is in AL here.
MEASURED = """
AL AI HL NU SA SY: AI AL BA HL HY NU OP PR SA
BA CL CP: AI AL BA HL HY NU PR SA
EX: AI AL BA HL HY NU PO PR SA
PO: AI AL BA HL HY NU PO PR
IS: AI AL BA HL HY NU
HY: NU
PR: PO
"""
ADDS = {a: r.split() for l in MEASURED.split("\n") if l for h, r in [l.split(":")] for a in h.split()}
GROUPS = ["", "CM", "ID", "AL", "BA", "HY", "NU", "OP", "PR", "SA", "SY", "CL", "CP", "EX", "PO", "IS", "AI", "HL"]
GROUP = lambda c: LINE[c] if LINE.get(c) in GROUPS else ""
BEFORE = [sum(1 << GROUPS.index(x) for x in ADDS.get(g, [])) for g in GROUPS]


def extra(c):
    """The group for break-all; plus 32 for a letter or a digit that keep-all keeps with others, 64 for a mark."""
    k = CATEGORY.get(c, "Cn")[0]
    # Chrome looks at halves of surrogate pairs here, which are neither.
    return GROUPS.index(GROUP(c)) | (32 if k in "LN" and LINE.get(c) != "SA" and c < 0x10000 else 0) | (64 if k == "M" and c < 0x10000 else 0)


# A kind is a class with what the two need.
kinds, kind_of = {}, []
for c, k in enumerate(classes):
    kind_of.append(kinds.setdefault((k, extra(c)), len(kinds)))
assert len(kinds) <= 256


def least(g):
    """The states of a table that differ, with the end of the text as the last class."""
    rows = G[g][0]
    cols = [3 + k[g] for k in order] + [3 + 1]
    group = [(r[0], r[1], i == 0) for i, r in enumerate(rows)]
    n = 0
    while True:
        ids = {}
        group = [ids.setdefault((group[i], *(group[r[c]] for c in cols)), len(ids)) for i, r in enumerate(rows)]
        if len(ids) == n:
            break
        n = len(ids)
    # Stop is 0 and start is 1, as in ICU; the others in the order they come.
    new = {group[0]: 0, group[1]: 1}
    for x in group:
        new.setdefault(x, len(new))
    assert len(new) <= 256
    out = [None] * len(new)
    for i, r in enumerate(rows):
        out[new[group[i]]] = (r[0], r[1], [new[group[r[c]]] for c in cols])
    return out


TABLES = [least(g) for g in range(4)]


# --- word lists ---------------------------------------------------------------------------------------------------
def words(name):
    d = body(name)
    ix = struct.unpack_from("<8i", d, 0)
    assert ix[4] == 0 and ix[5] >> 24 == 1, "a trie of bytes with an offset"
    off, b, out = ix[5] & 0x1FFFFF, d[ix[0] :], []

    def value_end(p, lead):
        lead >>= 1
        return p + (0 if lead < 0x51 else 1 if lead < 0x6C else 2 if lead < 0x7E else 3 + (lead & 1))

    def value(p, v):
        if v < 0x51:
            return v - 0x10
        if v < 0x6C:
            return (v - 0x51) << 8 | b[p]
        if v < 0x7E:
            return (v - 0x6C) << 16 | b[p] << 8 | b[p + 1]
        return int.from_bytes(b[p : p + 3 + (v & 1)], "big")

    def jump(p):
        x = b[p]
        n = 0 if x < 0xC0 else 1 if x < 0xF0 else 2 if x < 0xFE else 3 + (x & 1)
        top = x if x < 0xC0 else (x - 0xC0) << 8 if x < 0xF0 else (x - 0xF0) << 16 if x < 0xFE else 0
        q = p + 1 + n
        return q + (top | int.from_bytes(b[p + 1 : q], "big")), q

    def node(p, pre):
        while True:
            n, p = b[p], p + 1
            if n < 0x10:
                if n == 0:
                    n, p = b[p], p + 1
                return branch(p, n + 1, pre)
            if n < 0x20:
                pre, p = pre + b[p : p + n - 15], p + n - 15
            else:
                out.append(pre)
                if n & 1:
                    return
                p = value_end(p, n)

    def branch(p, n, pre):
        while n > 5:
            t, q = jump(p + 1)
            branch(t, n >> 1, pre)
            p, n = q, n - (n >> 1)
        while n > 1:
            lead, q = b[p + 1], value_end(p + 2, b[p + 1])
            if lead & 1:
                out.append(pre + b[p : p + 1])
            else:
                node(q + value(p + 2, lead >> 1), pre + b[p : p + 1])
            p, n = q, n - 1
        node(p + 1, pre + b[p : p + 1])

    node(0, b"")
    return off, out


def graph(ws):
    """The words as bytes. A node is its edges, before them END if a word may end there. An edge is its letter, the
    last one of a node plus LAST, or plus NEXT if the node it goes to comes right after it. Without NEXT follows
    where it goes: 0 for the end of a word that is the start of no other, or a place, in two or three bytes."""
    letters = sorted({x for w in ws for x in w})
    ids, nodes = {}, []

    def make(ws, i):
        ends, by = False, {}
        for w in ws:
            if len(w) == i:
                ends = True
            else:
                by.setdefault(w[i], []).append(w)
        k = (ends, tuple((letters.index(c), make(v, i + 1)) for c, v in by.items()))
        if k not in ids:
            ids[k] = len(nodes)
            nodes.append(k)
        return ids[k]

    root = make(sorted(ws), 0)
    leaf = ids[(True, ())]
    uses = [0] * len(nodes)
    for _, e in nodes:
        for _, t in e:
            uses[t] += 1
    # Nodes are numbered after those they go to, so the later one of two starts the longer chain.
    # Chains: a node, then the one its last edge goes to, as long as that has no place yet.
    placed, chains = set(), []
    for n in [root] + sorted(range(len(nodes)), key=lambda n: (-uses[n], -n)):
        chain = []
        while n != leaf and n not in placed:
            placed.add(n)
            # The edge taken on from here goes last: the one to a node that few others go to.
            ends, e = nodes[n]
            free = [i for i, (_, t) in enumerate(e) if t != leaf and t not in placed]
            if free:
                i = min(free, key=lambda i: uses[e[i][1]])
                nodes[n] = (ends, e[:i] + e[i + 1 :] + (e[i],))
            chain.append((n, bool(free)))
            n = nodes[n][1][-1][1]
        if chain:
            chains.append(chain)
    seq = [x for c in chains for x in c]
    L = len(letters)
    assert 3 * L <= 255
    size = lambda at: 2 if at < 127 << 8 else 3
    place = [0] * len(nodes)
    while True:
        out, was = bytearray(), list(place)
        for n, on in seq:
            place[n] = len(out)
            ends, e = nodes[n]
            if ends:
                out.append(255)
            for i, (c, t) in enumerate(e):
                last = i == len(e) - 1
                out.append(c + (2 * L if last and on else L if last else 0))
                if last and on:
                    continue
                at = was[t]
                if t == leaf:
                    out.append(0)
                elif size(at) == 2:
                    out += bytes([1 + (at >> 8), at & 255])
                else:
                    out += bytes([128 | at >> 16, at >> 8 & 255, at & 255])
        if place == was:
            return letters, bytes(out)


def reads(letters, b, w):
    """What the runtime does: whether the graph has the word."""
    L, p = len(letters), 0
    for i, c in enumerate(w):
        k = letters.index(c)
        if b[p] == 255:
            p += 1
        while True:
            x, p = b[p], p + 1
            if x >= 2 * L:
                if x - 2 * L != k:
                    return False
                break
            t = b[p]
            to = 0 if t == 0 else (t - 1) << 8 | b[p + 1] if t < 128 else (t & 127) << 16 | b[p + 1] << 8 | b[p + 2]
            p += 1 if t == 0 else 2 if t < 128 else 3
            if x % L == k:
                if t == 0:
                    return i == len(w) - 1
                p = to
                break
            if x >= L:
                return False
    return b[p] == 255


SCRIPTS = [
    # name, file, script, letters a word begins with, letters no word ends with
    ("THAI", "thaidict.dict", "Thai", [(0xE01, 0xE2E), (0xE40, 0xE44)], [(0xE31, 0xE31), (0xE40, 0xE44)]),
    ("LAO", "laodict.dict", "Lao", [(0xE81, 0xEAE), (0xEDC, 0xEDD), (0xEC0, 0xEC4)], [(0xEC0, 0xEC4)]),
    ("KHMER", "khmerdict.dict", "Khmer", [(0x1780, 0x17B3)], [(0x17D2, 0x17D2)]),
    ("BURMESE", "burmesedict.dict", "Myanmar", [(0x1000, 0x102A)], []),
]
BIDI = "L R AL EN ES ET AN CS NSM BN B S WS ON LRE LRO RLE RLO PDF LRI RLI FSI PDI".split()
LONG = dict(
    zip(
        "Left_To_Right Right_To_Left Arabic_Letter European_Number European_Separator European_Terminator Arabic_Number "
        "Common_Separator Nonspacing_Mark Boundary_Neutral Paragraph_Separator Segment_Separator White_Space Other_Neutral "
        "Left_To_Right_Embedding Left_To_Right_Override Right_To_Left_Embedding Right_To_Left_Override "
        "Pop_Directional_Format Left_To_Right_Isolate Right_To_Left_Isolate First_Strong_Isolate Pop_Directional_Isolate".split(),
        BIDI,
    )
)
bidi = [0] * 0x110000
# What has no character yet, then what has.
for l in open(f"{UCD}/DerivedBidiClass.txt", encoding="utf-8"):
    if l.startswith("# @missing: "):
        r, v = [x.strip() for x in l[12:].split(";")]
        a, b = [int(x, 16) for x in r.split("..")]
        for c in range(a, b + 1):
            bidi[c] = BIDI.index(LONG.get(v, v))
for a, b, f in ucd("DerivedBidiClass.txt"):
    for c in range(a, b + 1):
        bidi[c] = BIDI.index(f[0])
same = {}
for l in open(f"{UCD}/UnicodeData.txt", encoding="utf-8"):
    f = l.split(";")
    if f[5] and "<" not in f[5] and " " not in f[5]:
        same[int(f[0], 16)] = int(f[5], 16)
brackets = []
for a, _, f in ucd("BidiBrackets.txt"):
    brackets.append((a, same.get(int(f[0], 16), int(f[0], 16)) if f[1] == "o" else same.get(a, a), f[1] == "o"))
brackets.sort()


# --- writing ------------------------------------------------------------------------------------------------------
def three(values):
    """Values of all characters in three levels, the cheapest way to cut them."""
    best = None
    for low in (3, 4, 5, 6):
        blocks, mid = {}, []
        for i in range(0, len(values), 1 << low):
            mid.append(blocks.setdefault(tuple(values[i : i + (1 << low)]), len(blocks)))
        for up in (4, 5, 6, 7):
            chunks, top = {}, []
            for i in range(0, len(mid), 1 << up):
                m = tuple(mid[i : i + (1 << up)])
                top.append(chunks.setdefault(m + (0,) * ((1 << up) - len(m)), len(chunks)))
            wide = 2 if len(blocks) > 256 else 1
            cost = len(top) + wide * len(chunks) * (1 << up) + len(blocks) * (1 << low)
            if len(chunks) <= 256 and (best is None or cost < best[0]):
                best = (cost, low, up, top, [x for m in chunks for x in m], [x for b in blocks for x in b], wide)
    return best


def array(name, kind, values, show=str):
    lines, line = [], "   "
    for v in values:
        s = " " + show(v) + ","
        if len(line) + len(s) > 150:
            lines.append(line)
            line = "   "
        line += s
    lines.append(line[:-1])
    return f"priv const {name}: [{kind}; {len(values)}] = [\n" + "\n".join(lines) + "\n]\n"


def packed(name, data):
    data += bytes(-len(data) % 8)
    return array(name, "u64", struct.unpack(f"<{len(data) // 8}Q", data), lambda v: f"0x{v:x}")


def write(name, what, text):
    head = f"/// {what} Generated by tools/gen_breaks.py. Do not edit.\nnamespace breaks\n\n"
    open(f"{OUT}/{name}", "w", encoding="utf-8").write(head + text)


def levels(name, values):
    cost, low, up, top, mid, leaves, wide = three(values)
    print(name, cost, "bytes")
    return (
        f"priv const {name}_LOW: u32 = {low}\npriv const {name}_UP: u32 = {up}\n"
        + array(name + "_TOP", "u8", top)
        + array(name + "_MID", "u8" if wide == 1 else "u16", mid)
        + array(name + "_LEAF", "u8", leaves)
    )


t = f"/// Classes of characters, and one more for the end of the text.\npriv const COLUMNS: u32 = {len(order) + 1}\n"
t += f"/// From here on classes are of scripts that need a word list.\npriv const FIRST_LISTED: u8 = {FIRST_LISTED}\n"
t += f"/// Places a rule can look back to.\npriv const LOOKS: u64 = {LOOKS}\n"
t += levels("KIND", kind_of)
t += "/// The class of a kind; and its group for `word-break`, plus 32 for a letter or a digit, 64 for a mark.\n"
t += array("CLASS", "u8", [k for k, _ in kinds]) + array("EXTRA", "u8", [e for _, e in kinds])
t += "/// Before which groups `break-all` breaks after a group, a bit for each.\n" + array("BREAK_ALL", "u32", BEFORE)
t += "".join(f"priv const G_{g}: u8 = {i}\n" for i, g in enumerate(GROUPS) if g in ("CM", "ID", "AL", "BA", "NU", "SA"))
print(len(kinds), "kinds of", len(order), "classes")
t += "/// The class of the normal rules that a class has with the strict ones.\n" + array("STRICT", "u8", STRICT)
for name, tab in zip(("NORMAL", "NORMAL_CJ", "LOOSE", "LOOSE_CJ"), TABLES):
    t += "/// The next state for every state and class; then what a state accepts and remembers.\n"
    t += array(name, "u8", [x for r in tab for x in r[2]])
    t += array(name + "_ACCEPT", "u8", [r[0] for r in tab]) + array(name + "_LOOK", "u8", [r[1] for r in tab])
    print(name, len(tab), "states", len(tab) * (len(order) + 3), "bytes")
write("line_data.blood", "Chrome's rules for where lines break, compiled by ICU 78.", t)

t = "/// What a letter of a script without spaces can be: 1 of such a script, 2 a mark, 4 begins a word, 8 ends one.\n"
total = 0
BLOCKS = [("SOUTH", 0xE00, 0xF00), ("CAMBODIA", 0x1780, 0x1800), ("MYANMAR", 0x1000, 0x10A0), ("MYANMAR_MORE", 0xA9E0, 0xAA80)]
flags = {}
for name, file, script, begin, never in SCRIPTS:
    chars = those("Scripts.txt", lambda v: v == script) & SA
    is_in = lambda c, r: any(a <= c <= b for a, b in r)
    for c in chars | {c for a, b in begin for c in range(a, b + 1)}:
        flags[c] = (1 if c in chars else 0) | (2 if c in chars & MARKS else 0) | (4 if is_in(c, begin) else 0)
        flags[c] |= 8 if c in chars and not is_in(c, never) else 0
assert all(any(a <= c < b for _, a, b in BLOCKS) for c in flags)
for name, a, b in BLOCKS:
    t += array(name, "u8", [flags.get(c, 0) for c in range(a, b)])
parts = []
for name, file, script, begin, never in SCRIPTS:
    off, ws = words(file)
    keep = [w for w in ws if all(flags.get(off + x, 0) & 1 for x in w)]
    letters, b = graph(keep)
    have = set(keep)
    assert all(reads(letters, b, w) for w in keep)
    assert not any(reads(letters, b, w[:-1]) for w in keep if w[:-1] not in have and len(w) > 1)
    print(name, len(ws), "words,", len(ws) - len(keep), "with other characters,", len(b), "bytes for", len(body(file)))
    total += len(b)
    where = [0] * (letters[-1] + 1)
    for i, x in enumerate(letters):
        where[x] = i + 1
    t += f"priv const {name}_FROM: u32 = {off}\npriv const {name}_COUNT: u32 = {len(letters)}\n" + array(name + "_LETTERS", "u8", where)
    parts.append((name, b))
print("word lists", total, "bytes")
for name, b in parts:
    t += packed(name + "_WORDS", b)
write("word_data.blood", "Chrome's word lists for Thai, Lao, Khmer and Burmese.", t)

t = "".join(f"priv const {n}: u8 = {i}\n" for i, n in enumerate(BIDI))
t += levels("BIDI", bidi)
t += "/// Brackets, and what the opening and the closing one of a pair have in common, plus 1 << 31 for an opening one.\n"
t += array("BRACKETS", "u32", [a for a, _, _ in brackets]) + array("BRACKET_PAIRS", "u32", [p | (o << 31) for _, p, o in brackets])
write("bidi_data.blood", "Directions of characters, from Unicode 17.", t)
