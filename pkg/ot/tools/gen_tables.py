#!/usr/bin/env python3
"""Writes tables.blood from the tables in HarfBuzz's sources.

    python3 -I tools/gen_tables.py HARFBUZZ/src > tables.blood

HarfBuzz packs its Unicode data and wrote it from the Unicode Character Database; this reads the
packed form, spreads it out and packs all properties of a character into one record.
"""
import re
import sys

SRC = sys.argv[1]
out = []


def text(name):
    return open(f"{SRC}/{name}", encoding="utf-8").read()


def nocomment(s):
    return re.sub(r"/\*.*?\*/|//[^\n]*", "", s, flags=re.S)


def num(s):
    return int(s.rstrip("uUlL"), 0)


def tag(s):
    m = re.match(r"HB_TAG\s*\('(.)',\s*'(.)',\s*'(.)',\s*'(.)'\)", s.strip())
    return int.from_bytes("".join(m.groups()).encode(), "big")


def emit(name, ty, xs):
    xs = [int(x) for x in xs]
    out.append(f"priv const {name}: [{ty}; {len(xs)}] = [")
    row = "    "
    for x in xs:
        cell = f"{x}, "
        if len(row) + len(cell) > 160:
            out.append(row.rstrip())
            row = "    "
        row += cell
    out.append(row.rstrip().rstrip(","))
    out.append("]")


# ---- the C tables and the functions that read them

class CTables:
    """Arrays and one-line lookup functions of a generated header, as Python."""

    def __init__(self, src, defines=None, names=None):
        self.names = names or {}
        self.env = {}
        src = nocomment(src)
        for m in re.finditer(r"static const (\w+) (\w+)\[\d*\]\s*=\s*\{(.*?)\};", src, re.S):
            if m[2] in self.env:
                continue
            body = m[3]
            if defines:
                vals = [defines(x.strip()) for x in re.findall(r"_\([^)]*\)|[^,\s][^,]*", body)]
            else:
                vals = [num(x) for x in re.findall(r"-?\b(?:0x[0-9A-Fa-f]+|\d+)", body)]
            self.env[m[2]] = vals
        for m in re.finditer(r"static inline \w+ (\w+) \(unsigned u\)\s*\{\s*return (.*?);\s*\}", src, re.S):
            if m[1] in self.env:
                continue
            self.env[m[1]] = self.fn(m[2])

    def fn(self, e):
        m = re.match(r"u<(\d+)u \? (.*) : (\w+)$", e, re.S)
        lim, body, dflt = int(m[1]), m[2], int(m[3]) if m[3].isdigit() else self.names[m[3]]
        body = re.sub(r"\((?:u?int\d+_t|hb_\w+_t)\)", "", body)
        body = re.sub(r"\b(\d+)(?:ULL|u)\b", r"\1", body)
        body = re.sub(r"\w+_b(\d)\((\w+)(?:\+(\d+))?,", lambda m: f"_b{m[1]}({m[2]},{m[3] or 0},", body)
        env = self.env

        def b4(a, o, i): return (a[o + (i >> 1)] >> ((i & 1) << 2)) & 15
        def b2(a, o, i): return (a[o + (i >> 2)] >> ((i & 3) << 1)) & 3
        def b1(a, o, i): return (a[o + (i >> 3)] >> (i & 7)) & 1
        env.update(_b4=b4, _b2=b2, _b1=b1)
        code = compile(body, "expr", "eval")
        return lambda u: eval(code, env, {"u": u}) if u < lim else dflt

    def __getitem__(self, k):
        return self.env[k]


common = nocomment(text("hb-script-list.h"))
SCRIPT = {m[1]: tag(m[2]) for m in re.finditer(r"(HB_SCRIPT_\w+)\s*=\s*(HB_TAG\s*\([^)]*\))", common)}

ucd_src = text("hb-ucd-table.hh")
sc_map = [SCRIPT[x] for x in re.findall(r"HB_SCRIPT_\w+", re.search(r"_hb_ucd_sc_map\[\d+\]=\s*\{(.*?)\}", ucd_src, re.S)[1])]


