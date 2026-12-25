#!/usr/bin/env python3
"""Whether a server that runs for days stops growing: python3 -I tools/server_mem.py NAPKIN [FOLDER] [ROUNDS]

Takes a screenshot of every page in FOLDER (examples/demo-deck) eight at a time, in each round at a size it has not had, and
reads the memory only the server has. PASS when the last third of the rounds needs no more than the middle third and a tenth,
and the most is under 150 MB on macOS or 300 on Linux: that is what twenty heavy pages need and some room. Any folder works."""
import concurrent.futures as cf, ctypes, json, os, re, shutil, socket, statistics as st, subprocess, sys, tempfile, time, urllib.request
MAC = sys.platform == "darwin"
MOST = 150 if MAC else 300


def held(pid):
    """MB: the footprint on macOS, private dirty pages on Linux."""
    if MAC:
        r = (ctypes.c_uint64 * 64)()
        ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage(pid, 4, ctypes.byref(r))
        return r[9] / 1048576
    with open(f"/proc/{pid}/smaps_rollup") as f:
        return int(re.search(r"^Private_Dirty:\s+(\d+)", f.read(), re.M)[1]) / 1024


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    napkin = os.path.abspath(sys.argv[1])
    folder = os.path.abspath(sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(__file__), "../examples/demo-deck"))
    rounds = max(int(sys.argv[3]) if len(sys.argv) > 3 else 60, 6)
    home = tempfile.mkdtemp(prefix="napkin-mem-", dir="/dev/shm/napkin" if os.path.isdir("/dev/shm/napkin") else None)
    server = None
    try:
        shutil.copytree(folder, home + "/board", ignore=shutil.ignore_patterns(".canvas-data"))
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = {k: v for k, v in os.environ.items() if not k.startswith("NAPKIN_")} | {"HOME": home, "NAPKIN_HOME": home + "/.napkin"}
        server = subprocess.Popen([napkin, "serve", home + "/board", "--port", str(port)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def call(op, **body):
            q = urllib.request.Request(f"http://127.0.0.1:{port}/api/{op}", json.dumps(body).encode(), {"content-type": "application/json"})
            with urllib.request.urlopen(q, timeout=60) as r:
                return r.read()

        for _ in range(100):
            try:
                call("artboard.list")
                break
            except OSError:
                time.sleep(.1)
        pages = [p for p in sorted(os.listdir(home + "/board")) if p.endswith(".html") and not p.startswith(".")]
        if not pages:
            sys.exit(f"no pages in {folder}")
        pages = (pages * 8)[:max(len(pages), 8)]
        seen, start = [], time.time()
        with cf.ThreadPoolExecutor(8) as many:
            for k in range(rounds):
                scale = 1 + k * 47 % rounds * .36 / rounds + k * 1e-5
                list(many.map(lambda p: call("artboard.shot", cardId=p, scale=scale), pages))
                seen.append(held(server.pid))
        took = time.time() - start
        time.sleep(12)
        rest = held(server.pid)
        third = rounds // 3
        before, after = st.median(seen[third:2 * third]), st.median(seen[2 * third:])
        ok = after <= before * 1.1 + 5 and max(seen) <= MOST
        print(f"{'PASS' if ok else 'FAIL'} {rounds} rounds of {len(pages)} shots in {took:.0f} s: at most {max(seen):.0f} MB ({MOST} allowed), middle third {before:.0f}, last third {after:.0f}, at rest {rest:.0f}")
        return 0 if ok else 1
    finally:
        if server:
            server.kill()
            server.wait()
        shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
