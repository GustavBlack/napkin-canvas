#!/usr/bin/env python3
"""Runs the reference tests of Web Platform Tests against the engine.

    git clone --depth 1 --filter=blob:none --sparse https://github.com/web-platform-tests/wpt DIR
    git -C DIR sparse-checkout set css svg html/rendering fonts images common
    tools/wpt.py prepare DIR                      makes the pages readable from plain files; the others do it when it is due
    tools/wpt.py run DIR css/css-flexbox css/CSS2/floats [-o results.json] [--all]
    tools/wpt.py survive DIR css                  draws every page, and lists those that crash or hang
    tools/wpt.py show DIR css/css-flexbox/align-items-001.htm -o FOLDER

A reference test is a page and another one that must look the same (or must not). Tests with scripts,
pages printed on paper and tests current Chrome fails itself are left out; `--all` lists every failure
instead of the first 60. The clone is data: nothing in it is executed."""
import argparse, collections, gzip, hashlib, json, os, pathlib, re, subprocess, sys, tempfile, threading, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
RUNNER = ROOT / "target/release/reftest"
PAGES = (".html", ".xht", ".htm", ".xhtml")
VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"}
SVG = {"svg", "math"}
# Frames from other hosts of the tests' server. What it has of theirs is here, and which host a file is from only
# matters to pictures, fonts and style sheets: those stay where they are.
SERVER = re.compile(r"""(<(?:iframe|frame|object|embed)\b[^>]*?\b(?:src|data)\s*=\s*["']?)(?:https?:)?//\{\{[^{}]*\}\}(?::\{\{[^{}]*\}\})?/""")


def as_html(s):
    """An XHTML page in HTML syntax."""
    s = re.sub(r"^\s*<\?xml.*?\?>", "", s, flags=re.S).replace("<![CDATA[", "").replace("]]>", "")
    s = re.sub(r"<!DOCTYPE[^>\[]*(\[.*?\])?[^>]*>", "<!DOCTYPE html>", s, count=1, flags=re.S)
    if "<!DOCTYPE" not in s:
        s = "<!DOCTYPE html>" + s
    # HTML leaves out a line break right after these tags, XML does not.
    s = re.sub(r"(<(?:pre|textarea|listing)\b[^>]*(?<!/)>)(\r?\n)", r"\1\2\2", s)
    out, at, inside = [], 0, 0
    for m in re.finditer(r"<!--.*?-->|<(/?)([A-Za-z][\w:-]*)((?:[^>\"']|\"[^\"]*\"|'[^']*')*?)(/?)>", s, re.S):
        if m[2] is None:
            continue
        name = m[2].lower()
        if name in SVG and not m[4]:
            inside += -1 if m[1] else 1
        elif m[4] and not inside and name not in VOID and name not in SVG:
            out += [s[at:m.start()], f"<{m[2]}{m[3]}></{m[2]}>"]
            at = m.end()
    return "".join(out) + s[at:]


def without_xml(s):
    """Prefixes of SVG elements, and comments, entities and CDATA in style sheets, which HTML does not know."""
    for prefix in re.findall(r"""xmlns:(\w+)\s*=\s*["']http://www\.w3\.org/2000/svg["']""", s):
        s = re.sub(rf"(</?){prefix}:", r"\1", s)

    def sheet(m):
        # In CDATA everything stands for itself, outside of it comments are none of the style sheet's.
        inner = ""
        for part in re.finditer(r"<!\[CDATA\[(.*?)\]\]>|<!--.*?-->|((?:(?!<!--|<!\[CDATA\[).)+)", m[2], re.S):
            inner += part[1] or (part[2] or "").replace("&gt;", ">").replace("&lt;", "<").replace("&quot;", '"').replace("&amp;", "&")
        return m[1] + inner + m[3]

    return re.sub(r"(<style\b[^>]*>)(.*?)(</style>)", sheet, s, flags=re.S)


