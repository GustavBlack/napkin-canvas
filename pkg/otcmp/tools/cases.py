"""Makes up cases for every font, has HarfBuzz and `ot` answer them, and lists what differs.

    python3 -I tools/cases.py OTCMP HB OUTDIR SEED CASES [REGEX]
"""
import collections, os, random, re, struct, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

otcmp, hb, out, seed, count = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5])
pat = sys.argv[6] if len(sys.argv) > 6 else ""
FEATURES = """liga kern calt clig dlig hlig smcp c2sc onum lnum tnum pnum frac sups subs zero ss01 ss02 ss03 ss10 cv01 cv02 salt aalt swsh titl case ordn vert vrt2 vkna vpal valt
 halt palt pkna hwid fwid trad smpl jp78 jp90 ruby init medi fina isol rlig mset mark mkmk locl ccmp rclt rvrn nukt akhn rphf pref blwf half pstf vatu cjct pres abvs blws psts haln abvm blwm
 dist curs cswh ltra ltrm rtla rtlm rand stch ljmo vjmo tjmo opbd unic numr dnom""".split()
LANGS = ["", "", "", "en", "tr", "ro", "nl", "sr", "ur", "ar", "fa", "zh-Hant", "zh-HK", "ja", "ko", "mr", "ne", "vi", "x-hbotTRK", "hi", "bn", "th", "de", "dv", "syr", "km", "en-fonipa", "el-polyton"]
OTHER = [0x200C, 0x200D, 0x20, 0x34F, 0x25CC, 0xAD, 0x200B, 0x2060, 0xFE0E, 0xFE0F, 0x300, 0x301, 0x323, 0x2044, 0x31, 0x32, 0x640, 0x2003, 0xA0, 0x1F3FB, 0x200E, 0xE0100, 0x10FFFF, 0x3099]


def fonts():
    for r in ["/System/Library/Fonts", "/Library/Fonts", os.path.expanduser("~/Library/Fonts"), "examples/tideline/fonts"]:
        for d, _, fs in os.walk(r):
            for f in sorted(fs):
                p = os.path.join(d, f)
                if not f.lower().endswith((".ttf", ".otf", ".ttc", ".otc")) or (pat and not re.search(pat, p)):
                    continue
                h = open(p, "rb").read(12)
                for i in range(struct.unpack(">I", h[8:12])[0] if h[:4] == b"ttcf" else 1):
                    yield p, i


def make(path, index):
    r = random.Random(f"{seed}{os.path.basename(path)}{index}")
    about = subprocess.run([otcmp, "about", path, str(index)], capture_output=True, text=True).stdout.split("\n")
    if len(about) < 2 or not about[1]:
        return None
    axes = [a.split(":") for a in about[0].split()]
    chars = [(int(a, 16), bytes.fromhex(b.zfill(8)).decode("latin1")) for a, b in (c.split(":") for c in about[1].split())]
    by = collections.defaultdict(list)
    for u, s in chars:
        by[s].append(u)
    scripts = list(by)
    places = [""] + ([",".join(f"{bytes.fromhex(t).decode('latin1')}={r.randint(int(lo), int(hi))}" for t, lo, _, hi in axes) for _ in range(3)] if axes else [])
    rows = [f"E\t{path}\t{index}\t{p}" for p in places]
    for p in places:
        for _ in range(count // len(places)):
            s = r.choice(scripts)
            pool = by[s]
            text = []
            k = r.randrange(len(pool))
            w = r.choice([6, 20, 80])
            for _ in range(r.randint(1, 24)):
                x = r.random()
                text.append(pool[(k + r.randrange(w)) % len(pool)] if x < 0.8 else r.choice(OTHER) if x < 0.95 else r.choice(chars)[0])
            enc = [chr(u).encode("utf8") for u in text]
            a, b = 0, len(enc)
            if r.random() < 0.3:
                a, b = sorted((r.randint(0, len(enc)), r.randint(0, len(enc))))
            start, end = sum(map(len, enc[:a])), sum(map(len, enc[:b]))
            total = sum(map(len, enc))
            feats = []
            if r.random() < 0.5:
                for _ in range(r.randint(1, 4)):
                    x, y = (0, 4294967295) if r.random() < 0.5 else sorted((r.randint(0, total), r.randint(0, total)))
                    feats.append(f"{r.choice(FEATURES)}:{r.choice([0, 1, 1, 1, 2, 3])}:{x}:{y}")
            flags = sum(f for f in (1, 2, 4, 8, 16, 64, 128) if r.random() < 0.15)
            script = "" if s in ("Zyyy", "Zinh", "Zzzz") else s
            if r.random() < 0.05:
                script = r.choice(["Latn", "Arab", "Deva", "Hang", "Mymr", "Mong"])
            rows.append("\t".join(map(str, ["S", path, index, p, r.choice([4, 4, 4, 5, 5, 6, 6, 7]), script, r.choice(LANGS), flags, r.choice([0, 1, 1, 2, 3]),
                                            r.choice([8, 12, 16, 100]), ",".join(feats), b"".join(enc).hex(), start, end])))
    return rows


def one(job):
    path, index = job
    rows = make(path, index)
    if not rows:
        return None
    name = os.path.join(out, f"{os.path.basename(path).replace(' ', '_')}.{index}")
    open(name + ".cases", "w").write("\n".join(rows) + "\n")
    ours = subprocess.run([otcmp, "cases", name + ".cases"], capture_output=True)
    theirs = subprocess.run([hb, name + ".cases"], capture_output=True)
    a, b = ours.stdout.decode().split("\n"), theirs.stdout.decode().split("\n")
    os.remove(name + ".cases")
    bad = [(rows[i], a[i] if i < len(a) else "NOTHING", b[i] if i < len(b) else "NOTHING") for i in range(len(rows)) if (a[i] if i < len(a) else None) != (b[i] if i < len(b) else 0)]
    if bad:
        open(name + ".bad", "w").write("\n".join("\n".join(x) for x in bad) + "\n")
    return name, len(rows), len(bad), ours.returncode, theirs.returncode


os.makedirs(out, exist_ok=True)
for f in os.listdir(out):
    os.remove(os.path.join(out, f))
total = wrong = 0
lines = []
with ThreadPoolExecutor(3) as ex:
    for x in ex.map(one, list(fonts())):
        if not x:
            continue
        total += x[1]
        wrong += x[2]
        if x[2] or x[3] or x[4]:
            lines.append((x[2], x[1], os.path.basename(x[0]), x[3], x[4]))
for l in sorted(lines)[-40:]:
    print(*l)
print("cases", total, "different", wrong, "faces with differences", len(lines))
