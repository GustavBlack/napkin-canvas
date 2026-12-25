#!/usr/bin/env python3
"""Drives the window of `napkin` through a session, and beside it that of another build, say from before a change. Prints where they part.

    tools/window_parity.py --a target/release/napkin --b /path/to/other/napkin [-v] [--shots DIR]
    tools/window_parity.py --a target/release/napkin          only what a window has to do by itself

Each has its own copy of examples/demo-deck and its own HOME, on ports 4471 and 4472. The commands go
through NAPKIN_QA_SOCK (see AGENTS.md), so they are not a real mouse. After each one the state of both
windows is compared: cards, camera, selection, editors, notices and every control's place. The files
are compared at the end. Two windows open on the screen; the clipboard is left alone.

Last comes what --a has to do by itself (--only more): the caret in text of every script, text being typed
kept by SIGTERM, log lines, and no process left behind by "Open in a new window"."""
import argparse, json, os, pathlib, re, shutil, signal, socket, subprocess, tempfile, time, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
SKIP = {"window_id", "fps", "frame", "server", "lastSeenMs", "expiresAtMs", "nodeId", "node_id", "picture"}


class Window:
    def __init__(self, name, binary, port, work, where):
        self.name, self.port, self.dir, self.ids = name, port, work / name / "deck", {}
        shutil.copytree(ROOT / "examples/demo-deck", self.dir)
        home = work / name / "home"
        home.mkdir()
        self.sock = str(work / f"{name}.sock")
        env = self.env = dict(os.environ, HOME=str(home), NAPKIN_HOME=str(home / ".napkin"), NAPKIN_QA_SOCK=self.sock)
        self.binary = binary
        self.log = open(work / name / "log", "w")
        self.p = subprocess.Popen([binary, "open"] + ([str(self.dir)] if where != "home" else []) + ["--port", str(port), "--dark"], env=env, stdout=self.log, stderr=self.log)
        self.wait()

    def wait(self):
        for _ in range(150):
            try:
                if self.ask({"op": "state"}).get("ok"):
                    break
            except OSError:
                time.sleep(0.1)
        time.sleep(1.5)

    def ask(self, cmd):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(30)
        s.connect(self.sock)
        s.sendall(json.dumps(cmd).encode() + b"\n")
        out = b""
        while not out.endswith(b"\n"):
            c = s.recv(1 << 20)
            if not c:
                break
            out += c
        s.close()
        return json.loads(out)

    def api(self, op, body, agent="Fable"):
        r = urllib.request.Request(f"http://127.0.0.1:{self.port}/api/{op}", json.dumps(body).encode(), {"content-type": "application/json", "x-canvas-agent": agent})
        return json.loads(urllib.request.urlopen(r, timeout=30).read())

    def clean(self, x, key=""):
        if isinstance(x, dict):
            return {k: self.clean(v, k) for k, v in x.items() if k not in SKIP}
        if isinstance(x, list):
            if key == "cards" and all("screen" in c for c in x):
                # By place, so that one card out of order is one difference and not twenty.
                x = sorted(x, key=lambda c: (c["kind"], round(c["screen"]["x"]), round(c["screen"]["y"])))
            return [self.clean(v, key) for v in x]
        if isinstance(x, str):
            x = re.sub(r", [\d.]+ [KM]B\)", ", <size>)", x)  # Each writes its own PDF.
            x = UUID.sub(lambda m: self.ids.setdefault(m[0], f"<id{len(self.ids)}>"), x)
            return x.replace(str(self.dir), "<dir>").replace(str(self.dir.parent), "<work>").replace(str(self.port), "<port>").replace(self.binary, "<napkin>")
        return x


def near(a, b, slack):
    if isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool):
        return abs(a - b) <= slack
    if type(a) != type(b):
        return False
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(near(a[k], b[k], slack) for k in a)
    if isinstance(a, list):
        return len(a) == len(b) and all(near(x, y, slack) for x, y in zip(a, b))
    return a == b


