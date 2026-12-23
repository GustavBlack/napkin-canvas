#!/usr/bin/env python3
"""Drives the windows of two `napkin` binaries through one session and prints where they part.

    tools/window_parity.py --a target/release/napkin --b /path/to/other/napkin [-v] [--shots DIR]

Each has its own copy of examples/demo-deck and its own HOME, on ports 4471 and 4472. The commands go
through NAPKIN_QA_SOCK (see AGENTS.md), so they are not a real mouse. After each one the state of both
windows is compared: cards, camera, selection, editors, notices and every control's place. The files
are compared at the end. Two windows open on the screen; the clipboard is left alone."""
import argparse, json, os, pathlib, re, shutil, socket, subprocess, tempfile, time, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
SKIP = {"window_id", "fps", "frame", "server", "lastSeenMs", "expiresAtMs", "nodeId", "node_id"}


class Window:
    def __init__(self, name, binary, port, work, where):
        self.name, self.port, self.dir, self.ids = name, port, work / name / "deck", {}
        shutil.copytree(ROOT / "examples/demo-deck", self.dir)
        home = work / name / "home"
        home.mkdir()
        self.sock = str(work / f"{name}.sock")
        env = dict(os.environ, HOME=str(home), NAPKIN_HOME=str(home / ".napkin"), NAPKIN_QA_SOCK=self.sock)
        self.binary = binary
        self.log = open(work / name / "log", "w")
        self.p = subprocess.Popen([binary, "open"] + ([str(self.dir)] if where == "board" else []) + ["--port", str(port), "--dark"], env=env, stdout=self.log, stderr=self.log)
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
            if key == "cards":
                # By place, so that one card out of order is one difference and not twenty.
                x = sorted(x, key=lambda c: (c["kind"], round(c["screen"]["x"]), round(c["screen"]["y"])))
            return [self.clean(v, key) for v in x]
        if isinstance(x, str):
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
    key("h"), {"op": "drag", "x1": 700, "y1": 300, "x2": 640, "y2": 340, "steps": 4}, key("v"), key("l", primary=True, shift=True), key("l", primary=True, shift=True),
    {"op": "click_hud", "id": "nothing"}, key("e", primary=True), key("Escape"),
    # Editing inside an artboard.
    key("1", shift=True), {"op": "click", "x": 230, "y": 450}, key("Enter"), {"op": "SELECT", "selector": ".hero-title"}, key("ArrowRight"), key("ArrowDown", shift=True), key("b", primary=True), key("b", primary=True), key("z", primary=True),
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


def step(w, cmd):
    """One command in one window, and the state after it."""
    if cmd.get("op") == "ORDER":
        return [w.clean(c["title"] or c["text"] or c["kind"]) for c in w.ask({"op": "state"})["cards"]]
    if "api" in cmd:
        got = w.api(cmd["api"], cmd["body"])
        time.sleep(0.6)
        return {"api": w.clean(got), "state": w.clean(w.ask({"op": "state"}))}
    if cmd["op"] in ("SELECT", "DRAG"):
        st = w.ask({"op": "state"})
        card = st["active_artboard_id"]
        r = w.ask({"op": "element_rect", "card_id": card, "selector": cmd["selector"]})
        box = r.get("screen") or r.get("rect") or r
        x, y = box["x"] + min(20, box["w"] / 2), box["y"] + min(6, box["h"] / 2)
        if cmd["op"] == "SELECT":
            return w.clean(w.ask({"op": "click", "x": x, "y": y}))
        return w.clean(w.ask({"op": "drag", "x1": x, "y1": y, "x2": x + cmd["dx"], "y2": y + cmd["dy"], "steps": 6}))
    if cmd["op"] == "OPEN":
        w.ask({"op": "open_folder", "path": str(w.dir)})
        time.sleep(2)
        cmd = {"op": "state"}
    return w.clean(w.ask(cmd))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--a", required=True)
    p.add_argument("--b", required=True)
    p.add_argument("--slack", type=float, default=0.6, help="how far numbers may differ")
    p.add_argument("--shots", help="save pictures of both windows into this folder after each step that differs")
    p.add_argument("--only", choices=("board", "home"))
    p.add_argument("-v", action="store_true")
    o = p.parse_args()
    work = pathlib.Path(tempfile.mkdtemp(prefix="nwp-", dir="/tmp")).resolve()
    good = total = 0
    for where, script in (("board", BOARD), ("home", HOME)):
        if o.only and o.only != where:
            continue
        (work / where).mkdir()
        ws = [Window("a", str(pathlib.Path(o.a).resolve()), 4471, work / where, where), Window("b", str(pathlib.Path(o.b).resolve()), 4472, work / where, where)]
        try:
            for n, cmd in enumerate(script):
                out = []
                for w in ws:
                    try:
                        out.append(step(w, cmd))
                    except Exception as e:
                        out.append(f"no answer: {type(e).__name__} {e}")
                found = parts(*out, o.slack)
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
    print(f"{good} of {total} steps agree; logs in {work}")


main()
