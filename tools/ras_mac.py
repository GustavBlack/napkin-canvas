#!/usr/bin/env python3
"""ras_mac.py [MINUTES]: does `ras` draw on a Mac as Skia does? It has been the default there since it passed this. Run it as `python3 -I tools/ras_mac.py` in the repository.

What only a Mac can tell: emoji, letters and pages against Skia with CoreText, speed, memory, the package tests with NAPKIN_RASTER=blood, and WPT where
it is, and the window: that opens four times and then sixteen times for some seconds, five minutes in all, quietly where NAPKIN_QA_QUIET says how (tools/quiet_window.py). It runs only where
that is set, on GitHub or with WINDOW=1; PART=window, waits, server, emoji or speed does nothing else. All of it stays under 3 GB (the compiler under 5) and MINUTES (15 at first) and leaves nothing running. A line PASS or FAIL for each
part, at the end VERDICT: PASS only if none failed. Raw numbers, pictures of the worst and crash reports are in $OUT, else .scratch/mac-check.
Works the same on GitHub's Mac: main/ghmac 12 'python3 -I tools/ras_mac.py 11'. What is not there (WPT, the test pages) is named as SKIP."""
import concurrent.futures as cf, ctypes, glob, gzip, json, operator, os, random, re, shutil, signal, socket, statistics, struct, subprocess, sys, threading, time, zlib
os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')); MAC = sys.platform == 'darwin'; MAIN = '../../main'
if len(sys.argv) > 1 and not sys.argv[1].isdigit(): sys.exit(__doc__)
if MAC and os.path.exists(MAIN + '/slot') and not os.environ.get('NAPKIN_SLOT'): os.execv(MAIN + '/slot', [MAIN + '/slot', sys.executable, '-I', 'tools/ras_mac.py', *sys.argv[1:]])
MOST = 3072; T0 = time.time(); END = T0 + 60 * int(sys.argv[1] if len(sys.argv) > 1 else 15)
if not os.environ.get('RAS_MAC'):  # The watcher: all of it is one process group, which ends as a whole
    p = subprocess.Popen([sys.executable, '-I', 'tools/ras_mac.py', *sys.argv[1:]], start_new_session=True, env={**os.environ, 'RAS_MAC': '1'}); why = None; high = 0
    def end(*_):
        try: os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError): pass
    def stop(*_): end(); sys.exit(143)
    signal.signal(signal.SIGTERM, stop); signal.signal(signal.SIGINT, stop)
    while p.poll() is None and not why:
        o = [l.split(None, 2) for l in subprocess.run(['ps', '-axo', 'pgid=,rss=,command='], capture_output=True, text=True, errors='replace').stdout.splitlines()]
        mine = sorted(((int(l[1]) // 1024, l[2][:90]) for l in o if len(l) == 3 and l[0] == str(p.pid)), reverse=True); used = sum(x[0] for x in mine); high = max(high, used)
        if used > (5120 if any('blood build' in x[1] or '/ld' in x[1] for x in mine) else MOST): why = 'over %d MB, most of it %s' % (MOST, mine[:4])
        if time.time() > END + 20: why = 'over its time'
        time.sleep(.3)
    end(); p.wait(); print('at most %d MB in use at once, %.0f s' % (high, time.time() - T0))
    if why: print('VERDICT: FAIL, stopped by the watcher:', why)
    sys.exit(1 if why else p.returncode)

OUT = os.path.abspath(os.environ.get('OUT') or '.scratch/mac-check'); BIN = '.scratch/mac-bin'
for d in (OUT, BIN): shutil.rmtree(d, ignore_errors=True) if d != os.path.abspath(os.environ.get('OUT') or '') else None; os.makedirs(d, exist_ok=True)
os.environ['PATH'] = os.path.expanduser('~/.blood/bin:') + os.environ['PATH']; os.environ['BLOOD_DEV_JIT'] = '0'
R, N = BIN + '/rascmp-mac', BIN + '/napkin-mac'; C = min(4, os.cpu_count() or 1); failed = []; skipped = []
def say(*a): print('%5.0f' % (time.time() - T0), *a, flush=True)
def part(ok, name, text): print('PASS ' if ok else 'FAIL ', name + ':', text, '[%.0f s]' % (time.time() - T0), flush=True); None if ok else failed.append(name)
def left(): return END - time.time()
def own(pid):
    """MB of a process by macOS's own count (physical footprint, without shared pages of the system): now, and the most ever. Also of one that has ended,
    until it is waited for. Elsewhere what is resident."""
    if not MAC: m = dict(re.findall(r'^(VmRSS|VmHWM):\s+(\d+)', open('/proc/%d/status' % pid).read(), re.M)); return int(m.get('VmRSS', 0)) >> 10, int(m.get('VmHWM', 0)) >> 10
    r = (ctypes.c_uint64 * 64)()  # rusage_info_v4: 9 is ri_phys_footprint, 30 ri_lifetime_max_phys_footprint
    return (r[9] >> 20, r[30] >> 20) if MAC and ctypes.CDLL('/usr/lib/libproc.dylib').proc_pid_rusage(pid, 4, ctypes.byref(r)) == 0 else (0, 0)
def run(a, t, keep=None, **e):
    """Exit code, output, errors, seconds, MB resident at most, MB of `own` at most. A negative code is the signal that ended it, 'limit' our own time limit."""
    s = time.time(); f = open(keep or os.path.join(BIN, 'out-%d-%d' % (threading.get_ident(), int(s * 1e6))), 'w+'); g = open(f.name + '.err', 'w+'); late = []
    p = subprocess.Popen(a, stdout=f, stderr=g, stdin=subprocess.DEVNULL, env={**os.environ, **e})
    def kill(): late.append(1); p.kill()
    k = threading.Timer(max(1, min(t, left())), kill); k.start(); os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOWAIT); mb = own(p.pid)[1]; _, st, u = os.wait4(p.pid, 0); k.cancel(); p.returncode = os.waitstatus_to_exitcode(st)
    f.seek(0); g.seek(0); o, x = f.read(), g.read(); f.close(); g.close()
    for q in [f.name + '.err'] * (not x or not keep) + [f.name] * (not keep): os.remove(q)
    return 'limit' if late else p.returncode, o, x, time.time() - s, u.ru_maxrss >> (20 if MAC else 10), mb
def how(r): return {'limit': 'ended by OUR time limit'}.get(r[0]) or ('ended by signal %s' % signal.Signals(-r[0]).name if r[0] < 0 else 'exit code %d' % r[0]) + ' after %.1f s, %d MB' % (r[3], r[4]) + ' (%d its own)' % r[5] * MAC
def reports(name):  # What macOS wrote down about a crash
    if not MAC: return []
    for _ in range(20):
        l = [f for f in glob.glob(os.path.expanduser('~/Library/Logs/DiagnosticReports/*.ips')) if os.path.getmtime(f) > T0 and os.path.basename(f).startswith(name)]
        if l: break
        time.sleep(1)
    for f in l: shutil.copy(f, OUT)
    return [os.path.basename(f) for f in l]

if shutil.disk_usage('.').free < 1500 << 20: print('VERDICT: FAIL, less than 1.5 GB of disk is free, nothing was run'); sys.exit(1)
if MAC: say(run(['sw_vers', '-productVersion'], 9)[1].strip(), run(['sysctl', '-n', 'machdep.cpu.brand_string'], 9)[1].strip(), '%d cores' % os.cpu_count(), run(['git', 'log', '-1', '--format=%h %s'], 9)[1].strip())
# With BASH_ENV and the like out of the way the build needs nothing but the Skia libraries
run(['bash', 'scripts/native.sh'], 300)
def build(pkg, to): r = run(['blood', 'build', '--release', pkg, '-o', to], 400); return os.path.exists(to), (r[1] + r[2]).strip()[-300:]
def verdict():
    shutil.rmtree(BIN, ignore_errors=True)
    for s in skipped: print('SKIP  ', s)
    print('VERDICT:', 'FAIL: ' + ', '.join(dict.fromkeys(failed)) if failed else 'PASS' + (' without ' + ' and '.join(skipped) if skipped else '')); sys.exit(bool(failed))

# The window. Metal draws its frames either way; the pictures of artboards, the letters, the shadows and SVG cards in them come from Skia or from `ras`.
# The same board at the same places, four times: Skia, ras, ras, Skia. Of times and memory the better of two counts, on both sides.
PAGE = """<!doctype html><meta charset=utf-8><style>body{margin:0;width:1920px;height:1080px;background:#f4f1ea;font-family:Helvetica,Arial;overflow:hidden}
div{position:absolute}.c{background:#fff;border-radius:24px;box-shadow:0 24px 60px rgba(0,0,0,.28),0 2px 6px rgba(0,0,0,.2)}</style>
<div style="left:60px;top:10px;font:700 300px Georgia">Huge Rag</div><div class=c style="left:80px;top:400px;width:420px;height:260px"></div>
<div class=c style="left:560px;top:400px;width:420px;height:260px;border-radius:130px"></div><img src=photo.jpg style="position:absolute;left:1040px;top:400px;width:800px;height:500px">
<img src=card.svg style="position:absolute;left:600px;top:700px;width:340px;height:210px"><div style="left:110px;top:450px;font-size:64px">&#128512;&#127881;&#10084;&#65039;&#128640;</div>
<div style="left:110px;top:560px;font-size:18px">&#128077; ok &#128293; 24 px &#127757; &#9989;</div>
<div style="left:80px;top:700px;width:460px;font-size:9px;line-height:12px">""" + 'Small letters stay readable: The quick brown fox jumps over the lazy dog, 0123456789. ' * 12 + '</div>'
SVG = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 340 210"><defs><linearGradient id="g" x2="1" y2="1"><stop stop-color="#0a84ff"/><stop offset="1" stop-color="#ff375f"/></linearGradient>
<filter id="f" x="-20%" y="-20%" width="140%" height="140%"><feGaussianBlur stdDeviation="6"/></filter></defs><rect x="20" y="24" width="300" height="170" rx="28" opacity=".4" filter="url(#f)"/>
<rect x="16" y="14" width="300" height="170" rx="28" fill="url(#g)"/><circle cx="90" cy="100" r="46" fill="none" stroke="#fff" stroke-width="9"/><path d="M160 140l40-80 34 50 26-30 34 60z" fill="#fff"/></svg>"""
def photo(to):  # Slopes and noise, as in a photo. Python writes a PNG, macOS makes a JPEG of it
    n = random.Random(7); w, h = 1200, 750; rows = []
    for y in range(h): rows.append(b'\0' + bytes(min(255, max(0, v)) for x in range(w) for q in (n.randrange(-9, 10),) for v in (x * 200 // w + 30 + q, y * 220 // h + 20 + q, 160 - (x + y) * 120 // (w + h) + q)))
    def chunk(k, d): return struct.pack('>I', len(d)) + k + d + struct.pack('>I', zlib.crc32(k + d))
    png = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(b''.join(rows), 1)) + chunk(b'IEND', b''); open(to + '.png', 'wb').write(png)
    subprocess.run(['sips', '-s', 'format', 'jpeg', to + '.png', '--out', to], capture_output=True, timeout=30)
    if not os.path.exists(to): shutil.copy(to + '.png', to)
    os.remove(to + '.png')
def pixels(f):
    """Width, height, bytes per pixel and rows of a picture macOS took; none when there is none."""
    subprocess.run(['sips', '-s', 'format', 'bmp', f, '--out', f + '.bmp'], capture_output=True, timeout=30)
    if not os.path.exists(f + '.bmp'): return None
    b = open(f + '.bmp', 'rb').read(); os.remove(f + '.bmp'); at, w, h, n = struct.unpack('<I', b[10:14])[0], *struct.unpack('<ii', b[18:26]), b[28] // 8; line = (w * n + 3) // 4 * 4
    return w, abs(h), n, [b[at + y * line:at + y * line + w * n] for y in range(abs(h))]
def apart(a, b):
    """Per cent of the pixels off by more than 32 and by more than 8, and the most; none when the sizes differ."""
    if a[:3] != b[:3]: return None
    w, h, n = a[:3]; much = some = most = 0
    for p, q in zip(a[3], b[3]):
        if p == q: continue
        d = bytes(map(abs, map(operator.sub, p, q))); d = list(map(max, d[::n], d[1::n], d[2::n])); m = max(d); most = max(most, m)
        if m > 8: some += sum(v > 8 for v in d); much += sum(v > 32 for v in d)
    return 100 * much / w / h, 100 * some / w / h, most
class Gone(Exception): pass
class Window:
    """The program with a window, asked over NAPKIN_QA_SOCK. It is gone after `until`."""
    def __init__(w, d, r, until):
        w.d, w.until, w.wait, w.cpu = d, until, 0, False; w.log = open(OUT + '/window-%s.txt' % r, 'a'); shutil.rmtree(d + '/deck', ignore_errors=True); shutil.rmtree(d + '/home', ignore_errors=True); shutil.copytree(d + '/board', d + '/deck'); os.makedirs(d + '/home/.napkin')
        w.p = subprocess.Popen([N, 'open', d + '/deck', '--port', '4571', '--dark'], stdout=w.log, stderr=w.log, env={**os.environ, 'NAPKIN_RASTER': r, 'HOME': d + '/home', 'NAPKIN_HOME': d + '/home/.napkin', 'NAPKIN_QA_SOCK': d + '/qa'})
        try: w.till(lambda s: True, 20, 'its first answer')
        except Gone: w.close(); raise
    def close(w):
        w.p.terminate()
        try: w.p.wait(8)
        except subprocess.TimeoutExpired: w.p.kill(); w.p.wait()
        w.log.close()
    def ask(w, **c):
        if time.time() > w.until: raise Gone('no time left')
        try:
            with socket.socket(socket.AF_UNIX) as s:
                s.settimeout(max(1, min(15, w.until - time.time()))); s.connect(w.d + '/qa'); s.sendall(json.dumps(c).encode() + b'\n'); b = b''
                while not b.endswith(b'\n'):
                    x = s.recv(1 << 20)
                    if not x: raise OSError('it hung up')
                    b += x
        except OSError as x:
            if w.p.poll() is not None: raise Gone('it ended with %s at %s; reports: %s; it said: %s' % (w.p.returncode, c, reports('napkin-mac') if w.p.returncode < 0 else [], ' '.join(open(w.log.name).read().split())[-300:]))
            raise x if c == {'op': 'state'} else Gone('no answer to %s: %s' % (c, x))
        a = json.loads(b); f = a.get('frame') or {}; w.wait = max(w.wait, f.get('longestWaitMs', 0)); w.cpu |= f.get('byCpu', False)
        if not a.get('ok'): raise Gone('%s refused: %s' % (c, a.get('error')))
        return a
    def till(w, good, most, what):
        """Asks until `good` holds three times running."""
        end = time.time() + most; n = 0
        while time.time() < end:
            try: s = w.ask(op='state'); n = n + 1 if good(s) else 0
            except OSError: n = 0
            if n == 3: return s
            time.sleep(.1)
        raise Gone('waited %d s for %s' % (most, what))
    def calm(w): w.till(lambda s: s.get('screen') == 'board' and s['frame']['pending'] == 0 and not s['frame']['submitted'] and not s.get('toast'), 25, 'the pictures of its artboards'); time.sleep(1); return w.ask(op='state')
    def picture(w, s, to): subprocess.run(['screencapture', '-x', '-o', '-l', str(s['window_id']), to], capture_output=True, timeout=30); return to
def home(w, shots, at):
    w.ask(op='shortcut', key='o', primary=True); s = w.till(lambda s: s.get('screen') == 'home' and s['boards'] and all(b['picture'] == 'ready' for b in s['boards']), 20, 'the home screen with its previews'); time.sleep(1); shots['home'] = w.picture(w.ask(op='state'), at + 'home.png')
    w.ask(op='click_hud', id='home:back'); w.till(lambda s: s.get('screen') == 'board', 10, 'the way back to the board')
def visit(d, r, turn, until, short=False):
    """Pictures of three places, milliseconds of 600 frames, the longest wait for an artboard's picture, MB at rest. `short`: how long each picture took."""
    w = Window(d, r, until); at = OUT + '/window-%s-%d-' % (r, turn); shots = {}
    try:
        w.calm()
        # Home first: a minute after opening, the board there says so in words
        if not short: home(w, shots, at)
        w.ask(op='shortcut', key='1', shift=True); s = w.calm(); shots['whole'] = None if short else w.picture(s, at + 'whole.png')
        for _ in range(60):
            s = w.ask(op='state'); c = next(c for c in s['cards'] if (c.get('html_path') or '').endswith('05-window.html'))['screen']
            if c['w'] >= 1.6 * s['viewport'][0]: break
            w.ask(op='wheel', x=c['x'] + c['w'] * .45, y=c['y'] + c['h'] * .5, dy=30, zoom=True)
        else: raise Gone('the wheel does not zoom')
        s = w.calm()
        if short: return s['frame']['waits']
        shots['near'] = w.picture(s, at + 'near.png'); w.ask(op='shortcut', key='1', shift=True); w.calm(); took = []
        for i in range(600): f = w.ask(op='wheel', x=700, y=400, dx=0, dy=40 if i // 10 % 2 else -40, zoom=i % 40 < 20)['frame']; took.append(f['syncMs'] + f['texturesMs'] + f['drawMs'])
        w.ask(op='shortcut', key='1', shift=True); w.calm(); time.sleep(12); took.sort(); return shots, statistics.median(took), took[593], w.wait, own(w.p.pid)[0], w.cpu
    finally: w.close()
def make_board(d):
    # One board for all, made by the server at the place where the window finds it
    shutil.copytree('examples/demo-deck', d + '/deck'); open(d + '/deck/05-window.html', 'w').write(PAGE); open(d + '/deck/card.svg', 'w').write(SVG); photo(d + '/deck/photo.jpg'); e = {**os.environ, 'HOME': d, 'NAPKIN_HOME': d + '/.napkin', 'NAPKIN_RASTER': 'skia'}
    p = subprocess.Popen([N, 'serve', d + '/deck', '--port', '4571'], env=e, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    def call(op, **a): return subprocess.run([N, 'api', op, json.dumps(a), '--url', 'http://127.0.0.1:4571'], env=e, capture_output=True, text=True, timeout=30)
    try:
        for _ in range(100):
            if call('artboard.list').returncode == 0: break
            time.sleep(.1)
        for a in (dict(kind='image', image='card.svg', title='An SVG card', w=680, h=420), dict(kind='image', image='photo.jpg', title='A photo', w=800, h=500), dict(kind='note', text='\U0001F680 Notes have emoji \U0001F389 and letters of the board')):
            x = call('card.add', **a)
            if x.returncode: raise Gone('card.add: ' + (x.stdout + x.stderr)[:200])
    finally: p.terminate(); p.wait(10)
    shutil.move(d + '/deck', d + '/board')
WINDOWS = 8
def waits(most=420):
    """The longest wait alone, by the middle of eight windows of each, in turns: it is one single maximum in a window, and the same Skia had 50 and 79 ms."""
    if MAC and not os.environ.get('NAPKIN_QA_QUIET') and not os.environ.get('GITHUB_ACTIONS'): return skipped.append('the waits: sixteen windows, only with NAPKIN_QA_QUIET')
    until = min(END - 5, time.time() + most); d = '/tmp/rw-%d' % os.getpid(); got = {'skia': [], 'blood': []}
    try:
        make_board(d)
        for k in range(2 * WINDOWS): r = 'blood' if k % 4 in (1, 2) else 'skia'; got[r].append(visit(d, r, k, until, True))
    except (Gone, OSError, KeyError, ValueError, StopIteration, subprocess.SubprocessError) as x: part(False, 'waits', '%s %s' % (type(x).__name__, x)); return
    finally: shutil.rmtree(d, ignore_errors=True)
    json.dump(got, open(OUT + '/waits.json', 'w')); full = lambda x: x['queueMs'] + x['paintMs'] + x['moveMs'] + x['frameMs']; long = {r: sorted(max(map(full, v)) for v in got[r]) for r in got}
    for r in got:
        say('longest wait in each window with %s, ms: %s' % ('Skia' if r == 'skia' else 'ras', ' '.join('%.0f' % x for x in long[r])))
    each = {}
    for r in got:
        for v in got[r]:
            for x in v: each.setdefault((x['id'][-24:], x['w'], x['h']), {}).setdefault(r, []).append(x)
    for k, v in sorted(each.items(), key=lambda q: -max(statistics.median(map(full, l)) for l in q[1].values())): say('  %-24s %4d x %4d ' % k, '  '.join('%s %d times: queue %.1f paint %.1f move %.1f frame %.1f' % ('Skia' if r == 'skia' else 'ras', len(v[r]), *(statistics.median(x[n] for x in v[r]) for n in ('queueMs', 'paintMs', 'moveMs', 'frameMs'))) for r in ('skia', 'blood') if r in v))
    a, b = (statistics.median(long[r]) for r in ('skia', 'blood')); part(b <= 1.1 * a, 'waits', 'longest wait for a picture, middle of %d windows: Skia %.0f ms (%.0f to %.0f), ras %.0f (%.0f to %.0f): %.2f times (1.1 at most)' % (WINDOWS, a, long['skia'][0], long['skia'][-1], b, long['blood'][0], long['blood'][-1], b / a))
def window(most=360):
    if not (os.environ.get('FAKE_WINDOW') or MAC and ('NAPKIN_QA_QUIET' in os.environ or os.environ.get('GITHUB_ACTIONS') or os.environ.get('WINDOW'))): return skipped.append('the window (WINDOW=1 opens it, in front unless NAPKIN_QA_QUIET says how)')
    until = min(END - 5, time.time() + most); d = '/tmp/rw-%d' % os.getpid(); got = {'skia': [], 'blood': []}; r = 'the board'
    try:
        make_board(d); long = 0
        for r in ('skia', 'blood', 'blood', 'skia'):
            if long and until - time.time() < long + 5 and got['blood']: say('window: no time for another round'); break
            s = time.time(); got[r].append(visit(d, r, len(got[r]) + 1, until)); long = max(long, time.time() - s); say('window with %s: middle frame %.2f ms, p99 %.2f; longest wait for a picture %.0f ms; at rest %d MB [%.0f s]' % ({'blood': 'ras'}.get(r, 'Skia'), *got[r][-1][1:5], time.time() - s))
    except (Gone, OSError, KeyError, ValueError, StopIteration, subprocess.SubprocessError) as x: return part(False, 'window', 'with %s: %s %s' % (r, type(x).__name__ if type(x) is not Gone else '', x))
    finally: shutil.rmtree(d, ignore_errors=True)
    a, b = got['skia'], got['blood']; part(not any(x[5] for x in a + b), 'window', 'opened %d times, three places and 600 frames each; frames drawn by %s' % (len(a + b), 'the CPU, not the graphics card' if any(x[5] for x in a + b) else 'Metal'))
    allowed = ctypes.CDLL('/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics').CGPreflightScreenCaptureAccess if MAC else None
    if allowed and not allowed() and not any(os.path.exists(f) for f in a[0][0].values()): skipped.append("the window's pictures, which this terminal may not take")
    else:
        for k in a[0][0]:
            x, y, z = (pixels(f) if f and os.path.exists(f) else None for f in (a[0][0][k], b[0][0][k], a[1][0][k] if len(a) > 1 else None))
            if not x or not y: part(False, 'window picture', k + ': none was taken'); continue
            if len(set(x[3])) < 20 or len(set(y[3])) < 20: part(False, 'window picture', k + ': it is empty'); continue
            o = apart(x, y); same = apart(x, z) if z else None
            # The limit of a whole page above
            part(o is not None and o[0] <= .25, 'window picture', '%s, %d x %d: %s' % (k, *x[:2], 'another size with ras' if not o else '%.3f%% of the pixels off by more than 32 (at most 0.25), %.3f%% by more than 8, most %d; two windows with Skia: %s' % (*o, '%.3f%%, %.3f%%, %d' % same if same else 'not compared')))
    def judge(i, name, unit, spare):
        x, y = min(v[i] for v in a), min(v[i] for v in b); part(x > 0 and y > 0 and y <= 1.1 * x + spare, 'window ' + name, 'Skia %.4g %s, ras %.4g: %s (1.1 at most)' % (x, unit, y, '%.2f times' % (y / x) if x > 0 else 'not measured'))
    # The slowest frames vary from window to window: over eight of each p99 was 1.35 to 1.76 ms with Skia, 1.13 to 1.63 with ras, and no picture came or was asked for in any of them
    judge(1, 'frames, middle', 'ms', .1); judge(2, 'frames, p99', 'ms', .5); judge(4, 'memory at rest', 'MB', 0)
    if not os.environ.get('FAKE_WINDOW'): waits()
# Emoji, digits and signs as pages have them
def emoji():
    r = run([R, 'emoji-sizes', OUT], 90, OUT + '/emoji-sizes.txt'); l = [(float(a), k, int(b), int(c), int(d), int(e)) for a, k, b, c, d, e in re.findall(r'^([\d.]+)\t(\w+)\tdigits and signs: (\d+) over 8, most (\d+)\tpictures: (\d+) over 8, most (\d+)', r[1], re.M)]
    cut = [int(x) for x in re.findall(r'cut off by Skia: (\d+)', r[1])]; big = [x for x in l if x[0] >= 11]; bad = [x for x in big if x[3] > 24 or x[5] > 12]
    # Digits are outlines: along a curve CoreGraphics makes bold, single pixels differ (macOS 26.5.1: 21 of the inside of 8 and 9 at 64 px, by 51 at most)
    part(r[0] == 0 and len(l) == 336 and len(bad) <= 6 and all(x[5] <= 12 and x[2] <= 30 for x in bad) and max(cut or [99]) <= 40, 'emoji', '%d of %d sizes from 11 px on have a pixel of a picture off by more than 12 or of a digit by more than 24 (pictures none, digits at most 6 sizes); below 11 px at most by %d; pixels of digits that Skia cuts off: %d in %d sizes, at most %d in one (40 may); %s' % (len(bad), len(big), max([max(x[3], x[5]) for x in l if x[0] < 11] or [0]), sum(cut), sum(c > 0 for c in cut), max(cut or [0]), how(r)))
    for x in sorted(bad, key=lambda x: -max(x[3], x[5]))[:8]: say('      %.2f px %s: digits and signs %d pixels, most %d; pictures %d, most %d' % x)

# Speed and memory of the program itself
def program(shots=True):
    ok, text = build('pkg/napkin', N)
    if not ok: part(False, 'napkin', text)
    else:
        worst = 0; total = {'skia': 0, 'blood': 0}
        for f in sorted(glob.glob('examples/*/*.html')) if shots else ():
            t = {k: min(run([N, 'shot', f, '-o', '%s/%s.png' % (BIN, k)], 30, NAPKIN_RASTER=k)[3] for _ in range(7)) for k in total}; worst = max(worst, t['blood'] / t['skia'])
            for k in total: total[k] += t[k] * 1000
        if shots: part(worst <= 1.15, 'shots', 'ten slides, best of seven: Skia %.0f ms, ras %.0f ms, the worst takes %.2f times as long (1.15 at most)' % (total['skia'], total['blood'], worst))
        def server(r, port, step):
            d = os.path.abspath(BIN + '/srv'); shutil.rmtree(d, ignore_errors=True); shutil.copytree(MAIN + '/pages' if os.path.isdir(MAIN + '/pages') else 'pkg/paint/fixtures', d); home = d + '-home'; shutil.rmtree(home, ignore_errors=True); os.makedirs(home)
            some = sorted(glob.glob(d + '/deck-*.html')) or sorted(glob.glob(d + '/*.html')); slides = sorted(glob.glob('examples/*/*.html')); [shutil.copy(f, d) for f in slides]
            twenty = [os.path.basename(f) for f in (slides + some)[:20]]; e = {**os.environ, 'NAPKIN_RASTER': r, 'HOME': home, 'NAPKIN_HOME': home + '/.napkin'}
            p = subprocess.Popen([N, 'serve', d, '--port', str(port)], env=e, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); peak = [0]; on = [1]
            def rss(): return int(subprocess.run(['ps', '-o', 'rss=', '-p', str(p.pid)], capture_output=True, text=True).stdout.strip() or 0) // 1024
            def call(op, **a): return subprocess.run([N, 'api', op, json.dumps(a), '--url', 'http://127.0.0.1:%d' % port], env=e, capture_output=True, text=True, timeout=60).returncode
            def watch():
                while on[0]: peak[0] = max(peak[0], rss()); time.sleep(.03)
            try:
                for _ in range(100):
                    if call('artboard.list') == 0: break
                    time.sleep(.1)
                threading.Thread(target=watch, daemon=True).start(); t = []; bad = 0
                for k in range(8):
                    s = time.time()
                    with cf.ThreadPoolExecutor(8) as x: bad += sum(c != 0 for c in x.map(lambda f: call('artboard.shot', cardId=f, scale=1 + (k / 100 if step else 1e-4 * k)), twenty))
                    t.append(1000 * (time.time() - s))
                time.sleep(12); return min(t), peak[0], rss(), bad, *own(p.pid)
            finally: on[0] = 0; p.kill(); p.wait()
        port = 4473
        for step in (0, 1):
            a, b = server('skia', port, step), server('blood', port + 1, step); port += 2
            part(b[3] == 0 and b[1] <= 1.1 * a[1] and b[2] <= 1.1 * a[2] and b[0] <= 1.15 * a[0], 'server', 'twenty slides, eight at a time, %s: Skia %.0f ms, peak %d MB, at rest %d; ras %.0f ms, peak %d MB, at rest %d (both at most 1.1 times Skia); failed %d' % ('sizes vary' if step else 'one size', *a[:3], *b[:4]))
            if MAC: say('      by the footprint of macOS: Skia peak %d MB, at rest %d; ras peak %d MB, at rest %d' % (a[5], a[4], b[5], b[4]))
def bench():
    parts = 'rrects blobs noise photo photo-near grad-linear shadows text text-new text-big'.split(); print(run([R, 'bench', *parts], 60, OUT + '/parts.txt')[1].strip())

# One part alone: window, waits, server, emoji or speed
PART = os.environ.get('PART')
if PART in ('window', 'server', 'waits'):
    if PART == 'server': program(False); verdict()
    if os.environ.get('FAKE_WINDOW'): N = os.environ['FAKE_WINDOW']; ok = True
    else: ok, text = build('pkg/napkin', N)
    (waits if PART == 'waits' else window)() if ok else part(False, 'napkin', text); verdict()

ok, text = build('pkg/rascmp', R)
if not ok: print(text); print('VERDICT: FAIL, rascmp does not build'); sys.exit(1)
say('rascmp built'); E = cf.ThreadPoolExecutor(C)
if PART in ('emoji', 'speed'): emoji() if PART == 'emoji' else bench(); verdict()

# 1. All scenes with emoji in one process, in one thread and in eight: on 24 December one ended after two scenes, which was a trap of ours
def whole(cmd, f, n, *more):
    r = run([R, cmd, f, str(n), *map(str, more)], 90, OUT + '/%s-%s.txt' % (cmd, f)); done = set(re.findall(r'^(\d+) \d+ \d+', r[1], re.M)); begun = set(re.findall(r'^begin (\d+)', r[1], re.M))
    t = '%s %s: %d of %d scenes, %s' % (cmd, f, len(done), n, how(r)); ok = r[0] == 0 and len(done) == n
    if not ok: t += '; not finished: %s; %s; reports: %s' % (sorted(begun - done, key=int) or 'the one after the last', ' '.join(r[2].split())[:300], reports('rascmp-mac'))
    return ok, t
for x in [E.submit(whole, *a) for a in (('seeds', 'emojis', 600), ('seeds', 'emoji', 300), ('seeds', 'd_emoji', 300))]: part(x.result()[0], 'whole', x.result()[1])
for a in (('threads', 'emojis', 1500, 8), ('threads', 'emoji', 600, 8), ('threads', 'texts', 600, 8)): part(*(lambda r: (r[0], 'whole', r[1]))(whole(*a)))

# 2.
emoji()

# 3. Made-up text: not more pixels off than in the second run on GitHub's Mac, before the last fixes
def letters(f, two, eight):
    r = run([R, f, '300'], 90); m = re.search(r'of (\d+) pixels with ink, (\d+) are off by more than 2, (\d+) by more than 8, (\d+) by more than 32', r[1])
    if not m: return False, f, how(r) + ' ' + r[2][:300]
    a, b, c, d = map(int, m.groups()); return b <= two * 1.05 + 20 and c <= eight * 1.05 + 20, f, 'of %d pixels %d over 2 (was %d), %d over 8 (was %d), %d over 32' % (a, b, two, c, eight, d)
for x in [E.submit(letters, *a) for a in (('textplain', 456, 182), ('textui', 7431, 2149), ('text', 8302, 2594), ('texts', 5927, 2665), ('textbig', 714, 278))]: part(*x.result())

# 4. Shapes, colours, pictures, filters: nothing over 2
def plain(f): r = run([R, 'seeds', f, '300'], 90); l = [int(x) for x in re.findall(r'^\d+ (\d+) \d+', r[1], re.M)]; return r[0] == 0 and len(l) == 300 and sum(x > 2 for x in l) <= 3, f, sum(x > 2 for x in l), max(l or [0]), how(r)
l = [x.result() for x in [E.submit(plain, f) for f in 'fill- stroke- clip image nine tiles- linear radial conical sweep layers noise filters d_fill- d_image- d_linear- d_text'.split()]]
part(all(x[0] for x in l), 'shapes', '%d kinds of 300 scenes, scenes over 2: %d, most %d %s' % (len(l), sum(x[2] for x in l), max(x[3] for x in l), [x[1:] for x in l if not x[0]] or ''))

# 5. Heights of letters: every face of the families pages use most, 9 to 32 px, raw rows in heights.txt.gz
S = '/System/Library/Fonts/'; want = [f for k in ('Helvetica.ttc', 'HelveticaNeue.ttc', 'Avenir*.ttc', 'Menlo.ttc', 'Hiragino*', '*W[0-9].ttc', '*ProN*.ttc', 'PingFang*', 'SFNS*.ttf', 'Supplemental/Arial*.ttf', 'Supplemental/Georgia*.ttf', 'Supplemental/Verdana*.ttf', 'Times.ttc', 'Supplemental/Times New Roman*.ttf', 'Courier.ttc') for f in sorted(glob.glob(S + k))]
want += glob.glob('/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFang*') + glob.glob('/System/Library/AssetsV2/com_apple_MobileAsset_Font*/*/AssetData/PingFang*')
if not MAC: want = glob.glob('/usr/share/fonts/truetype/liberation/*.ttf')
want = list(dict.fromkeys(want)); got = list(E.map(lambda f: (f, run([R, 'heights', f], 120)), want)); faces = {}
with gzip.open(OUT + '/heights.txt.gz', 'wt', compresslevel=3) as z:
    for f, r in got: z.write(r[1])
for f, r in got:
    face = None
    for q in r[1].split('\n'):
        q = q.split('\t')
        if q[0] == 'F': face = q[2] or q[1]; faces.setdefault(face, {})
        elif q[0] == 'R': k = (int(q[1]), int(q[2])); faces[face][k] = faces[face].get(k, True) and len(q) == 5
    if r[0] != 0: part(False, 'heights', '%s: %s %s' % (os.path.basename(f), how(r), r[2][:200]))
all_, right = sum(len(v) for v in faces.values()), sum(sum(v.values()) for v in faces.values()); weak = sorted((sum(v.values()) / len(v), k, sorted({a for (a, b), y in v.items() if not y})) for k, v in faces.items() if v and sum(v.values()) < len(v) * .9)
part(all_ > 0 and right >= .95 * all_, 'heights', '%d of %d sizes right in %d faces of %d files (95%% must be); PingFang: %s' % (right, all_, len(faces), len(want), 'yes' if any('PingFang' in k for k in faces) else 'NOT FOUND'))
for x in weak[:12]: say('      %.0f%% %s, wrong at %s' % (100 * x[0], x[1], x[2][:16]))

# 6. Whole pages, both ways in one process
pages = [(f, 1920, 1080) for f in sorted(glob.glob('examples/*/*.html') + glob.glob(MAIN + '/pages/*.html') + glob.glob(MAIN + '/tiles/tiles.html'))] + [(f, 500, 300) for f in sorted(glob.glob('pkg/paint/fixtures/*.html'))]
if not os.path.isdir(MAIN + '/pages'): skipped.append('the test pages, which are not here')
def page(a):
    r = run([R, 'page', *map(str, a)], 60); m = re.search(r'most (\d+)\s+off \d+\s+over 2: (\d+)\s+over 8: (\d+)\s+over 32: (\d+)', r[1])
    return a, (100 * int(m[4]) / a[1] / a[2], 100 * int(m[3]) / a[1] / a[2], int(m[1])) if m and r[0] == 0 else None, how(r) + ' ' + r[2][:200]
l = list(E.map(page, pages)); open(OUT + '/pages.txt', 'w').write('\n'.join('%s %s' % (a[0], b or c) for a, b, c in l))
# There the edge of a small picture is drawn as Chrome draws it, and Skia through pkg/sk is what differs
good = [(b, a) for a, b, _ in l if b and 'background-repeat' not in a[0]]; gone = [(a[0], c) for a, b, c in l if not b]; mean = sum(b[0] for b, _ in good) / max(1, len(good)); far = sorted((x for x in good if x[0][0] > .25), reverse=True)
part(not gone and mean <= .008 and not far, 'pages', '%d pages, pixels off by more than 32: %.4f%% on average (at most 0.008), %d pages over 0.25%%, %d without a pixel over 2 %s' % (len(good), mean, len(far), sum(b[2] <= 2 for b, _ in good), gone[:4] or ''))
os.makedirs(OUT + '/worst', exist_ok=True)
for b, a in sorted(good, reverse=True)[:6]: say('      %.3f%% over 32, %.3f%% over 8, most %d: %s' % (*b, a[0])); run([R, 'page', *map(str, a), OUT + '/worst'], 60)

# 7.
program()
if os.path.exists(N): window()
bench()

# 8. The package tests, drawing with ras
r = run(['bash', 'scripts/test.sh', 'ras', 'sk', 'render', 'paint', 'app'], 400, OUT + '/tests.txt', NAPKIN_RASTER='blood'); f = re.search(r'^failed: .*', r[1] + r[2], re.M)
part(r[0] == 0, 'tests', 'ras sk render paint app with NAPKIN_RASTER=blood: %s' % (f[0] if f else 'all pass' if r[0] == 0 else how(r)))
if r[0] != 0: print('\n'.join(re.findall(r'^(?:  fail|refused).*(?:\n.*){0,3}', r[1], re.M)[:6])[:2500])

# 9. WPT with either, where it is and as long as there is time
if not os.path.isdir('../../wpt'): skipped.append('WPT, which is not here')
elif left() < 200: skipped.append('WPT (no time left)')
else:
    ok, text = build('pkg/reftest', 'target/release/reftest'); res = {}
    for k in ('skia', 'blood') if ok else ():
        r = run([sys.executable, '-I', 'tools/wpt.py', 'run', '../../wpt', 'css', 'svg', 'html/rendering', '-j', str(C), '-o', '%s/wpt-%s.json' % (OUT, k)], 1200, OUT + '/wpt-%s.txt' % k, NAPKIN_RASTER=k)
        if r[0] != 'limit' and os.path.exists('%s/wpt-%s.json' % (OUT, k)): res[k] = json.load(open('%s/wpt-%s.json' % (OUT, k)))
    if not ok: part(False, 'WPT', text)
    elif len(res) < 2: skipped.append('WPT (no time left)')
    else: a, b = res['skia'], res['blood']; lost = [n for n in a if a[n]['pass'] and not b.get(n, {}).get('pass')]; part(len(lost) <= 3, 'WPT', 'of %d Skia passes %d, ras %d, lost %d %s' % (len(a), sum(x['pass'] for x in a.values()), sum(x['pass'] for x in b.values()), len(lost), lost[:8]))
verdict()