def encode(m):
    x, y, z = (int(v, 16) for v in m[2].split(","))
    return str((x & 0x7FF) << 21 | (y & 0x7F) << 14 | z & 0x3FFF if m[1] else x << 42 | y << 21 | z)


ucd_src = re.sub(r"HB_CODEPOINT_ENCODE3(_11_7_14)? *\(([^)]*)\)", encode, ucd_src)
ucd = CTables(ucd_src.replace("static const hb_script_t", "static HB"))
emoji = CTables(text("hb-unicode-emoji-table.hh"))
joining = CTables(text("hb-ot-shaper-arabic-table.hh"))
pua = CTables(text("hb-ot-shaper-arabic-pua.hh"))

# modified combining classes
uc = nocomment(text("hb-unicode.cc")) + nocomment(text("hb-unicode.hh"))
mcc_def = {m[1]: int(m[2]) for m in re.finditer(r"#define (HB_MODIFIED_COMBINING_CLASS_CCC\d+) (\d+)", uc)}
mcc_body = re.search(r"_hb_modified_combining_class\[256\]\s*=\s*\{(.*?)\};", uc, re.S)[1]
ccc_name = {m[1]: int(m[2]) for m in re.finditer(r"(HB_UNICODE_COMBINING_CLASS_\w+)\s*=\s*(\d+)", nocomment(text("hb-unicode.h")))}
mcc = []
for x in re.findall(r"\w+", mcc_body):
    mcc.append(mcc_def.get(x, ccc_name.get(x, None)) if not x.isdigit() else int(x))
assert len(mcc) == 256 and None not in mcc


def modified(u):
    if u in (0x1A60, 0x0FC6):
        return 254
    if u == 0x0F39:
        return 127
    return mcc[ucd["_hb_ucd_ccc"](u)]


def ignorable(u):
    r = [(0xAD, 0xAD), (0x34F, 0x34F), (0x61C, 0x61C), (0x17B4, 0x17B5), (0x180B, 0x180F), (0x200B, 0x200F), (0x202A, 0x202E),
         (0x2060, 0x206F), (0xFE00, 0xFE0F), (0xFEFF, 0xFEFF), (0xFFF0, 0xFFF8), (0x1D173, 0x1D17A), (0xE0000, 0xE0FFF)]
    return any(a <= u <= b for a, b in r)


# syllable categories
def exports(name):
    return {m[1]: int(m[2]) for m in re.finditer(r"#define %s_syllable_machine_ex_(\w+) (\d+)u?" % name, text(f"hb-ot-shaper-{name}-machine.hh"))}


EX = {k: exports(k) for k in ("indic", "khmer", "myanmar", "use")}
it = text("hb-ot-shaper-indic-table.cc")
OT = {}
for m in re.finditer(r"#define (OT_\w+) ([IKM])_Cat\((\w+)\)", it):
    OT[m[1]] = EX[{"I": "indic", "K": "khmer", "M": "myanmar"}[m[2]]][m[3]]
ALIAS = {m[1]: OT[m[2]] for m in re.finditer(r"#define _OT_(\w+)\s+(OT_\w+)", it)}
pos_src = nocomment(text("hb-ot-shaper-indic.hh"))
POS = {}
n = 0
for x in re.findall(r"POS_\w+(?:\s*=\s*\d+)?", re.search(r"enum ot_position_t \{(.*?)\}", pos_src, re.S)[1]):
    m = re.match(r"(POS_\w+)(?:\s*=\s*(\d+))?", x)
    if m[2]:
        n = int(m[2])
    POS[m[1]] = n
    n += 1
PALIAS = {m[1]: POS[m[2]] for m in re.finditer(r"#define _POS_(\w+)\s+(POS_\w+)", it)}


def indic_value(x):
    m = re.match(r"_\((\w+),\s*(\w+)\)", x)
    return ALIAS[m[1]] | PALIAS[m[2]] << 8 if m else num(x)