def parts(a, b, slack, at=""):
    if near(a, b, slack):
        return []
    if isinstance(a, dict) and isinstance(b, dict):
        return [d for k in sorted({*a, *b}) for d in parts(a.get(k, "<absent>"), b.get(k, "<absent>"), slack, f"{at}.{k}")]
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        return [d for i, (x, y) in enumerate(zip(a, b)) for d in parts(x, y, slack, f"{at}[{i}]")]
    show = lambda x: json.dumps(x, ensure_ascii=False)[:200]
    return [f"{at}: {show(a)}  |  {show(b)}"]


def key(k, op="shortcut", **mods):
    return {"op": op, "key": k, **mods}


def typed(text):
    return [{"op": "ime_commit", "text": text}]


def on(card, do="click", fx=0.5, fy=0.5, **more):
    """A press on a card (an index into the state's cards), `fx`, `fy` of the way across and down."""
    return {"op": "ON", "card": card, "do": do, "fx": fx, "fy": fy, **more}


def hud(id):
    return {"op": "click_hud", "id": id}


def disk(do, name, **more):
    return {"disk": do, "name": name, **more}


BOARD = [
    {"op": "state"}, {"op": "move", "x": 250, "y": 420}, {"op": "click", "x": 250, "y": 420}, {"op": "drag", "x1": 250, "y1": 420, "x2": 300, "y2": 560, "steps": 8}, key("z", primary=True), key("z", primary=True, shift=True), key("z", primary=True),
    {"op": "wheel", "x": 700, "y": 400, "dx": 30, "dy": -60}, {"op": "wheel", "x": 700, "y": 400, "dx": 0, "dy": 80, "zoom": True}, {"op": "wheel", "x": 200, "y": 300, "dx": 0, "dy": -200, "zoom": True}, key("1", shift=True), key("a", primary=True), key("Escape"),
    {"op": "click", "x": 550, "y": 420}, key("2", shift=True), key("0", shift=True), key("=", primary=True), key("-", primary=True), key("0", primary=True), key("1", shift=True),
    # Tools.
    key("n"), {"op": "click", "x": 200, "y": 700}, *typed("A note\nwith two lines, and Кириллица"), key("Escape", "editor_key"),
    key("i"), {"op": "click", "x": 500, "y": 700}, *typed("@agent try a warmer blue"), key("Enter", "editor_key", primary=True),
    key("t"), {"op": "click", "x": 760, "y": 690}, *typed("Заголовок"), key("Escape", "editor_key"),
    key("s"), {"op": "drag", "x1": 900, "y1": 640, "x2": 1050, "y2": 740, "steps": 5}, key("p"), {"op": "drag", "x1": 100, "y1": 200, "x2": 300, "y2": 260, "steps": 12}, key("m"), {"op": "drag", "x1": 400, "y1": 200, "x2": 600, "y2": 210, "steps": 6},
    key("a"), {"op": "drag", "x1": 80, "y1": 330, "x2": 720, "y2": 580, "steps": 6}, *typed("Intro"), key("Enter", "editor_key"), key("Escape"),
    key("c"), {"op": "drag", "x1": 870, "y1": 460, "x2": 1200, "y2": 460, "steps": 8}, key("v"), key("e"), {"op": "drag", "x1": 380, "y1": 205, "x2": 620, "y2": 205, "steps": 10}, key("v"), {"op": "ORDER"}, key("z", primary=True), {"op": "ORDER"}, key("z", primary=True), {"op": "ORDER"},
    {"op": "double_click", "x": 200, "y": 690}, key("ArrowRight", "editor_key"), *typed("!"), key("Backspace", "editor_key"), key("Escape", "editor_key", shift=True), {"op": "click", "x": 200, "y": 690}, key("Delete"), key("z", primary=True),
    key("h"), {"op": "drag", "x1": 700, "y1": 300, "x2": 640, "y2": 340, "steps": 4, "rest": 3}, key("v"), key("l", primary=True, shift=True), key("l", primary=True, shift=True),
    {"op": "click_hud", "id": "nothing"}, key("e", primary=True), key("Escape"),
    # Editing inside an artboard.
    key("1", shift=True), on(0), key("Enter"), {"op": "SELECT", "selector": ".hero-title"}, key("ArrowRight"), key("ArrowDown", shift=True), key("b", primary=True), key("b", primary=True), key("z", primary=True),
    key("Enter"), key("a", "editor_key", primary=True), *typed("Design by eye & hand"), key("Enter", "editor_key", primary=True), key("z", primary=True), key("z", primary=True, shift=True), {"op": "SELECT", "selector": ".hero-sub"}, key("h", primary=True, shift=True), key("z", primary=True), {"op": "SELECT", "selector": ".hero-sub"}, key("Delete"), key("z", primary=True),
    {"op": "DRAG", "selector": ".hero-title", "dx": 40, "dy": 12}, key("z", primary=True), {"op": "SELECT", "selector": ".hero-title"}, key("m"), *typed("make this two lines"), key("Escape", "editor_key"), key("Escape"), key("Escape"), key("Escape"),
    # What agents do.
    {"api": "agent.join", "body": {"note": "hi"}}, {"api": "agent.claim", "body": {"targetId": "1B", "note": "mine"}}, {"api": "card.add", "body": {"kind": "note", "text": "from an agent", "x": 1500, "y": 1200}}, {"api": "artboard.patch", "body": {"cardId": "1C", "selector": "h1", "text": "Patched"}}, {"api": "agent.release", "body": {"targetId": "1B"}},
    {"op": "wheel", "x": 700, "y": 400, "dx": 0, "dy": 300, "zoom": True}, {"op": "wheel", "x": 700, "y": 400, "dx": 0, "dy": 900, "zoom": True}, {"op": "wheel", "x": 700, "y": 400, "dx": 0, "dy": -3000, "zoom": True}, key("1", shift=True), key("o", primary=True), key("Escape"),
]
HOME = [
    {"op": "state"}, key("ArrowRight"), *typed("de"), key("Escape"), *typed("zzz"), key("Backspace"), key("Backspace"), key("Backspace"), key("n", primary=True), *typed("My board"), key("Escape"), {"op": "wheel", "dy": 100},
    {"op": "OPEN"}, key("1", shift=True), key("o", primary=True), {"op": "state"}, key("Enter"), {"op": "state"}, key("o", primary=True), key("Escape"),
]


