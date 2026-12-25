#!/usr/bin/env python3
"""Find slow frames in the live app while zooming.

Opens a deck in `napkin open`, drives its camera through the QA socket (NAPKIN_QA_SOCK) the
way a pinch does, and reports what every frame cost the thread that draws: zoom in from the
fit view, rest, pan, rest, zoom out, then three more zoom rounds. The first zoom-in is the one
that has to paint new textures, so a stall shows up there and not in the later rounds.

    python3 scripts/probe_zoom.py                      # examples/demo-deck
    python3 scripts/probe_zoom.py --deck ~/my-deck --zoom 6

A frame costs sync + textures + draw (milliseconds, from the app's own clock). Waiting for the
display is left out, so a cost under 8.3 ms means the frame fits a 120 Hz display. The window
opens for the length of the run; board data goes to a temporary directory, not into the deck.
"""

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--canvas", default=str(ROOT / "target/release/napkin"), help="canvas binary")
    ap.add_argument("--deck", default=str(ROOT / "examples/demo-deck"), help="folder of .html artboards")
    ap.add_argument("--zoom", type=float, default=6.0, help="camera zoom to reach (default: 6)")
    ap.add_argument("--port", type=int, default=4399, help="port for the app's embedded server")
    ap.add_argument("--json", help="write every frame to this file")
    args = ap.parse_args()
    # Whoever stops it finds no window left
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))

    # The name of a socket has room for 104 bytes on a Mac, and its temporary folders are deep down.
    work = Path(tempfile.mkdtemp(prefix="canvas-probe-", dir="/tmp"))
    sock_path = str(work / "qa.sock")
    app = subprocess.Popen(
        [args.canvas, "open", os.path.expanduser(args.deck), "--port", str(args.port), "--data-dir", str(work / "data")],
        env=dict(os.environ, NAPKIN_QA_SOCK=sock_path),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    def qa(command: dict) -> dict:
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(60)
            s.connect(sock_path)
            s.sendall((json.dumps(command) + "\n").encode())
            reply = b""
            while not reply.endswith(b"\n"):
                chunk = s.recv(1 << 20)
                if not chunk:
                    break
                reply += chunk
        return json.loads(reply)

    frames: list[dict] = []

    def step(phase: str, command: dict) -> dict:
        state = qa(command)
        frames.append({"phase": phase, "z": state["camera"]["z"], **(state.get("frame") or {})})
        return state

    try:
        for _ in range(120):
            if os.path.exists(sock_path):
                break
            time.sleep(0.5)
        # Loaded: the artboard count has stopped changing and nothing is being painted.
        count = -1
        for _ in range(120):
            time.sleep(1.0)
            state = qa({"op": "state"})
            now = sum(1 for c in state["cards"] if c["kind"] == "artboard")
            if now == count and now > 0 and not (state.get("frame") or {}).get("submitted"):
                break
            count = now
        for _ in range(20):
            state = qa({"op": "redraw"})
            time.sleep(0.05)
        vw, vh = state["viewport"]
        z0 = state["camera"]["z"]
        print(f"{count} artboards, window {vw:.0f}x{vh:.0f} at {state['scale_factor']}x, fit zoom {z0:.2f}")

        cards = [c["screen"] for c in state["cards"] if c["kind"] == "artboard"]
        middle = min(cards, key=lambda r: abs(r["x"] + r["w"] / 2 - vw / 2) + abs(r["y"] + r["h"] / 2 - vh / 2))
        x, y = middle["x"] + middle["w"] / 2, middle["y"] + middle["h"] / 2
        wheel = lambda dy: {"op": "wheel", "dx": 0, "dy": dy, "x": x, "y": y, "zoom": True}
        inward = -3 if qa(wheel(-3))["camera"]["z"] > z0 else 3

        def zoom(phase: str, target: float) -> None:
            going_in = target > frames[-1]["z"] if frames else True
            for _ in range(2000):
                z = step(phase, wheel(inward if going_in else -inward))["camera"]["z"]
                if (z >= target) if going_in else (z <= target):
                    return

        def rest(phase: str, n: int) -> None:
            time.sleep(0.4)
            for _ in range(n):
                step(phase, {"op": "redraw"})
                time.sleep(0.02)

        zoom("first zoom in", args.zoom)
        rest("rest", 40)
        for _ in range(80):
            step("pan", {"op": "wheel", "dx": 40, "dy": 12, "x": x, "y": y, "zoom": False})
        rest("rest after pan", 10)
        zoom("zoom out", z0 * 1.02)
        for _ in range(3):
            zoom("zoom in again", args.zoom)
            zoom("zoom out again", z0 * 1.02)
    finally:
        try:
            qa({"op": "quit"})
        except OSError:
            pass
        time.sleep(1)
        app.terminate()
        shutil.rmtree(work, ignore_errors=True)

    if args.json:
        Path(args.json).write_text(json.dumps(frames))

    cost = lambda f: f.get("syncMs", 0) + f.get("texturesMs", 0) + f.get("drawMs", 0)
    phases: dict[str, list[dict]] = {}
    for frame in frames:
        phases.setdefault(frame["phase"], []).append(frame)
    print(f"\n{'phase':16}{'frames':>7}{'mean':>7}{'p95':>7}{'max':>8}{'>8.3':>6}{'>16.7':>7}{'painted':>9}{'uploaded':>10}")
    for phase, group in phases.items():
        costs = sorted(cost(f) for f in group)
        print(
            f"{phase:16}{len(group):7d}{sum(costs) / len(costs):7.1f}{costs[int(0.95 * (len(costs) - 1))]:7.1f}"
            f"{costs[-1]:8.1f}{sum(c > 8.3 for c in costs):6d}{sum(c > 16.7 for c in costs):7d}"
            f"{sum(len(f.get('submitted') or []) + f.get('detailJobs', 0) for f in group):9d}"
            f"{sum(f.get('uploaded', 0) for f in group):10d}"
        )
    costs = sorted(cost(f) for f in frames)
    print(
        f"\n{len(costs)} frames: mean {sum(costs) / len(costs):.2f} ms, p99 {costs[int(0.99 * (len(costs) - 1))]:.1f} ms, "
        f"max {costs[-1]:.1f} ms; over 8.3 ms: {sum(c > 8.3 for c in costs)}, over 16.7 ms: {sum(c > 16.7 for c in costs)}"
    )


if __name__ == "__main__":
    main()