indic_src = nocomment(it)
values = [indic_value(x) for x in re.findall(r"_\([^)]*\)", re.search(r"_hb_indic_values\[\d+\]=\s*\{(.*?)\};", indic_src, re.S)[1])]
indic = CTables(re.sub(r"static const uint16_t _hb_indic_values.*?\};", "", indic_src, flags=re.S))
use_src = nocomment(text("hb-ot-shaper-use-table.hh"))
use_names = {m[1]: EX["use"][m[2]] for m in re.finditer(r"#define (\w+)\s+USE\((\w+)\)", use_src)}
use_src = use_src.split("#else")[0]
use_src = re.sub(r"(static const uint8_t hb_use_u8\[\d+\]=\s*\{)(.*?)(\};)",
                 lambda m: m[1] + re.sub(r"\b[A-Za-z]\w*\b", lambda w: str(use_names[w[0]]), m[2]) + m[3], use_src, flags=re.S)
use = CTables(use_src, names=use_names)

# ---- one record for each kind of character
recs, rec_index, ids = [], {}, []
bmg_vals, bmg_index = [0], {0: 0}
decomposes = {}
dm1p0, dm1p2 = ucd["_hb_ucd_dm1_p0_map"], ucd["_hb_ucd_dm1_p2_map"]
u32, u64 = ucd["_hb_ucd_dm2_u32_map"], ucd["_hb_ucd_dm2_u64_map"]
LIMIT = 0xE1000
for u in range(LIMIT):
    d = ucd["_hb_ucd_dm"](u)
    if d:
        i = d - 1
        if i < len(dm1p0):
            decomposes[u] = (dm1p0[i], 0)
        elif i < len(dm1p0) + len(dm1p2):
            decomposes[u] = (0x20000 | dm1p2[i - len(dm1p0)], 0)
        else:
            i -= len(dm1p0) + len(dm1p2)
            if i < len(u32):
                v = u32[i]
                decomposes[u] = (v >> 21, ((v >> 14) & 0x7F) | 0x300)
            else:
                v = u64[i - len(u32)]
                decomposes[u] = (v >> 42, (v >> 21) & 0x1FFFFF)
    g = ucd["_hb_ucd_bmg"](u)
    if g not in bmg_index:
        bmg_index[g] = len(bmg_vals)
        bmg_vals.append(g)
    flags = (1 if emoji["_hb_emoji_is_Extended_Pictographic"](u) else 0) | (2 if ignorable(u) else 0) | (4 if d else 0)
    iv = values[indic["_hb_indic_get_categories_index"](u)]
    rec = (ucd["_hb_ucd_gc"](u), modified(u), ucd["_hb_ucd_sc"](u), flags, bmg_index[g],
           joining["_hb_arabic_joining_joining_type"](u), iv & 255, iv >> 8, use["hb_use_get_category"](u))
    if rec not in rec_index:
        rec_index[rec] = len(recs)
        recs.append(rec)
    ids.append(rec_index[rec])


def blocks(xs, size):
    seen, table, index = {}, [], []
    for i in range(0, len(xs), size):
        b = tuple(xs[i:i + size])
        b += (b[-1],) * (size - len(b))
        if b not in seen:
            seen[b] = len(table) // size
            table.extend(b)
        index.append(seen[b])
    return index, table


