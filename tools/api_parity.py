#!/usr/bin/env python3
"""Plays one script of HTTP and MCP calls against two `napkin` binaries and prints what differs.

    tools/api_parity.py --a target/release/napkin --b /path/to/other/napkin [-v] [--mcp]

Each binary serves its own copy of examples/ with its own HOME, on ports 4431 and 4432. Ids, times,
folders and ports are replaced by names before answers are compared; numbers may differ by 0.02 and
pictures are compared by size. A line is printed for every call whose answers differ."""
import argparse, base64, json, os, pathlib, re, shutil, struct, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
DOT = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")


class Side:
    def __init__(self, name, binary, port, work):
        self.name, self.port, self.dir = name, port, work / name / "deck"
        shutil.copytree(ROOT / "examples/demo-deck", self.dir)
        home = work / name / "home"
        home.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("NAPKIN")}
        self.env.update(HOME=str(home), NAPKIN_HOME=str(home / ".napkin"))
        self.binary, self.ids, self.url = str(binary), {}, f"http://127.0.0.1:{port}"
        self.log = open(work / name / "log", "w")
        self.server = subprocess.Popen([self.binary, "serve", str(self.dir), "--port", str(port)], env=self.env, stdout=self.log, stderr=self.log)
        for _ in range(100):
            try:
                urllib.request.urlopen(self.url + "/health", timeout=1).read()
                break
            except OSError:
                time.sleep(0.1)

    def http(self, method, path, body=None, headers=None):
        data = body if isinstance(body, bytes) or body is None else json.dumps(body).encode()
        h = {"content-type": "application/json"} if data is not None else {}
        h.update(headers or {})
        r = urllib.request.Request(self.url + path, data=data, method=method, headers=h)
        try:
            with urllib.request.urlopen(r, timeout=90) as f:
                return f.status, dict(f.headers), f.read()
        except urllib.error.HTTPError as e:
            return e.code, dict(e.headers), e.read()

    def clean(self, x, key=""):
        """Replaces what differs from run to run."""
        if isinstance(x, dict):
            return {k: self.clean(v, k) for k, v in x.items()}
        if isinstance(x, list):
            return [self.clean(v, key) for v in x]
        if isinstance(x, str):
            if len(x) > 200 and re.fullmatch(r"[A-Za-z0-9+/=]+", x):
                return self.picture(base64.b64decode(x))
            x = x.replace(str(self.dir), "<dir>").replace(str(self.dir.parent), "<work>").replace(str(self.port), "<port>")
            x = UUID.sub(lambda m: self.ids.setdefault(m[0], f"<id{len(self.ids)}>"), x)
            x = re.sub(r"\d{4}-\d\d-\d\dT[\d:.]+Z", "<time>", x)
            return re.sub(r"\b\d+(\.\d+)? ?(ms|KB)\b", "<n>", x)
        if key in ("nodeId", "ms", "renderMs", "elapsedMs", "bytes", "size", "loadMs", "exportMs") and isinstance(x, (int, float)):
            return f"<{key}>"
        if isinstance(x, (int, float)) and not isinstance(x, bool) and x > 1.6e12:
            return "<time>"
        return x

    @staticmethod
    def picture(raw):
        if raw[:8] == b"\x89PNG\r\n\x1a\n":
            return "png %dx%d" % struct.unpack(">II", raw[16:24])
        if raw[:5] == b"%PDF-":
            return f"pdf {raw.count(b'/Type /Page' + bytes([10]))} pages"
        return f"{len(raw)} bytes"

    def read(self, raw, kind):
        if "json" in kind:
            return self.clean(json.loads(raw))
        if kind.startswith("text/") or not raw:
            return self.clean(raw.decode(errors="replace"))
        return self.picture(raw)


def same(a, b):
    if isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and not isinstance(b, bool):
        return abs(a - b) <= 0.02
    if type(a) != type(b):
        return False
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(same(a[k], b[k]) for k in a)
    if isinstance(a, list):
        return len(a) == len(b) and all(map(same, a, b))
    return a == b