BROKEN = "<!doctype html><title>Broken</title><div><p style='color:'>open <b>and <table><tr><h1 class=\"x>never closed"
EDITS = [
    {"op": "state"},
    # Every resize handle, then guides: a card pulled near the line and the gap of its neighbours.
    on(0), *[on(0, "drag", fx=x, fy=y, dx=dx, dy=dy) for x, y, dx, dy in ((1, 1, 60, 30), (0, 0, 20, 14), (1, 0, -33, 9), (0, 1, 11, -21), (1, 0.5, 40, 5), (0, 0.5, -25, 5), (0.5, 0, 5, -18), (0.5, 1, 5, 26))],
    *[key("z", primary=True)] * 8, on(1, "drag", dx=3, dy=160), on(1, "drag", dx=-5, dy=-157), on(2, "drag", dx=9, dy=4), on(3, "drag", dx=-46, dy=3), key("z", primary=True), key("z", primary=True),
    # Several cards at once.
    {"op": "drag", "x1": 60, "y1": 300, "x2": 760, "y2": 560, "steps": 6}, on(0, "drag", dx=40, dy=90), key("ArrowRight", shift=True), key("ArrowUp"), key("d", primary=True), key("z", primary=True), key("z", primary=True), key("z", primary=True), key("Escape"), key("a", primary=True), on(1, "drag", dx=-30, dy=-60), key("Delete"), key("z", primary=True), key("z", primary=True), key("Escape"),
    # The eraser over a note, a shape, ink and an artboard.
    key("n"), {"op": "click", "x": 200, "y": 640}, *typed("rub me out"), key("Escape", "editor_key"), key("s"), hud("figure:ellipse"), hud("color:blue"), {"op": "drag", "x1": 420, "y1": 640, "x2": 520, "y2": 740, "steps": 5}, key("p"), hud("color:red"), {"op": "drag", "x1": 600, "y1": 650, "x2": 700, "y2": 720, "steps": 7},
    key("v"), {"op": "drag", "x1": 640, "y1": 640, "x2": 380, "y2": 770, "steps": 5}, hud("color:green"), key("Escape"), key("e"), {"op": "drag", "x1": 230, "y1": 680, "x2": 700, "y2": 690, "steps": 16}, {"op": "drag", "x1": 640, "y1": 700, "x2": 660, "y2": 420, "steps": 9}, key("v"), key("z", primary=True), key("z", primary=True),
    # Popovers.
    key("1", shift=True), hud("export-pdf"), hud("pdf-menu:scope-selected"), hud("pdf-menu:scope-all"), key("Escape"), on(0), hud("export-pdf"), hud("pdf-menu:scope-selected"), hud("pdf-menu:lossless"), {"disk": "list"}, hud("export-pdf"), hud("pdf-menu:scope-all"), hud("pdf-menu:share"), {"disk": "list"}, hud("toast"),
    hud("boards"), key("Escape"), hud("boards"), {"op": "click", "x": 900, "y": 760}, hud("theme-toggle"), hud("theme-toggle"), hud("zoom-in"), hud("zoom-out"), hud("zoom-reset"), hud("zoom-fit"), hud("minimap"), key("1", shift=True),
    # Undo with an agent's edits in between.
    on(0, "drag", dx=10, dy=120), {"api": "card.update", "body": {"id": "1B", "y": 900}}, key("z", primary=True), key("z", primary=True, shift=True), {"api": "card.update", "body": {"id": "1A", "x": -300, "title": "Moved by an agent"}}, key("z", primary=True), on(2), {"api": "card.delete", "body": {"id": "1C"}}, key("z", primary=True), {"api": "card.add", "body": {"kind": "note", "text": "left by an agent", "x": 40, "y": 900}}, key("z", primary=True), key("z", primary=True, shift=True), {"wait": 1}, key("1", shift=True),
    on(0, "double_click"), {"op": "SELECT", "selector": "h1"}, key("ArrowRight"), {"api": "artboard.patch", "body": {"cardId": "1A", "selector": "h1", "text": "By the agent"}}, key("z", primary=True), key("z", primary=True, shift=True), key("Escape"), key("Escape"),
    # Files going, coming back and being wrong, with their card selected.
    on(0), disk("remove", "01-cover.html"), on(0, "double_click"), key("Escape"), disk("write", "01-cover.html", text="<!doctype html><title>Back</title><h1>Back again</h1>"), on(0, "double_click"), {"op": "SELECT", "selector": "h1"}, key("b", primary=True), disk("write", "01-cover.html", text=BROKEN), {"op": "SELECT", "selector": "b"}, key("ArrowDown"), key("z", primary=True), disk("write", "01-cover.html", text=""), key("Escape"), key("Escape"), disk("write", "zz-new.html", text=BROKEN), disk("rename", "zz-new.html", to="zz-other.html"), disk("remove", "zz-other.html"),
    # Saves that fail and recover.
    disk("lock", ".canvas-data/projects/default"), on(1, "drag", dx=15, dy=33), {"wait": 1.5}, disk("unlock", ".canvas-data/projects/default"), {"wait": 3}, on(1, "drag", dx=5, dy=9), {"wait": 1.5},
    on(1, "double_click"), {"op": "SELECT", "selector": "h1"}, disk("lock", "."), key("ArrowRight"), key("Enter"), *typed("Kept"), key("Enter", "editor_key", primary=True), {"wait": 0.5}, disk("unlock", "."), key("ArrowRight"), {"wait": 1}, key("Escape"), key("Escape"), {"disk": "list"},
]


