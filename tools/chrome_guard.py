"""Starts Chrome so that it cannot take the machine with it. Every script here that starts Chrome does it through this file.

A page can make Chrome ask for more memory than there is, and then the system ends programs that have nothing to do with
it. So a small process of its own watches each Chrome, and stays when the script that asked for it is killed. It ends
Chrome with all its helpers
- when they hold more than CHROME_MEMORY_MB together (3072 unless the environment says otherwise),
- when the script is gone.

    with Chrome("pages", args) as chrome:          # args without the program and the profile
        ...                                        # chrome.dir is a folder of its own, chrome.process the Popen
    r = run("boxes", args, seconds=90)             # like subprocess.run, with text and output captured

`run` raises TooMuchMemory or subprocess.TimeoutExpired."""
import os, pathlib, re, shutil, signal, subprocess, sys, tempfile, time

PROGRAM = os.environ.get("CHROME", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
MOST_MB = int(os.environ.get("CHROME_MEMORY_MB", 3072))
MARK = "chrome-held-"


class TooMuchMemory(Exception):
    pass


def table():
    """[pid, parent, group, memory in kB, command] of everything that runs."""
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,pgid=,rss=,args="], capture_output=True, text=True, errors="replace").stdout
    rows = [l.split(None, 4) for l in out.splitlines()]
    return [[*map(int, r[:4]), r[4]] for r in rows if len(r) == 5]


def family(root):
    """The processes of a group, and all they started, whatever group that is in: (pids, MB)."""
    rows = table()
    found = {r[0] for r in rows if r[2] == root or r[0] == root}
    while True:
        more = {r[0] for r in rows if r[1] in found} - found
        if not more:
            return found, sum(r[3] for r in rows if r[0] in found) // 1024
        found |= more


def end(pids):
    for pid in pids:
        if pid not in (0, 1, os.getpid()):
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass


def end_family(root):
    # Twice: a helper may have been on its way.
    for _ in range(2):
        end(family(root)[0])


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    return True


def end_leftovers():
    """Chromes and folders of scripts that are gone. Those of scripts that still run are left alone."""
    for pid, _, group, _, args in table():
        m = re.search(rf"--user-data-dir=\S*/{MARK}\w+-(\d+)-", args)
        if m and not alive(int(m[1])):
            end({pid} | (family(group)[0] if group == pid else set()))
    for d in pathlib.Path(tempfile.gettempdir()).glob(f"{MARK}*"):
        m = re.match(rf"{MARK}\w+-(\d+)-", d.name)
        if m and not alive(int(m[1])):
            shutil.rmtree(d, ignore_errors=True)


def watch(root, every=0.5, most=None):
    """Starts the watcher of a process that leads a group. When it ends, its output says why: `memory MB` or nothing."""
    return subprocess.Popen([sys.executable, "-I", os.path.abspath(__file__), str(root), str(os.getpid()), str(most or MOST_MB), str(every)],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True)


class Chrome:
    def __init__(self, name, args, most=None, **popen):
        end_leftovers()
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix=f"{MARK}{name}-{os.getpid()}-"))
        self.memory = None
        popen = {"stdin": subprocess.DEVNULL, "stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL} | popen
        self.process = subprocess.Popen([PROGRAM, f"--user-data-dir={self.dir}/profile", *map(str, args)], start_new_session=True, **popen)
        self.watcher = watch(self.process.pid, most=most)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop()

    def too_much(self):
        """The MB at which it was stopped, or None."""
        if self.memory is None and self.watcher.poll() is not None:
            said = self.watcher.stdout.read().split()
            self.memory = int(said[1]) if said[:1] == ["memory"] else 0
        return self.memory or None

    def stop(self, seconds=3):
        """Lets Chrome leave for some seconds, then ends what is left of it."""
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(seconds)
            except subprocess.TimeoutExpired:
                pass
        end_family(self.process.pid)
        self.process.wait()
        try:
            self.watcher.wait(5)
        except subprocess.TimeoutExpired:
            self.watcher.kill()
            self.watcher.wait()
        self.too_much()
        self.watcher.stdout.close()
        # Helpers that left the family still name the folder.
        end({r[0] for r in table() if str(self.dir) in r[4]})
        shutil.rmtree(self.dir, ignore_errors=True)


def run(name, args, seconds=90, most=None):
    with Chrome(name, args, most=most, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace") as c:
        try:
            out, err = c.process.communicate(timeout=seconds)
        except subprocess.TimeoutExpired:
            if c.too_much():
                raise TooMuchMemory(f"Chrome took {c.too_much()} MB") from None
            raise
        # The watcher may be a moment behind the end it made.
        if c.process.returncode == -signal.SIGKILL:
            time.sleep(0.3)
        if c.too_much():
            raise TooMuchMemory(f"Chrome took {c.too_much()} MB")
        return subprocess.CompletedProcess(args, c.process.returncode, out, err)


def main():
    root, owner, most, every = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
    while True:
        found, mb = family(root)
        if not found:
            return
        if mb > most:
            print("memory", mb, flush=True)
            return end_family(root)
        if os.getppid() != owner:
            return end_family(root)
        time.sleep(every)


if __name__ == "__main__":
    main()