mid, leaf = blocks(ids, 32)
top, mid = blocks(mid, 64)
assert max(top) < 256 and len(recs) < 65536
out.append("/// Generated by tools/gen_tables.py from the sources of HarfBuzz 14.5.1. Do not edit.")
out.append("namespace ot\n")
out.append("/// Characters from here on are all private use, not assigned or not characters.")
out.append(f"priv const UCD_LIMIT: u32 = {LIMIT}")
emit("UCD_TOP", "u8", top)
emit("UCD_MID", "u16", mid)
emit("UCD_LEAF", "u16", leaf)
out.append("/// Category, combining class, script, flags, mirror, joining type, Indic category and position, USE category.")
emit("UCD_RECORDS", "u8", [x for r in recs for x in r])
emit("SCRIPT_TAGS", "u32", sc_map)
direction = nocomment(text("hb-common.cc"))
direction = direction[direction.index("hb_script_get_horizontal_direction (hb_script_t script)"):]
rtl, rest = direction.split("return HB_DIRECTION_RTL;", 1)
either = rest.split("return HB_DIRECTION_INVALID;", 1)[0]
emit("RTL_SCRIPTS", "u32", [SCRIPT[x] for x in re.findall(r"case (HB_SCRIPT_\w+)", rtl)])
emit("EITHER_WAY_SCRIPTS", "u32", [SCRIPT[x] for x in re.findall(r"case (HB_SCRIPT_\w+)", either)])
cat = nocomment(text("hb-ot-shaper.hh"))
cat = cat[cat.index("return &_hb_ot_shaper_myanmar_zawgyi;"):cat.index("return &_hb_ot_shaper_use;", cat.index("return &_hb_ot_shaper_myanmar_zawgyi;"))]
emit("USE_SCRIPTS", "u32", [SCRIPT[x] for x in re.findall(r"case (HB_SCRIPT_\w+)", cat)])
emit("GDEF_BLOCKED", "u32", [int(x) for m in re.finditer(r"HB_CODEPOINT_ENCODE3 \((\d+), (\d+), (\d+)\)", text("hb-ot-layout.cc")) for x in m.groups()])
emit("MIRRORS", "i32", bmg_vals)
keys = sorted(decomposes)
emit("DECOMPOSE", "u32", [x for k in keys for x in (k, *decomposes[k])])
pairs = [(((v >> 21) << 21) | ((v >> 14) & 0x7F) | 0x300, v & 0x3FFF) for v in u32]
pairs += [(v >> 21, v & 0x1FFFFF) for v in u64]
pairs = sorted(p for p in pairs if p[1])
emit("COMPOSE_PAIRS", "u64", [p[0] for p in pairs])
emit("COMPOSE_TO", "u32", [p[1] for p in pairs])

# ---- Arabic
ar = nocomment(text("hb-ot-shaper-arabic-table.hh"))
emit("ARABIC_FORMS", "u16", [num(x) for x in re.findall(r"0x\w+u", re.search(r"shaping_table\[\]\[4\] =\s*\{(.*?)\};", ar, re.S)[1])])


def ligatures(name):
    body = re.search(r"\} %s\[\] =\s*\{(.*?)\n\};" % name, ar, re.S)[1]
    res = []
    for m in re.finditer(r"\{\s*(0x\w+)u,\s*\{(.*?)\}\s*\},", body, re.S):
        for l in re.finditer(r"\{\s*\{([^}]*)\},\s*(0x\w+)u?\s*\}", m[2] + "}"):
            res.append([num(m[1])] + [num(x) for x in re.findall(r"0x\w+", l[1])] + [num(l[2])])
    return [x for r in res for x in r]


out.append("/// First, second, ligature.")
emit("ARABIC_LIGATURES", "u16", ligatures("ligature_table"))
emit("ARABIC_MARK_LIGATURES", "u16", ligatures("ligature_mark_table"))
emit("ARABIC_LIGATURES_3", "u16", ligatures("ligature_3_table"))
for nm, fn in (("ARABIC_SIMP", "_hb_arabic_pua_simp_map"), ("ARABIC_TRAD", "_hb_arabic_pua_trad_map")):
    emit(nm, "u16", [x for u in range(65536) if pua[fn](u) for x in (u, pua[fn](u))])
mac = re.search(r"mapping\[\] =\s*\{(.*?)\};", nocomment(text("hb-ot-cmap-table.hh")), re.S)[1]
emit("MAC_ROMAN", "u16", [num(x) for x in re.findall(r"0x\w+", mac)])

# ---- syllable machines
for k, short in (("indic", "IC"), ("khmer", "KC"), ("myanmar", "MC"), ("use", "UC")):
    for name, v in sorted(EX[k].items(), key=lambda x: x[1]):
        out.append(f"priv const {short}_{name.upper()}: u8 = {v}")