def step(ws, cmd):
    """One command in each window, and the state of each after it. Both wait at the same time, so that
    a notice that goes by itself is as old in one as in the other."""
    pause = cmd.get("wait", 0)
    got = [None for _ in ws]
    if "api" in cmd:
        got, pause = [w.clean(w.api(cmd["api"], cmd["body"])) for w in ws], 0.6
    if cmd.get("op") == "OPEN":
        for w in ws:
            w.ask({"op": "open_folder", "path": str(w.dir)})
        pause = 2
    if "rest" in cmd:  # A flung camera is compared where it comes to rest.
        for w in ws:
            w.ask(cmd)
        pause = cmd["rest"]
    if "disk" in cmd:
        got, pause = [disk_step(w, cmd) for w in ws], 1.2
    if pause:
        time.sleep(pause)
        return [{"did": g, "state": w.clean(w.ask({"op": "state"}))} for g, w in zip(got, ws)]
    return [window_step(w, cmd) for w in ws]


def disk_step(w, cmd):
    f = w.dir / cmd.get("name", "")
    match cmd["disk"]:
        case "list": return sorted(x.name for x in w.dir.iterdir())
        case "write": f.write_text(cmd["text"])
        case "remove": f.unlink()
        case "rename": f.rename(w.dir / cmd["to"])
        case "lock": f.chmod(0o555)
        case "unlock": f.chmod(0o755)


