#!/usr/bin/env python3
"""Tests chrome_guard.py with a program that behaves as badly as Chrome can: python3 tools/chrome_guard_test.py"""
import os, pathlib, signal, subprocess, sys, tempfile, time

BAD = r"""#!%s
import os, signal, subprocess, sys, time
how = [a for a in sys.argv if a.startswith("how=")][0][4:]
signal.signal(signal.SIGTERM, signal.SIG_IGN)
helper = "import signal,time;signal.signal(signal.SIGTERM,signal.SIG_IGN);x=b'x'*%%d;print('up',flush=True);time.sleep(60)"
if "print" in how:
    print("said"); sys.exit()
# In a group of its own, as Chrome's helpers can be.
p = subprocess.Popen([sys.executable, "-c", helper %% ((150 if "big" in how else 1) << 20), "helper-" + sys.argv[1]], start_new_session=True, stdout=subprocess.PIPE)
p.stdout.readline()
time.sleep(60)
"""


def left(word):
    return [l for l in subprocess.run(["ps", "-axo", "pid=,args="], capture_output=True, text=True).stdout.splitlines() if word in l]


def main():
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="guard-test-"))
    bad = tmp / "bad"
    bad.write_text(BAD % sys.executable)
    bad.chmod(0o755)
    os.environ["CHROME"] = str(bad)
    here = pathlib.Path(__file__).resolve().parent
    sys.path.insert(0, str(here))
    import chrome_guard as g

    assert g.run("test", ["how=print"], seconds=20).stdout == "said\n"
    began = time.time()
    try:
        g.run("test", ["how=big"], seconds=30, most=100)
        raise SystemExit("nobody stopped it")
    except g.TooMuchMemory as e:
        print("ok: stopped,", e)
    assert time.time() - began < 10 and not left(str(tmp)) and not left(f"{g.MARK}test-{os.getpid()}-")

    try:
        g.run("test", ["how=sleep"], seconds=1)
        raise SystemExit("no time limit")
    except subprocess.TimeoutExpired:
        print("ok: time limit")
    assert not left(f"{g.MARK}test-{os.getpid()}-"), left(f"{g.MARK}test-")

    # The script itself is killed: Chrome goes too, and its folder with the next start.
    code = f"import sys,time;sys.path.insert(0,{str(here)!r});import chrome_guard as g;c=g.Chrome('gone',['how=sleep']);print(c.dir,flush=True);time.sleep(60)"
    p = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, text=True)
    folder = p.stdout.readline().strip()
    # One that still runs is left alone.
    g.end_leftovers()
    time.sleep(1.5)
    assert left(folder) and pathlib.Path(folder).exists()
    p.send_signal(signal.SIGKILL)
    p.wait()
    time.sleep(2)
    assert not left(folder), left(folder)
    g.end_leftovers()
    assert not pathlib.Path(folder).exists()
    print("ok: nothing outlives its script")


if __name__ == "__main__":
    main()