def prepare(folder):
    # Results only compare when the pages were made the same way, so a change of these functions makes them anew.
    code = ROOT.joinpath("tools/wpt.py").read_text().split("\nSERVER = ")[1].split("\ndef chrome_passes")[0]
    done, made = folder / ".prepared", hashlib.sha256(code.encode()).hexdigest()
    if done.exists():
        if done.read_text() == made:
            return
        subprocess.run(["git", "-C", str(folder), "checkout", "-q", "--", "."], check=True)
        done.unlink()
    n = 0
    roots = "|".join(p.name for p in folder.iterdir() if p.is_dir() and not p.name.startswith("."))
    absolute = re.compile(r"""((?:href|src|srcset|data)\s*=\s*["']?|url\(\s*["']?|@import\s+["'])/(?=(?:%s)/)""" % roots)
    for f in folder.rglob("*"):
        if f.suffix not in PAGES + (".css", ".svg") or not f.is_file() or f.is_symlink():
            continue
        raw = f.read_bytes()
        if raw[:2] in (b"\xff\xfe", b"\xfe\xff"):
            continue
        s = raw.decode("utf-8", "surrogateescape")
        up = "../" * (len(f.relative_to(folder).parts) - 1)
        t = SERVER.sub(r"\1/", s) if ".sub." in f.name else s
        t = absolute.sub(lambda m: m[1] + up, t)
        if f.suffix in (".xht", ".xhtml"):
            t = as_html(without_xml(t))
        if t != s:
            f.write_bytes(t.encode("utf-8", "surrogateescape"))
            n += 1
    done.write_text(made)
    print(f"{n} files changed", file=sys.stderr)


def chrome_passes(folder):
    """Names of the tests the last stable Chrome passes, from wpt.fyi; None when they cannot be had."""
    kept = folder / ".chrome.json"
    if not kept.exists():
        try:
            with urllib.request.urlopen("https://wpt.fyi/api/runs?product=chrome&label=stable&max-count=1", timeout=60) as f:
                url = json.load(f)[0]["results_url"]
            with urllib.request.urlopen(url, timeout=300) as f:
                raw = f.read()
            data = json.loads(gzip.decompress(raw) if raw[:2] == b"\x1f\x8b" else raw)
            kept.write_text(json.dumps([k for k, v in data.items() if v.get("s") in ("P", "O")]))
        except (OSError, ValueError, KeyError, IndexError) as e:
            print("Chrome's own results are not available:", e, file=sys.stderr)
            return None
    return set(json.loads(kept.read_text()))


def span(text):
    m = re.fullmatch(r"(?:\w+=)?(\d+)(?:-(\d+))?", text.strip())
    return (int(m[1]), int(m[2] or m[1])) if m else (0, 0)


def tests(folder, prefixes):
    known = chrome_passes(folder)
    for prefix in prefixes:
        base = folder / prefix
        for f in sorted(base.rglob("*")) if base.is_dir() else [base]:
            if f.suffix not in PAGES or not f.is_file():
                continue
            s = f.read_text(errors="replace")
            links = [m[0] for m in re.finditer(r"<(?:\w+:)?link\b[^>]*>", s) if re.search(r"""rel\s*=\s*["']?(mis)?match\b""", m[0])]
            if not links or "<script" in s or re.search(r"""content\s*=\s*["'][^"']*\b(paged|interact|animated|speech|asis)\b""", s) or "-print" in f.name:
                continue
            name = str(f.relative_to(folder))
            if known is not None and "/" + name not in known:
                continue
            fuzz = [m[1] for m in re.finditer(r"""<meta[^>]*name\s*=\s*["']?fuzzy["']?[^>]*content\s*=\s*["']([^"']*)""", s)]
            most, count = 0, 0
            for z in fuzz:
                a, _, b = z.rpartition(":")[2].partition(";")
                most, count = max(most, span(a)[1]), max(count, span(b)[1])
            refs = []
            for l in links:
                href = re.search(r"""href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))""", l)
                ref = re.split("[#?]", next(g for g in href.groups() if g is not None))[0].strip()
                path = pathlib.Path(os.path.normpath(f.parent / ref))
                if path.suffix in PAGES and path.is_file():
                    refs.append((str(path), "mismatch" in l))
            if refs:
                yield name, str(f), refs, (most, count)


