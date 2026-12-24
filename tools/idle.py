#!/usr/bin/env python3
"""What napkin costs while nothing happens: CPU and wake-ups a second over a minute, on Linux and on a Mac.

    python3 -I tools/idle.py NAME=BINARY...                 servers of all binaries at once: alone, with a listener, with a waiting agent; and `mcp`
    python3 -I tools/idle.py --window NAME=BINARY...        Mac: each one's window in turn (it opens on the screen); leave the Mac alone meanwhile
    python3 -I tools/idle.py --pid PID...                   processes that run already

--seconds N (60), --settle N (15) before it counts. Uses a home, boards and ports of its own and ends what it started. On Linux a wake-up is a voluntary
switch of any thread; on a Mac what the system counts for the battery (`proc_pid_rusage`, no root needed), and `threads` the threads' switches.
There it also says the memory as Activity Monitor does (the physical footprint): at the end of the minute, and the most since the start."""
import argparse, ctypes, json, os, re, shutil, signal, socket, subprocess, sys, tempfile, time, urllib.request
MAC = sys.platform == "darwin"
ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
ap.add_argument("what", nargs="+"); ap.add_argument("--window", action="store_true"); ap.add_argument("--pid", action="store_true")
ap.add_argument("--seconds", type=float, default=60); ap.add_argument("--settle", type=float, default=15); a = ap.parse_args()
if a.window and not MAC: sys.exit("--window needs a Mac")

if MAC:
    lib = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
    class TB(ctypes.Structure): _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]
    tb = TB(); ctypes.CDLL(None).mach_timebase_info(ctypes.byref(tb))
    def look(pid):
        # rusage_info_v4 in u64: uuid 0-1, user, system, pkg_idle_wkups, interrupt_wkups, 9 phys_footprint, 30 lifetime_max_phys_footprint ; proc_taskinfo: six u64, then i32s, csw the ninth
        r = (ctypes.c_uint64 * 64)()
        if lib.proc_pid_rusage(pid, 4, ctypes.byref(r)): raise OSError(f"no process {pid}")
        t = (ctypes.c_uint8 * 96)(); n = lib.proc_pidinfo(pid, 4, ctypes.c_uint64(0), ctypes.byref(t), 96)
        csw = ctypes.cast(ctypes.byref(t, 48 + 8 * 4), ctypes.POINTER(ctypes.c_int32))[0] if n == 96 else 0
        return (r[2] + r[3]) * tb.numer / tb.denom / 1e9, {"wake-ups": r[4] + r[5], "threads": csw & 0xffffffff, "now": r[9] / 1048576, "most": r[30] / 1048576}
else:
    def look(pid):
        v = {}
        for t in os.listdir(f"/proc/{pid}/task"):
            try: v[t] = int(re.search(r"\nvoluntary_ctxt_switches:\s*(\d+)", open(f"/proc/{pid}/task/{t}/status").read())[1])
            except OSError: pass
        f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK"), v

def minute(pids):
    A = [look(p) for p in pids]; t = time.monotonic(); time.sleep(a.seconds); B = [look(p) for p in pids]; t = time.monotonic() - t; out = []
    for (c0, v0), (c1, v1) in zip(A, B):
        d = {k: (n - v0.get(k, 0)) / t for k, n in v1.items()}
        out.append(f"cpu {(c1 - c0) / t * 100:5.2f}%  " + (f"wake-ups/s {d['wake-ups']:6.1f}  threads' switches/s {d['threads']:6.1f}  footprint {v1['now']:4.0f} MB, at most {v1['most']:4.0f}" if MAC else f"wake-ups/s {sum(d.values()):6.1f}"))
    return out

if a.pid:
    for p, l in zip(a.what, minute([int(p) for p in a.what])): print(f"{p:>8}  {l}")
    sys.exit()
bins = [w.split("=", 1) for w in a.what]; S = tempfile.mkdtemp(prefix="napkin-idle-"); P = []; socks = []
deck = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "examples", "demo-deck")
def free():
    with socket.socket() as s: s.bind(("127.0.0.1", 0)); return s.getsockname()[1]
def start(*c, home, **k):
    p = subprocess.Popen(c, env=dict(os.environ, HOME=home, NAPKIN_HOME=home + "/nh"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True, **k); P.append(p); return p
def up(port):
    for _ in range(300):
        try: return urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=5).read()
        except OSError: time.sleep(.1)
    raise SystemExit(f"nobody answers on port {port}")
def show(title, names, lines):
    print(title)
    for n, l in zip(names, lines): print(f"  {n:10}  {l}", flush=True)
def end():
    for p in P:
        if p.poll() is None:
            p.terminate()
            try: p.wait(5)
            except subprocess.TimeoutExpired: p.kill(); p.wait()
    P.clear()
try:
    if a.window:
        for n, b in bins:
            h = f"{S}/{n}"; shutil.copytree(deck, h + "/deck"); port = free(); p = start(os.path.abspath(b), "open", h + "/deck", "--port", str(port), home=h); up(port); time.sleep(a.settle)
            show("window with a board, untouched", [n], minute([p.pid])); end()
    else:
        ports, pids, names = [], [], [n for n, _ in bins]
        for n, b in bins:
            h = f"{S}/{n}"; shutil.copytree(deck, h + "/deck"); ports.append(free()); pids.append(start(os.path.abspath(b), "serve", h + "/deck", "--port", str(ports[-1]), home=h).pid); up(ports[-1])
        time.sleep(a.settle); show("server alone", names, minute(pids))
        for q in ports:
            c = socket.create_connection(("127.0.0.1", q)); c.sendall(b"GET /api/events HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n"); socks.append(c)
        time.sleep(3); show("server with a listener", names, minute(pids))
        for c in socks: c.close()
        socks.clear(); m = []
        for (n, b), q in zip(bins, ports): m.append(start(os.path.abspath(b), "mcp", "--url", f"http://127.0.0.1:{q}", home=f"{S}/{n}", stdin=subprocess.PIPE))
        def say(p, **o): p.stdin.write((json.dumps(dict(o, jsonrpc="2.0")) + "\n").encode()); p.stdin.flush()
        for p in m:
            say(p, id=1, method="initialize", params={"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "idle", "version": "1"}}); say(p, method="notifications/initialized")
        time.sleep(3); show("mcp, nothing asked", names, minute([p.pid for p in m]))
        for p in m: say(p, id=2, method="tools/call", params={"name": "events_wait", "arguments": {"seconds": 240}})
        time.sleep(3); L = minute(pids + [p.pid for p in m]); show("server with an agent that waits", names, L[:len(bins)]); show("its mcp", names, L[len(bins):])
finally:
    for c in socks: c.close()
    end(); shutil.rmtree(S, ignore_errors=True)