def differences(a, b, at=""):
    if same(a, b):
        return []
    if isinstance(a, dict) and isinstance(b, dict):
        return [d for k in sorted({*a, *b}) for d in differences(a.get(k, "<absent>"), b.get(k, "<absent>"), f"{at}.{k}")]
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        return [d for i, (x, y) in enumerate(zip(a, b)) for d in differences(x, y, f"{at}[{i}]")]
    return [f"{at or '.'}: {json.dumps(a, ensure_ascii=False)[:220]}\n{' ' * 10}{at or '.'}: {json.dumps(b, ensure_ascii=False)[:220]}"]


SVG = "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='20'><rect width='40' height='20' fill='red'/></svg>"
LONG = "Съешь же ещё этих мягких французских булок 🥖 " * 12
# `{codes}` in a value stay as they are: cards are named by code, which both sides give out alike.
CALLS = [
    ("artboard.list", {}), ("board.get", {}), ("board.get", {"verbose": True}), ("projects.list", {}),
    ("agent.join", {"agent": "Fable", "note": "Looking around"}), ("agent.join", {"agent": "  "}), ("agent.join", {}),
    ("agents.list", {}), ("selection.get", {}),
    ("artboard.inspect", {"cardId": "1A"}), ("artboard.inspect", {"cardId": "02-overview.html", "selector": ".step-card"}),
    ("artboard.inspect", {"cardId": "1A", "selector": ".nothing"}), ("artboard.inspect", {"cardId": "9Z"}),
    ("artboard.inspect", {"cardId": "1A", "limit": 3}), ("artboard.inspect", {"cardId": "1A", "selector": ">>bad"}),
    ("artboard.tree", {"cardId": "1B"}), ("artboard.tree", {"cardId": "1B", "depth": 2}), ("artboard.tree", {"cardId": "1B", "maxDepth": 1}),
    ("artboard.shot", {"cardId": "1A"}), ("artboard.shot", {"cardId": "1A", "scale": 0.5}), ("artboard.shot", {"cardId": "1A", "selector": ".hero-title", "scale": 2}),
    ("artboard.shot", {"cardId": "1A", "selector": ".missing"}), ("artboard.shot", {"cardId": "1A", "crop": [10, 10, 200, 100]}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "text": "Hello & <welcome>"}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "style": {"color": "#ff5a1f", "fontSize": "40px"}}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "style": {"color": None}}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "nudge": [10, -4]}), ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "nudge": [1.5, 2]}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "resize": [600, 200]}), ("artboard.patch", {"cardId": "1A", "selector": ".hero-sub", "visible": False}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-sub", "visible": True}), ("artboard.patch", {"cardId": "1A", "selector": ".hero-tag", "delete": True}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title"}), ("artboard.patch", {"cardId": "1A", "selector": ".gone", "text": "x"}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "text": "x", "revision": "stale"}), ("artboard.patch", {"cardId": "1A", "selector": "div", "text": "x"}),
    ("artboard.patch", {"cardId": "1A", "selector": ".hero-title", "style": {"color": "red;} body{display:none"}}),
    ("card.add", {"kind": "note", "text": "Plain note"}), ("card.add", {"kind": "note", "text": "@agent make this darker", "x": 100, "y": 900}),
    ("card.add", {"kind": "note", "text": LONG}), ("card.add", {"kind": "idea", "text": "What if @Fable tried blue?"}),
    ("card.add", {"kind": "shape", "figure": "ellipse", "color": "red", "fill": True, "x": 0, "y": 1500, "w": 200, "h": 100}),
    ("card.add", {"kind": "ink", "points": [0, 0, 10, 20, 30, 5], "x": 0, "y": 1700, "color": "blue"}), ("card.add", {"kind": "text", "text": "Заголовок", "x": 0, "y": 1900}),
    ("card.add", {"kind": "area", "title": "Intro", "x": 3000, "y": 0, "w": 900, "h": 600}), ("card.add", {"kind": "note", "text": "inside", "in": "Intro"}),
    ("card.add", {"kind": "note", "text": "after", "after": "1A"}), ("card.add", {"kind": "banana"}), ("card.add", {}), ("card.add", {"kind": "note", "w": -5, "text": "x"}),
    ("card.add", {"kind": "artboard", "htmlPath": "missing.html"}), ("card.add", {"kind": "artboard", "htmlPath": "../../etc/passwd.html"}),
    ("card.add", {"kind": "image", "image": "data:image/png;base64," + DOT}), ("card.add", {"kind": "shape", "figure": "arrow", "points": [0, 0, 1, 1]}),
    ("board.get", {}), ("mentions", {"agent": "Fable"}), ("mentions", {"agent": "Codex"}), ("mention.wait", {"agent": "Fable", "seconds": 1}),
    ("mention.reply", {"agent": "Fable", "cardId": "4A", "text": "Done, two shades darker"}), ("mention.done", {"agent": "Fable", "cardId": "4B"}), ("mention.done", {"agent": "Fable", "cardId": "zzz"}),
    ("connect", {"from": "1A", "to": "1B"}), ("connect", {"from": "1A", "to": "1B"}), ("connect", {"from": "1A", "to": "nope"}), ("connect", {"from": "1A", "to": "1A"}), ("disconnect", {"from": "1A", "to": "1B"}),
    ("disconnect", {"from": "1A", "to": "1C"}), ("card.update", {"id": "1A", "title": "New title", "x": 55.5}), ("card.update", {"id": "1A", "viewport": "phone"}), ("card.update", {"id": "1A", "viewport": [800, 600]}),
    ("card.update", {"id": "1A", "viewport": "poster"}), ("card.update", {"id": "1A", "order": 3}), ("card.update", {"id": "nope", "title": "x"}), ("artboard.list", {}),
    ("agent.claim", {"agent": "Fable", "cardId": "1B", "note": "mine"}), ("agent.claim", {"agent": "Codex", "cardId": "1B"}), ("agent.claim", {"agent": "Fable", "targetId": "1B"}), ("agent.claim", {"agent": "Codex", "targetId": "1B"}),
    ("agent.release", {"agent": "Codex", "targetId": "1B"}), ("agent.release", {"agent": "Fable", "targetId": "1B"}), ("agent.release", {"agent": "Fable"}),
    ("agent.cursor", {"agent": "Fable", "x": 10, "y": 20, "status": "editing"}), ("agent.cursor", {"agent": "Fable", "cardId": "1B", "selector": ".step-card", "status": "inspecting", "message": "hm"}), ("agent.cursor", {"agent": "Fable", "status": "sleeping"}),
    ("agent.broadcast", {"agent": "Fable", "text": "1A hero done"}), ("agent.broadcast", {"agent": "Fable"}), ("agents.list", {}),
    ("selection.set", {"cardIds": ["1B"], "activeArtboardId": "1B"}), ("selection.set", {"cardIds": ["1B"]}), ("selection.get", {}), ("selection.get", {"screenshot": True}),
    ("show", {"title": "Options", "text": "Pick one", "items": [{"path": "02-overview.html", "title": "One"}, {"data": SVG, "title": "Two"}]}), ("show", {"items": []}), ("show", {"items": [{"path": "a", "url": "b"}]}),
    ("show", {"items": [{"data": base64.b64encode(SVG.encode()).decode(), "name": "x.svg"}], "sequence": True}),
    ("draw", {"section": "Flow", "items": [{"shape": "rect", "label": "Start", "key": "a", "x": 0, "y": 0, "w": 160, "h": 80}, {"shape": "diamond", "label": "Ok?", "key": "b", "x": 300, "y": 0, "w": 160, "h": 120, "fill": True, "color": "green"}, {"arrow": ["a", "b"]}, {"note": "why", "x": 0, "y": 200}]}),
    ("draw", {"items": [{"shape": "blob"}]}), ("draw", {"items": []}),
    ("artboard.create", {"title": "Pricing", "body": "<h1>Plans</h1>", "stylesheets": ["tokens.css"]}), ("artboard.create", {"path": "sub/deep/new.html", "html": "<!doctype html><title>Deep</title><p>x", "viewport": "square"}),
    ("artboard.create", {"path": "01-cover.html", "body": "x"}), ("artboard.create", {"path": "../out.html", "body": "x"}), ("artboard.create", {"path": "/abs.html", "body": "x"}), ("artboard.create", {"path": "no.txt", "body": "x"}),
    ("artboard.duplicate", {"cardId": "1B"}), ("artboard.duplicate", {"cardId": "1B", "path": "copy.html", "title": "Copy"}), ("artboard.duplicate", {"cardId": "zz"}),
    ("artboard.open", {"path": "03-agents.html"}), ("artboard.open", {"path": "03-agents.html", "viewport": "hd"}), ("artboard.open", {"path": "none.html"}), ("artboard.open", {"file": "03-agents.html"}),
    ("file.write", {"path": "notes/a.css", "content": "body{color:red}"}), ("file.read", {"path": "notes/a.css"}), ("file.read", {"path": "tokens.css"}), ("file.read", {"path": "nope.css"}), ("file.read", {"path": "../../../etc/passwd"}),
    ("file.write", {"path": "img/dot.png", "content": DOT, "encoding": "base64"}), ("file.read", {"path": "img/dot.png"}), ("file.write", {"path": ".canvas-data/board.json", "content": "{}"}), ("file.write", {"path": "x.exe", "content": "x"}), ("file.write", {"path": "bad.png", "content": "%%%", "encoding": "base64"}),
    ("export.pdf", {}), ("export.pdf", {"cardIds": ["1B"], "compression": "share"}), ("export.pdf", {"compression": "tiny"}), ("export.pdf", {"cards": ["1B", "1C"]}), ("export.pdf", {"path": "out/deck.pdf"}),
    ("fonts.list", {"query": "Helvetica"}), ("fonts.list", {"filter": "Helvetica"}), ("font.install", {"family": "../x"}), ("font.install", {}),
    ("projects.create", {"name": "Second"}), ("projects.create", {"name": "../x"}), ("projects.create", {}), ("projects.list", {}),
    ("events.wait", {"since": 0, "types": ["broadcast"], "seconds": 1}), ("events.wait", {"since": 0, "types": ["board"], "seconds": 1}), ("events.wait", {"seconds": 0}), ("events.wait", {"since": 99999, "seconds": 1}),
    ("card.delete", {"id": "1A"}), ("card.delete", {"id": "1A"}), ("card.delete", {"cardId": "1B"}), ("board.get", {}), ("board.restore", {}), ("board.restore", {"cards": [], "edges": []}), ("board.get", {}), ("mentions", {}), ("agents.list", {}),
]
RAW = [
    ("GET", "/health", None, {}), ("GET", "/api/board.get", None, {}), ("POST", "/api/board.get", b"{oops", {"content-type": "application/json"}), ("POST", "/api/board.get", b"", {}),
    ("POST", "/api/board.get", b"[1]", {"content-type": "application/json"}), ("POST", "/api/card.add", b'{"kind":"note","text":5}', {"content-type": "application/json"}), ("POST", "/api/board.get", b"{}", {"content-type": "text/plain"}),
    ("POST", "/api/board.get?project=other", b"{}", {"content-type": "application/json"}), ("POST", "/api/board.get?project=../x", b"{}", {"content-type": "application/json"}), ("POST", "/api/a/b", b"{}", {}), ("GET", "/nothing", None, {}),
    ("GET", "/", None, {}), ("GET", "/index.html", None, {}), ("GET", "/app.js", None, {}), ("GET", "/style.css", None, {}), ("OPTIONS", "/api/board.get", None, {"origin": "http://evil.example", "access-control-request-method": "POST"}),
    ("POST", "/api/board.get", b"{}", {"origin": "http://evil.example", "content-type": "application/json"}), ("POST", "/api/board.get", b"{}", {"host": "evil.example", "content-type": "application/json"}), ("POST", "/api/board.get", b"{}", {"origin": "http://localhost:3000", "content-type": "application/json"}),
    ("GET", "/media/default/tokens.css", None, {}), ("GET", "/media/default/01-cover.html", None, {}), ("GET", "/media/default/../../../../etc/passwd", None, {}), ("GET", "/media/default/%2e%2e/%2e%2e/etc/passwd", None, {}), ("GET", "/media/nope/x.png", None, {}), ("GET", "/media/default/none.png", None, {}),
    ("DELETE", "/api/board.get", None, {}), ("HEAD", "/health", None, {}), ("GET", "/api/events?project=../x", None, {}),
]
HEADERS = ("content-type", "cache-control", "access-control-allow-origin", "access-control-allow-headers", "access-control-allow-methods", "vary", "allow", "x-content-type-options", "referrer-policy", "content-security-policy", "content-disposition", "www-authenticate")


