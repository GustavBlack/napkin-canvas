#!/usr/bin/env python3
"""Which fonts Chrome takes on this Linux machine, and which `fonts` takes.

    CHROME=/usr/bin/google-chrome python3 -I pkg/otcmp/tools/linux_fonts.py target/release/otcmp

First families by name at two weights, upright and slanted; then the fonts for characters that a family lacks, in several languages."""
import json, os, shutil, subprocess, sys, tempfile, time, unicodedata
from collections import Counter

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../tools"))
import chrome_guard  # noqa: E402

OURS = sys.argv[1]
SENTINEL = "Unifont"
FAMILIES = """sans-serif;serif;monospace;system-ui;cursive;fantasy;math;emoji;ui-sans-serif;ui-serif;ui-monospace;ui-rounded;Arial;Helvetica;Helvetica Neue;Arial Black;Arial Narrow
Times;Times New Roman;Courier;Courier New;Georgia;Verdana;Tahoma;Trebuchet MS;Impact;Comic Sans MS;Palatino;Palatino Linotype;Garamond;Bookman;Bookman Old Style;Century Schoolbook
Calibri;Cambria;Consolas;Menlo;Monaco;SF Mono;SF Pro Text;Segoe UI;Roboto;Inter;Ubuntu;Cantarell;Noto Sans;Noto Serif;Noto Sans Mono;DejaVu Sans;DejaVu Serif;DejaVu Sans Mono
Liberation Sans;Liberation Serif;Liberation Mono;Liberation Sans Narrow;FreeSans;FreeSerif;FreeMono;Nimbus Sans;Nimbus Roman;Nimbus Mono PS;URW Bookman;P052;C059;Z003;Loma;IPAGothic;IPAPGothic
Noto Color Emoji;Symbol;Wingdings;Zapf Dingbats;WenQuanYi Zen Hei;MS Gothic;SimSun;Nobody At All
BlinkMacSystemFont;-apple-system;SFMono-Regular;Segoe UI Symbol;Segoe UI Emoji;Apple Color Emoji;Lato;Open Sans;Source Code Pro;Inconsolata;Oxygen;Quicksand;Carlito;Avenir;Avenir Next
Didot;Rockwell;Charter;Bitstream Charter;URW Bookman L;URW Palladio L;URW Gothic;Nimbus Sans Narrow;Microsoft YaHei;PingFang SC;Linux Libertine;Apple Chancery;Snell Roundhand;Corbel;Georgia Pro
Droid Sans Mono;Droid Sans Fallback;Franklin Gothic Medium;Arial Rounded MT Bold;ITC Bookman;ITC Avant Garde Gothic;New Century Schoolbook;Zapf Chancery;Book Antiqua;Bookman L;Ubuntu Mono;OpenSymbol""".replace("\n", ";").split(";")
GENERIC = {"-apple-system", "BlinkMacSystemFont", "sans-serif", "serif", "monospace", "system-ui", "cursive", "fantasy", "math", "emoji", "ui-sans-serif", "ui-serif", "ui-monospace", "ui-rounded"}