def play(jobs, workers, seconds=20, out=None):
    """[(name, page, page)] to {name: (difference, pixels, µs) or why there is none}."""
    results, lock, queue = {}, threading.Lock(), collections.deque(jobs[i : i + 40] for i in range(0, len(jobs), 40))

    def work():
        while True:
            with lock:
                if not queue:
                    return
                part = queue.popleft()
            while part:
                with tempfile.NamedTemporaryFile("w", suffix=".tsv") as f:
                    f.write("".join("\t".join(j) + "\n" for j in part))
                    f.flush()
                    p = subprocess.Popen([RUNNER, f.name] + ([str(out)] if out else []), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace")
                    why = "crash"
                    try:
                        text, err = p.communicate(timeout=seconds + 0.5 * len(part))
                    except subprocess.TimeoutExpired:
                        p.kill()
                        text, err = p.communicate()
                        why = "too slow"
                n = 0
                for line in text.split("\n"):
                    c = line.split("\t")
                    if len(c) == 4:
                        results[c[0]] = tuple(int(x) for x in c[1:])
                        n += 1
                if n < len(part):
                    trap = re.search(r"blood trap: .*|blood crash: .*|.*budget.*", err)
                    results[part[n][0]] = why + (": " + re.sub(r"#[0-9a-f]{16,}", "", trap[0])[:200] if trap else "")
                    n += 1
                part = part[n:]

    ts = [threading.Thread(target=work) for _ in range(workers)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    return results


def run(o):
    folder = pathlib.Path(o.folder).resolve()
    found = list(tests(folder, o.tests))
    pairs = [(f"{i}.{k}", page, ref) for i, (_, page, refs, _) in enumerate(found) for k, (ref, _) in enumerate(refs)]
    got = play(pairs, o.jobs)
    answers, groups = {}, collections.defaultdict(lambda: [0, 0])
    for i, (name, _, refs, (most, count)) in enumerate(found):
        # Any `match` may hold, every `mismatch` must.
        good, seen = [], []
        for k, (_, other) in enumerate(refs):
            r = got.get(f"{i}.{k}", "no answer")
            seen.append(r)
            if isinstance(r, tuple):
                equal = r[1] == 0 or (r[0] <= most and r[1] <= count)
                good.append((other, equal != other and r[0] != 999))
            else:
                good.append((other, False))
        matches = [g for other, g in good if not other]
        ok = (not matches or any(matches)) and all(g for other, g in good if other)
        answers[name] = {"pass": ok, "seen": seen}
        g = groups["/".join(name.split("/")[: o.depth])]
        g[0] += ok
        g[1] += 1
    if o.output:
        pathlib.Path(o.output).write_text(json.dumps(answers, indent=0))
    bad = [(n, a["seen"]) for n, a in answers.items() if not a["pass"]]
    for n, seen in bad if o.all else bad[:60]:
        print("FAIL", n, " ".join(s if isinstance(s, str) else f"{s[0]}/255 on {s[1]} px" for s in seen))
    for g, (ok, n) in sorted(groups.items()):
        print(f"{ok:6} of {n:6}  {100 * ok / n:5.1f}%  {g}")
    print(f"{len(answers) - len(bad)} of {len(answers)} pass")


def survive(o):
    folder = pathlib.Path(o.folder).resolve()
    pages = [f for t in o.tests for f in sorted((folder / t).rglob("*")) if f.suffix in PAGES and f.is_file() and not re.search(r"[\t\n]", str(f))]
    got = play([(str(f.relative_to(folder)), str(f), str(f)) for f in pages], o.jobs)
    for name, r in got.items():
        if isinstance(r, str):
            print("FAIL", name, r)
    slow = sorted(((r[2] / 2000, n) for n, r in got.items() if isinstance(r, tuple)), reverse=True)
    print("slowest:", *(f"{ms:.0f} ms {n}" for ms, n in slow[:15]), sep="\n  ")
    refused = [n for n, r in got.items() if isinstance(r, tuple) and r[0] == 999]
    print("refused, with an error and no picture:", *refused, sep="\n  ")
    drawn = sum(isinstance(r, tuple) and r[0] != 999 for r in got.values())
    unsteady = [n for n, r in got.items() if isinstance(r, tuple) and r[0] not in (0, 999)]
    print(f"{drawn} of {len(pages)} pages drawn; {len(unsteady)} not the same twice", *unsteady[:10])


def show(o):
    folder, out = pathlib.Path(o.folder).resolve(), pathlib.Path(o.output or ".").resolve()
    out.mkdir(parents=True, exist_ok=True)
    jobs = []
    for t in o.tests:
        f = folder / t
        for l in re.findall(r"<(?:\w+:)?link\b[^>]*match[^>]*>", f.read_text(errors="replace")):
            href = re.search(r"""href\s*=\s*["']?([^"'\s>#?]+)""", l)[1]
            jobs.append((f"{f.stem}{len(jobs)}", str(f), os.path.normpath(f.parent / href)))
    for name, r in play(jobs, 1, out=out).items():
        print(name, r, f"{out}/{name}-a.png {out}/{name}-b.png")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=("prepare", "run", "survive", "show"))
    p.add_argument("folder", help="the clone of web-platform-tests")
    p.add_argument("tests", nargs="*", default=["css", "svg", "html/rendering"])
    p.add_argument("-o", "--output")
    p.add_argument("-j", "--jobs", type=int, default=4)
    p.add_argument("--depth", type=int, default=2, help="how many folders make a group in the totals")
    p.add_argument("--all", action="store_true")
    o = p.parse_args()
    if o.what == "prepare":
        return prepare(pathlib.Path(o.folder).resolve())
    if not RUNNER.exists():
        sys.exit("first: blood build --release pkg/reftest -o target/release/reftest")
    prepare(pathlib.Path(o.folder).resolve())
    {"run": run, "survive": survive, "show": show}[o.what](o)


main()