for name, v in POS.items():
    out.append(f"priv const {name}: u8 = {v}")
for k in ("indic", "khmer", "myanmar", "use"):
    raw = re.sub(r"#line[^\n]*", "", text(f"hb-ot-shaper-{k}-machine.hh"))
    kinds = [x.strip() for x in re.search(r"enum %s_syllable_type_t \{(.*?)\}" % k, nocomment(raw), re.S)[1].split(",") if x.strip()]
    for i, x in enumerate(kinds):
        out.append(f"priv const {k.upper()}_{x[len(k) + 1:].upper()}: u8 = {i}")
    arr = {m[1]: [int(x) for x in re.findall(r"-?\d+", m[2])] for m in
           re.finditer(r"_%s_syllable_machine_(\w+)\[\] = \{(.*?)\};" % k, raw, re.S)}
    body = raw[raw.index("switch ( _%s_syllable_machine_trans_actions[_trans] )" % k):raw.index("_again:")]
    nested = re.search(r"switch\( act \) \{(.*?)\n\t\}\n\t\}", body, re.S)
    acts = {}
    if nested:
        for m in re.finditer(r"case (\d+):\s*\{(.*?)\}\s*break;", nested[1], re.S):
            f = re.search(r"found_syllable \((\w+)\)", m[2])
            acts[int(m[1])] = kinds.index(f[1])
        flat = body.replace(nested[0], "NESTED")
    else:
        flat = body
    ops = [0] * 64
    for m in re.finditer(r"case (\d+):(.*?)break;", flat, re.S):
        s = m[2]
        f = re.search(r"found_syllable \((\w+)\)", s)
        a = re.search(r"\{act = (\d+);\}", s)
        kind = kinds.index(f[1]) if f else 0
        if "NESTED" in s:
            op = 5
        elif a:
            op, kind = 6, acts[int(a[1])]
        elif "((te))-1" in s:
            op = 4
        elif "p--" in s:
            op = 3
        elif f:
            op = 2
        else:
            op = 1
        ops[int(m[1])] = op << 4 | kind
    K = k.upper()
    out.append(f"/// What a transition does: how it moves, then the kind of syllable.")
    emit(f"{K}_OPS", "u8", [ops[a] for a in arr["trans_actions"]])
    emit(f"{K}_KEYS", "u8", arr["trans_keys"])
    emit(f"{K}_SPANS", "u8", arr["key_spans"])
    emit(f"{K}_OFFSETS", "u16", arr["index_offsets"])
    emit(f"{K}_INDICES", "u8", arr["indicies"])
    emit(f"{K}_TARGETS", "u8", arr["trans_targs"])
    emit(f"{K}_EOF", "u16", arr["eof_trans"])
    out.append(f"priv const {K}_START: u8 = " + re.search(r"_machine_start = (\d+)", raw)[1])

# ---- vowels that must not follow one another: script, first, second, third or 0
vc = nocomment(text("hb-ot-shaper-vowel-constraints.cc"))
rows = []
for m in re.finditer(r"((?:case HB_SCRIPT_\w+:\s*)+)for \(buffer->idx = 0;(.*?)\n      \}\n      break;", vc, re.S):
    scripts = [SCRIPT[s] for s in re.findall(r"HB_SCRIPT_\w+", m[1])]
    for c in re.finditer(r"\n\t  ((?:case 0x\w+:\s*)+)(.*?)\n\t    break;", m[2], re.S):
        firsts = [num(x) for x in re.findall(r"0x\w+", c[1])]
        b = c[2]
        if "cur (2)" in b:
            seconds = [tuple(num(x) for x in re.findall(r"0x\w+", b))]
            assert len(seconds[0]) == 2
        else:
            seconds = [(num(x), 0) for x in re.findall(r"0x\w+", b)]
        rows += [(s, f, a, z) for s in scripts for f in firsts for a, z in seconds]
emit("VOWEL_CONSTRAINTS", "u32", [x for r in sorted(rows) for x in r])

