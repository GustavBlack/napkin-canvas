#!/usr/bin/env python3
"""Whether test windows can stay out of the way on this Mac: prints the value of NAPKIN_QA_QUIET to use, and why on stderr.

    export NAPKIN_QA_QUIET=$(python3 -I tools/quiet_window.py [target/release/napkin])

`clear`  transparent and in front: frames keep coming, and a picture of the window shows what it does behind the others
`1`      behind all windows: frames keep coming, also while others cover it
nothing  neither works here: tests open their windows in front

Opens a window behind the others, then a transparent one, for a few seconds each. It takes pictures only where that is
allowed already, so macOS asks nothing; where it is not, or a picture is empty, `clear` is not offered."""
import ctypes, json, os, pathlib, shutil, socket, statistics, subprocess, sys, tempfile, time

ROOT = pathlib.Path(__file__).resolve().parent.parent
STEPS = 60
SLOW, STUCK = 100, 900  # ms for a frame: the middle one, and any. macOS makes a covered window wait up to 1 s for each.
say = lambda *a: print(*a, file=sys.stderr, flush=True)


def seen(window, to):
    """The window as macOS has it, 64 px wide: its pixels as (blue, green, red, alpha)."""
    subprocess.run(["screencapture", "-x", "-o", "-l", str(window), f"{to}.png"], capture_output=True, timeout=30)
    subprocess.run(["sips", "-Z", "64", "-s", "format", "bmp", f"{to}.png", "--out", f"{to}.bmp"], capture_output=True, timeout=30)
    try:
        b = pathlib.Path(f"{to}.bmp").read_bytes()
    except OSError:
        return []
    start, w, h, n = int.from_bytes(b[10:14], "little"), int.from_bytes(b[18:22], "little"), abs(int.from_bytes(b[22:26], "little", signed=True)), b[28] // 8
    row = (w * n + 3) // 4 * 4
    return [tuple(b[i:i + n]) + (255,) * (4 - n) for y in range(h) for i in range(start + y * row, start + y * row + w * n, n)]


def front():
    """The process that has the keyboard."""
    asn = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
    said = subprocess.run(["lsappinfo", "info", "-only", "pid", asn], capture_output=True, text=True).stdout
    return int("".join(c for c in said if c.isdigit()) or 0)


def look(binary, quiet, work, pictures):
    """(what is wrong, the picture) of a window opened with `quiet`."""
    home = work / quiet
    shutil.copytree(ROOT / "examples/demo-deck", home / "deck")
    sock = str(home / "qa")
    env = dict(os.environ, HOME=str(home), NAPKIN_HOME=str(home / "nh"), NAPKIN_QA_SOCK=sock, NAPKIN_QA_QUIET=quiet)
    p = subprocess.Popen([binary, "open", str(home / "deck"), "--port", "0", "--dark"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def ask(**cmd):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(10)
            s.connect(sock)
            s.sendall(json.dumps(cmd).encode() + b"\n")
            out = b""
            while not out.endswith(b"\n"):
                got = s.recv(1 << 20)
                if not got:
                    raise OSError("it hung up")
                out += got
        return json.loads(out)

    wrong, picture, stolen = [], [], False
    try:
        for _ in range(200):
            try:
                ask(op="state")
                break
            except (OSError, ValueError):
                if p.poll() is not None:
                    return [f"it ended with {p.returncode}"], []
                time.sleep(0.1)
                stolen |= front() == p.pid
        else:
            return ["no answer in 20 s"], []
        time.sleep(2)
        took, frames = [], set()
        for i in range(STEPS):
            t = time.perf_counter()
            s = ask(op="wheel", x=700, y=400, dx=0, dy=40 if i // 10 % 2 else -40)
            took.append((time.perf_counter() - t) * 1000)
            frames.add(json.dumps(s.get("frame")))
        middle, most = statistics.median(took), max(took)
        say(f"  {quiet}: {len(frames)} frames for {STEPS} steps, {middle:.1f} ms in the middle, {most:.0f} at most")
        if len(frames) < STEPS / 2 or middle > SLOW or most > STUCK:
            wrong.append("frames do not keep coming")
        ask(op="shortcut", key="1", shift=True)
        time.sleep(1)
        if pictures:
            picture = seen(ask(op="state")["window_id"], home / "seen")
        stolen |= front() == p.pid
        if stolen:
            wrong.append("it took the keyboard")
    except (OSError, ValueError, KeyError) as e:
        wrong.append(f"no answer: {type(e).__name__} {e}")
    finally:
        p.terminate()
        try:
            p.wait(10)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    return wrong, picture


def main():
    if sys.platform != "darwin":
        sys.exit("only a Mac can answer this")
    binary = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else ROOT / "target/release/napkin")
    allowed = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics").CGPreflightScreenCaptureAccess
    allowed.restype = ctypes.c_bool
    pictures = allowed()
    work = pathlib.Path(tempfile.mkdtemp(prefix="nq-", dir="/tmp"))  # Short: the path of a socket may have 104 bytes.
    try:
        wrong, behind = look(binary, "1", work, pictures)
        say("behind the others:", "; ".join(wrong) or "works")
        answer = "" if wrong else "1"
        if not pictures:
            say("transparent: not tried, this terminal may not take pictures of windows")
        elif len(set(behind)) < 50:
            say(f"transparent: not tried, the picture of the window behind the others has only {len(set(behind))} colours")
        else:
            wrong, clear = look(binary, "clear", work, True)
            off = statistics.mean(abs(x - y) for a, b in zip(behind, clear) for x, y in zip(a, b)) if len(clear) == len(behind) else 255
            if off > 4:
                wrong.append(f"its picture is not the window's: {len(set(clear))} colours, {off:.0f} of 255 off")
            say("transparent:", "; ".join(wrong) or "works")
            if not wrong:
                answer = "clear"
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(answer)


main()