def window_step(w, cmd):
    if cmd["op"] == "ORDER":
        return [w.clean(c["title"] or c["text"] or c["kind"]) for c in w.ask({"op": "state"})["cards"]]
    if cmd["op"] == "ON":
        box = w.ask({"op": "state"})["cards"][cmd["card"]]["screen"]
        x, y = box["x"] + box["w"] * cmd["fx"], box["y"] + box["h"] * cmd["fy"]
        if cmd["do"] == "drag":
            return w.clean(w.ask({"op": "drag", "x1": x, "y1": y, "x2": x + cmd["dx"], "y2": y + cmd["dy"], "steps": 9}))
        return w.clean(w.ask({"op": cmd["do"], "x": x, "y": y}))
    if cmd["op"] in ("SELECT", "DRAG"):
        st = w.ask({"op": "state"})
        card = st["active_artboard_id"]
        r = w.ask({"op": "element_rect", "card_id": card, "selector": cmd["selector"]})
        box = r.get("screen") or r.get("rect") or r
        x, y = box["x"] + min(20, box["w"] / 2), box["y"] + min(6, box["h"] / 2)
        time.sleep(0.2)  # Nothing is found under the pointer until the camera has been still for 0.14 s.
        if cmd["op"] == "SELECT":
            return w.clean(w.ask({"op": "click", "x": x, "y": y}))
        return w.clean(w.ask({"op": "drag", "x1": x, "y1": y, "x2": x + cmd["dx"], "y2": y + cmd["dy"], "steps": 6}))
    return w.clean(w.ask(cmd))