def ours(*args):
    r = subprocess.run([OURS, *map(str, args)], capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(r.stderr[-2000:])
    return r.stdout


def chrome(html, ids):
    """The fonts of elements, by PostScript name."""
    tmp = tempfile.mkdtemp(prefix="linux-fonts-", dir=os.environ.get("TMPDIR"))
    page = os.path.join(tmp, "page.html")
    open(page, "w", encoding="utf-8").write(html)
    to_r, to_w = os.pipe()
    from_r, from_w = os.pipe()

    def wire():
        os.dup2(to_r, 63); os.dup2(from_w, 64)
        os.dup2(63, 3); os.dup2(64, 4)

    held = chrome_guard.Chrome("fonts", ["--headless=new", "--use-mock-keychain", "--disable-gpu", "--no-first-run", "--no-sandbox", "--remote-debugging-pipe",
                          "about:blank"], pass_fds=(3, 4, to_r, from_w), preexec_fn=wire)
    os.close(to_r); os.close(from_w)
    inbox, n, buf = os.fdopen(from_r, "rb", 0), 0, b""

    def call(method, session=None, **params):
        nonlocal n, buf
        n += 1
        m = dict(id=n, method=method, params=params, **({"sessionId": session} if session else {}))
        data = json.dumps(m).encode() + b"\0"
        while data:
            data = data[os.write(to_w, data):]
        while True:
            while b"\0" not in buf:
                more = inbox.read(1 << 20)
                if not more:
                    raise SystemExit(f"Chrome went away, at {held.too_much()} MB" if held.too_much() else "Chrome went away")
                buf += more
            one, buf = buf.split(b"\0", 1)
            one = json.loads(one)
            if one.get("id") == n:
                if "error" in one:
                    raise SystemExit(f"{method}: {one['error']}")
                return one["result"]

    try:
        target = call("Target.createTarget", url="file://" + page)["targetId"]
        s = call("Target.attachToTarget", targetId=target, flatten=True)["sessionId"]
        while not call("Runtime.evaluate", s, expression="location.protocol=='file:'&&document.readyState=='complete'")["result"].get("value"):
            time.sleep(0.05)
        call("DOM.enable", s); call("CSS.enable", s)
        root = call("DOM.getDocument", s)["root"]["nodeId"]
        out = {}
        for i in ids:
            node = call("DOM.querySelector", s, nodeId=root, selector="#" + i)["nodeId"]
            f = call("CSS.getPlatformFontsForNode", s, nodeId=node)["fonts"]
            out[i] = max(f, key=lambda x: x["glyphCount"])["postScriptName"] if f else "-"
        return out
    finally:
        held.stop(); shutil.rmtree(tmp, ignore_errors=True)


def main():
    work = tempfile.mkdtemp(prefix="linux-fonts-", dir=os.environ.get("TMPDIR"))
    letters = os.path.join(work, "letters")
    open(letters, "w").write("65\n")
    names = os.path.join(work, "names")
    open(names, "w").write("\n".join(FAMILIES))
    known = {l.split("\t")[0]: l.split("\t")[1] != "0" for l in ours("ourfinds", names).splitlines() if l}
    html, asked = ["<!doctype html><meta charset=utf-8><body>"], []
    for i, f in enumerate(FAMILIES):
        for w, slant in ((400, 0), (700, 0), (400, 1)):
            k = f"f{i}_{w}_{slant}"
            q = f if f in GENERIC else f"'{f}'"
            html.append(f"<p id={k} style=\"font:{'italic' if slant else 'normal'} {w} 16px {q},'{SENTINEL}'\">A</p>")
            asked.append((k, f, w, slant))
    per_script = Counter()
    chars = []
    for c in list(range(0xA1, 0x3400)) + [0x4E00, 0x6F22, 0x9AA8, 0xA000, 0xA4D0, 0xA500, 0xA840, 0xAA80, 0xAC00, 0xD55C, 0xFB01, 0xFE4F, 0xFF21, 0x10330, 0x12000, 0x1D400, 0x1F600, 0x1F1E6, 0x20000]:
        name = unicodedata.name(chr(c), "")
        if not name or unicodedata.category(chr(c))[0] in "MZC":
            continue
        block = c >> 4 if 0x2000 <= c < 0x2C00 else (name.split()[0], c >> 8)
        per_script[block] += 1
        if per_script[block] <= 2:
            chars.append(c)
    fall = [("sans-serif", ""), ("serif", ""), ("sans-serif", "ja"), ("sans-serif", "ko"), ("sans-serif", "zh-Hant"), ("sans-serif", "zh-Hans")]
    for j, (f, lang) in enumerate(fall):
        for c in chars:
            k = f"c{j}_{c:x}"
            html.append(f"<p id={k} lang='{lang}' style=\"font:16px {f}\">&#{c};</p>")
            asked.append((k, f, c, lang))
    theirs = chrome("\n".join(html), [a[0] for a in asked])
    print("== families: ours, Chrome's")
    same = wrong = 0
    for k, f, w, slant in (a for a in asked if a[0][0] == "f"):
        t = theirs[k]
        # The letter comes from the next family when the one named is not there or has only pictures.
        t = "none" if t.startswith("Unifont") else t
        o = ours("ourpicks", f, w, 5, slant, "", letters).split("\t")[2].split()[0] if known.get(f) and "moji" not in f else "none"
        if o == t:
            same += 1
        else:
            wrong += 1
            print(f"  {f} {w}{' italic' if slant else ''}: {o}, {t}")
    print(f"same {same}, different {wrong}")
    points = os.path.join(work, "points")
    open(points, "w").write("\n".join(map(str, chars)))
    for j, (f, lang) in enumerate(fall):
        o = {}
        for l in ours("ourpicks", f, 400, 5, 0, lang, points).splitlines():
            if l:
                a, b, name = l.split("\t")
                o.update({c: name.split()[0] for c in chars if int(a) <= c <= int(b)})
        bad = [(c, o.get(c, "-"), theirs[f"c{j}_{c:x}"]) for c in chars if o.get(c, "-") != theirs[f"c{j}_{c:x}"]]
        print(f"== characters in {f} {lang or '-'}: {len(chars)}, different {len(bad)}")
        for (x, y), n in Counter((x, y) for _, x, y in bad).most_common(14):
            print(f"  {n:4} {x}, {y}:", " ".join(f"{c:x}" for c, p, q in bad if (p, q) == (x, y))[:90])
    shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