class Mcp:
    def __init__(self, side):
        self.side, self.n = side, 0
        self.p = subprocess.Popen([side.binary, "mcp", "--url", side.url], env=side.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=side.log, text=True)

    def ask(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                return "closed"
            m = json.loads(line)
            if m.get("id") == self.n:
                for c in (m.get("result") or {}).get("content", []) if isinstance(m.get("result"), dict) else []:
                    if c.get("type") == "text":
                        try:
                            c["text"] = json.loads(c["text"])
                        except ValueError:
                            pass
                return self.side.clean(m)


def report(name, answers, verbose):
    a, b = answers
    found = differences(a, b)
    if found:
        print(f"DIFFERS {name}")
        for d in found[:6]:
            print("      ", d)
    elif verbose:
        print(f"same    {name}  {json.dumps(a, ensure_ascii=False)[:150]}")
    return not found


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--a", required=True)
    p.add_argument("--b", required=True)
    p.add_argument("--mcp", action="store_true", help="also compare the MCP bridge")
    p.add_argument("-v", action="store_true", help="print calls that agree too")
    o = p.parse_args()
    work = pathlib.Path(tempfile.mkdtemp(prefix="napkin-parity-")).resolve()
    sides = [Side("a", pathlib.Path(o.a).resolve(), 4431, work), Side("b", pathlib.Path(o.b).resolve(), 4432, work)]
    good = total = 0
    try:
        def both(f):
            out = [None, None]
            def run(i):
                try:
                    out[i] = f(sides[i])
                except Exception as e:
                    out[i] = f"no answer: {type(e).__name__} {e}"
            ts = [threading.Thread(target=run, args=(i,)) for i in (0, 1)]
            [t.start() for t in ts]
            [t.join() for t in ts]
            return out

        for op, body in CALLS:
            def call(s):
                status, h, raw = s.http("POST", f"/api/{op}", body)
                return {"status": status, "body": s.read(raw, h.get("content-type", h.get("Content-Type", "")))}
            total += 1
            good += report(f"{op} {json.dumps(body, ensure_ascii=False)[:140]}", both(call), o.v)
        for method, path, body, headers in RAW:
            def call(s):
                status, h, raw = s.http(method, path, body, headers)
                h = {k.lower(): v for k, v in h.items()}
                return {"status": status, "headers": {k: s.clean(h[k]) for k in HEADERS if k in h}, "body": s.read(raw, h.get("content-type", ""))}
            total += 1
            good += report(f"{method} {path} {body or ''} {headers or ''}", both(call), o.v)
        names = lambda s: {str(f.relative_to(s.dir)): (oct(f.stat().st_mode & 0o777), s.clean(f.read_text()) if f.suffix in (".html", ".css") else "") for f in sorted(s.dir.rglob("*")) if f.is_file()}
        files = [{UUID.sub("<id>", k): v for k, v in names(s).items()} for s in sides]
        total += 1
        good += report("files on disk", files, o.v)
        if o.mcp:
            bridges = [Mcp(s) for s in sides]
            asks = [("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "parity", "version": "1"}}), ("tools/list", {}), ("ping", {}), ("resources/list", {}), ("prompts/list", {}), ("nope", {})]
            asks += [("tools/call", {"name": n, "arguments": a}) for n, a in [("board_get", {}), ("artboard_list", {}), ("artboard_shot", {"cardId": "1C", "scale": 0.5}), ("artboard_inspect", {"cardId": "1C", "selector": "h1"}), ("artboard_tree", {"cardId": "1C"}), ("agent_join", {"note": "hi"}), ("mention_wait", {"seconds": 1}), ("events_wait", {"seconds": 1}), ("nope", {}), ("card_add", {}), ("card_add", {"kind": "note", "text": "from mcp"}), ("show", {"items": [{"path": "04-features.html"}]}), ("export_pdf", {})]]
            for method, params in asks:
                total += 1
                good += report(f"mcp {method} {json.dumps(params)[:120]}", both(lambda s: bridges[sides.index(s)].ask(method, params)), o.v)
            for m in bridges:
                m.p.stdin.close()
                m.p.wait(5)
    finally:
        for s in sides:
            s.server.terminate()
        codes = [s.server.wait(10) for s in sides]
    print(f"{good} of {total} calls agree; exit codes {codes}; logs in {work}")
    return good != total


sys.exit(main())