def more(binary, work):
    """What needs no other window. Yields what was checked and whether it holds."""
    work.mkdir()
    shutil.copytree(ROOT / "examples/demo-deck", work / "other")
    w = Window("a", binary, 4471, work, "board")
    others = []
    try:
        said = lambda s: (s["card_editor"]["text"], s["card_editor"]["caret"])
        w.ask({"op": "shortcut", "key": "n"})
        s = w.ask({"op": "click", "x": 200, "y": 560})
        hebrew, end = "שלום עולם", len("שלום עולם".encode())
        s = w.ask({"op": "ime_commit", "text": hebrew})
        yield "Hebrew is typed", said(s) == (hebrew, end)
        box = next(c["screen"] for c in s["cards"] if c["kind"] == "note")
        z = s["camera"]["z"]
        row = box["y"] + (14 + 10) * z
        at = lambda x: w.ask({"op": "click", "x": x, "y": row})["card_editor"]["caret"]
        yield "a click at the right edge is before the first letter", at(box["x"] + box["w"] - 15 * z) == 0
        time.sleep(0.5)
        yield "a click left of the text is after the last", at(box["x"] + 16 * z) == end
        yield "the right arrow goes back", said(w.ask(key("ArrowRight", "editor_key")))[1] == end - 2
        yield "the left arrow goes forward", said(w.ask(key("ArrowLeft", "editor_key")))[1] == end
        family = "👨‍👩‍👧‍👦"
        w.ask({"op": "ime_commit", "text": " 发布" + family})
        full = hebrew + " 发布" + family
        yield "a family of emoji is one step", said(w.ask(key("ArrowLeft", "editor_key")))[1] == len((hebrew + " 发布").encode())
        saved = lambda: "".join(f.read_text() for f in (w.dir / ".canvas-data").rglob("*.json"))
        yield "nothing is saved while typing", full not in saved()
        w.p.send_signal(signal.SIGTERM)
        yield "SIGTERM ends it in order", w.p.wait(15) == 0
        yield "and the text is saved", full in saved()
        log = pathlib.Path(w.log.name).read_text()
        for line in ("mirrored workspace artboards artboards=4 project=default", "canvas server listening addr=127.0.0.1:4471", "canvas ready: agents can connect url=http://127.0.0.1:4471"):
            yield f"the log says: {line}", line in log

        w.p = subprocess.Popen([binary, "open", str(work / "other"), "--port", "4471", "--dark"], env=w.env, stdout=w.log, stderr=w.log)
        w.wait()
        w.ask(hud("boards"))
        w.ask(hud("boards-menu:open:0"))
        table = lambda: [l.split(None, 3) for l in subprocess.run(["ps", "-axo", "pid=,ppid=,stat=,command="], capture_output=True, text=True).stdout.splitlines()]
        for _ in range(100):
            others = [int(l[0]) for l in table() if l[3].startswith(f"{binary} open {w.dir} ")]
            if others:
                break
            time.sleep(0.1)
        time.sleep(1.5)
        yield "a new window opens", len(others) == 1
        for pid in others:
            os.kill(pid, signal.SIGINT)
        time.sleep(2)
        yield "and nothing of it is left when it closes", not [l for l in table() if int(l[0]) in others or int(l[1]) == w.p.pid]
        others = []
    finally:
        for pid in others:
            os.kill(pid, signal.SIGKILL)
        if w.p.poll() is None:
            w.p.terminate()
            w.p.wait(15)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--a", required=True)
    p.add_argument("--b")
    p.add_argument("--slack", type=float, default=0.6, help="how far numbers may differ")
    p.add_argument("--shots", help="save pictures of both windows into this folder after each step that differs")
    p.add_argument("--only", choices=("board", "edits", "home", "more"))
    p.add_argument("-v", action="store_true")
    o = p.parse_args()
    if not o.b:
        o.only = "more"
    work = pathlib.Path(tempfile.mkdtemp(prefix="nwp-", dir="/tmp")).resolve()
    good = total = 0
    for where, script in (("board", BOARD), ("edits", EDITS), ("home", HOME)):
        if o.only and o.only != where:
            continue
        (work / where).mkdir()
        ws = [Window("a", str(pathlib.Path(o.a).resolve()), 4471, work / where, where), Window("b", str(pathlib.Path(o.b).resolve()), 4472, work / where, where)]
        try:
            for n, cmd in enumerate(script):
                try:
                    found = parts(*step(ws, cmd), o.slack)
                except Exception as e:
                    found = [f"no answer: {type(e).__name__} {e}"]
                total += 1
                good += not found
                if found or o.v:
                    print(f"{'PARTS' if found else 'same '} {where} {n} {json.dumps(cmd, ensure_ascii=False)}")
                    for d in found[:8]:
                        print("      ", d)
                if found and o.shots:
                    for w in ws:
                        wid = w.ask({"op": "state"}).get("window_id")
                        subprocess.run(["screencapture", "-x", "-o", "-l", str(wid), f"{o.shots}/{where}-{n}-{w.name}.png"])
                if any(w.p.poll() is not None for w in ws):
                    print("a window closed:", [w.p.poll() for w in ws])
                    break
            time.sleep(1)
            files = [{str(f.relative_to(w.dir)): f.read_text() for f in sorted(w.dir.glob("*.*ml"))} for w in ws]
            for name in sorted({*files[0], *files[1]}):
                total += 1
                same = files[0].get(name) == files[1].get(name)
                good += same
                if not same:
                    print("PARTS file", name)
        finally:
            for w in ws:
                w.p.terminate()
            print(where, "exit codes", [w.p.wait(15) for w in ws])
    if o.only in (None, "more"):
        for what, holds in more(str(pathlib.Path(o.a).resolve()), work / "more"):
            total += 1
            good += holds
            if not holds or o.v:
                print("holds" if holds else "FAILS", what)
    print(f"{good} of {total} steps agree; logs in {work}")


main()