# ---- Apple's feature types: tag, type, setting for on, setting for off
ah = nocomment(text("hb-aat-layout.h"))
AAT = {m[1]: int(m[2]) for m in re.finditer(r"HB_AAT_LAYOUT_FEATURE_(\w+)\s*=\s*(\d+)", ah)}


def aat_value(x):
    x = x.strip()
    m = re.match(r"\(\w+\)\s*(\d+)$", x)
    return int(m[1]) if m else AAT[x.replace("HB_AAT_LAYOUT_FEATURE_", "")]


am = re.search(r"feature_mappings\[\] =\s*\{(.*?)\n\};", nocomment(text("hb-aat-layout.cc")), re.S)[1]
emit("AAT_FEATURES", "u32", [v for m in re.finditer(r"\{(HB_TAG \([^)]*\)),([^}]*)\}", am) for v in [tag(m[1])] + [aat_value(x) for x in m[2].split(",")]])

# ---- language tags
tt = nocomment(text("hb-ot-tag-table.hh"))
TAG = r"HB_TAG\([^)]*\)"


def table(name):
    return re.search(r"%s\[\] = \{(.*?)\n\};" % name, tt, re.S)[1]


def tags_in(s):
    return [tag(x) if x != "HB_TAG_NONE" else 0 for x in re.findall(TAG + "|HB_TAG_NONE", s)]


emit("LANG_2", "u32", tags_in(table("ot_languages2")))
emit("LANG_3", "u32", tags_in(table("ot_languages3")))
emit("LANG_3_BLOCKED", "u32", tags_in(table("ot_languages3_blocked")))
emit("LANG_3_MULTI_VALUES", "u32", tags_in(table("ot_languages3_multi_values")))
emit("LANG_3_MULTI", "u32", [x for m in re.finditer(r"\{(%s),\s*(\d+),\s*(\d+)\}" % TAG, table("ot_languages3_multi")) for x in (tag(m[1]), int(m[2]), int(m[3]))])
fn = tt[tt.index("hb_ot_tags_from_complex_language"):tt.index("hb_ot_ambiguous_tag_to_language")]
head, tail_ = fn.split("out:")
rows = []
for m in re.finditer(r'if \(subtag_matches \(p, limit, "([^"]*)", \d+\)\)\s*\{(.*?)return true;', head, re.S):
    rows.append(("0", "", m[1], tags_in(m[2])))
for c in re.finditer(r"case '(.)':(.*?)\n    break;", tail_, re.S):
    for m in re.finditer(r"if \((.*?)\)\s*\{(.*?)return true;", c[2], re.S):
        cond = m[1]
        t = tags_in(m[2])
        a = re.search(r'lang_matches \(&lang_str\[1\], limit, "([^"]*)"', cond)
        b = re.search(r'strcmp \(&lang_str\[1\], "([^"]*)"', cond)
        n_ = re.search(r'strncmp \(&lang_str\[1\], "([^"]*)"', cond)
        s = re.search(r'subtag_matches \(lang_str, limit, "([^"]*)"', cond)
        if a:
            assert not s
            rows.append(("1", c[1] + a[1], "", t))
        elif b:
            rows.append(("2", c[1] + b[1], "", t))
        else:
            rows.append(("3", c[1] + n_[1], s[1], t))
out.append("struct LangRule { how: u8, spec: str, subtag: str, first: u32, second: u32, third: u32 }")
out.append("/// 0: has the subtag; 1: is `spec` or starts with it and a dash; 2: is `spec`; 3: starts with `spec` and has the subtag.")
out.append(f"priv const LANG_RULES: [LangRule; {len(rows)}] = [")
for how, spec, sub, t in rows:
    assert len(t) <= 3, t
    t = t + [0] * (3 - len(t))
    out.append(f'    LangRule {{ how: {how}, spec: "{spec}", subtag: "{sub}", first: {t[0]}, second: {t[1]}, third: {t[2]} }},')
out.append("]")
print("\n".join(out))
print(f"{len(recs)} records, {len(top)} {len(mid)*2} {len(leaf)*2} bytes; {len(rows)} language rules", file=sys.stderr)
