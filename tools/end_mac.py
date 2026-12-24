#!/usr/bin/env python3
"""end_mac.py [MINUTES]: may Skia go? Compares this worktree's napkin, which has none, with the landed one on a Mac. `python3 -I tools/end_mac.py`

tools/ras_mac.py says whether `ras` draws like Skia; this asks what else changes with the removal: ten pages against Chrome's pictures and the landed ones,
the speed of drawing, frames of the window, the CPU in place of a broken graphics card, the package tests, and WPT where it is. OLD=PATH names a landed
napkin, else BASE (blood-rewrite) is built in a worktree of its own. PAIRS=FOLDER has Chrome's pictures. Everything together stays under 3 GB and
MINUTES (20). PARTS='window tests' runs those alone (pages speed window tests wpt). A window opens only on GitHub or with WINDOW=1: it takes the keyboard for half a minute. A line PASS or FAIL for each part, SKIP for what
is not there, then VERDICT. The rest is in $OUT, else .scratch/end-mac."""
import concurrent.futures as cf, glob, json, multiprocessing, os, re, shutil, signal, socket, statistics as st, struct, subprocess, sys, time, zlib
os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')); MAC = sys.platform == 'darwin'; T0 = time.time(); MINUTES = int(sys.argv[1]) if len(sys.argv) > 1 else 20
END = T0 + 60 * MINUTES; OUT = os.path.abspath(os.environ.get('OUT') or '.scratch/end-mac'); BIN = os.path.abspath('.scratch/end-bin'); BASE_TREE = os.path.abspath('../end-base')
if not os.environ.get('END_MAC'):  # The watcher: all of it is one process group, which ends as a whole
    p = subprocess.Popen([sys.executable, '-I', 'tools/end_mac.py', *sys.argv[1:]], start_new_session=True, env={**os.environ, 'END_MAC': '1'}); why = None; high = 0
    def end(*_):
        try: os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError): pass
    def stop(*_): end(); clean(); sys.exit(143)
    def clean():
        shutil.rmtree(BIN, ignore_errors=True)
        if os.path.exists(BASE_TREE): subprocess.run(['git', 'worktree', 'remove', '--force', BASE_TREE], capture_output=True)
    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP): signal.signal(s, stop)
    while p.poll() is None and not why:
        o = [l.split(None, 2) for l in subprocess.run(['ps', '-axo', 'pgid=,rss=,command='], capture_output=True, text=True, errors='replace').stdout.splitlines()]
        mine = sorted(((int(l[1]) // 1024, l[2][:90]) for l in o if len(l) == 3 and l[0] == str(p.pid)), reverse=True); used = sum(x[0] for x in mine); high = max(high, used)
        if used > 9216: why = 'over 9 GB, most of it %s' % mine[:4]
        if time.time() > END + 20: why = 'over its time'
        time.sleep(.3)
    end(); p.wait(); clean(); print('at most %d MB in use at once, %.0f s' % (high, time.time() - T0))
    if why: print('VERDICT: FAIL, stopped by the watcher:', why)
    sys.exit(1 if why else p.returncode)

os.environ['PATH'] = os.path.expanduser('~/.blood/bin:') + os.environ['PATH']; os.environ['BLOOD_DEV_JIT'] = '0'; failed = []; skipped = []
shutil.rmtree(BIN, ignore_errors=True); os.makedirs(BIN + '/home/.napkin'); os.makedirs(OUT, exist_ok=True); HOME = {'HOME': BIN + '/home', 'NAPKIN_HOME': BIN + '/home/.napkin'}
def part(ok, name, text): print('PASS ' if ok else 'FAIL ', name + ':', text, '[%.0f s]' % (time.time() - T0), flush=True); None if ok else failed.append(name)
def skip(what): skipped.append(what); print('SKIP  ', what, flush=True)
def run(a, t, log=None, cwd=None, **e):
    try: r = subprocess.run([str(x) for x in a], capture_output=True, text=True, errors='replace', stdin=subprocess.DEVNULL, timeout=max(1, min(t, END - time.time())), cwd=cwd, env={**os.environ, **e})
    except subprocess.TimeoutExpired as x: return 'time limit', '', str(x)
    if log: open(OUT + '/' + log, 'w').write(r.stdout + r.stderr)
    return r.returncode, r.stdout, r.stderr
def stop_with(text): print(text); print('VERDICT: FAIL, nothing was compared'); sys.exit(1)

if shutil.disk_usage('.').free < 1500 << 20: stop_with('less than 1.5 GB of disk is free')
if os.path.exists('pkg/sk/native/nk_skia.cpp'): stop_with('this worktree still has Skia')
N, O = {'new': BIN + '/new', 'old': BIN + '/old'}, os.environ.get('OLD'); PARTS = (os.environ.get('PARTS') or 'pages speed window tests wpt').split()
r = run(['blood', 'build', '--release', 'pkg/napkin', '-o', N['new']], 500)
if not os.path.exists(N['new']): stop_with('it does not build: ' + (r[1] + r[2])[-600:])
if O: shutil.copy(O, N['old'])
elif 'pages' in PARTS or 'speed' in PARTS:
    base = os.environ.get('BASE', 'blood-rewrite'); shutil.rmtree(BASE_TREE, ignore_errors=True); run(['git', 'worktree', 'prune'], 20)
    if run(['git', 'rev-parse', '--verify', '-q', base + '^{commit}'], 20)[0] != 0: run(['git', 'fetch', '-q', '--depth', '1', 'origin', base], 120)
    r = run(['git', 'worktree', 'add', '-q', '--detach', BASE_TREE, base], 120)
    if r[0] == 0: run(['bash', 'scripts/native.sh'], 400, 'base-native.txt', BASE_TREE); r = run(['bash', 'scripts/build.sh'], 500, 'base-build.txt', BASE_TREE)
    if not os.path.exists(BASE_TREE + '/target/release/napkin'): stop_with('the landed state does not build: ' + (r[1] + r[2])[-600:])
    shutil.copy(BASE_TREE + '/target/release/napkin', N['old']); print('landed:', run(['git', 'log', '-1', '--format=%h %s', base], 9)[1].strip())
print('ours:  ', run(['git', 'log', '-1', '--format=%h %s'], 9)[1].strip(), '[%.0f s]' % (time.time() - T0), flush=True)
if MAC:
    l = run(['otool', '-L', N['new']], 20)[1]; part('libc++' not in l and N['new'] in l, 'links', '%d bytes, landed %d; %s' % (os.path.getsize(N['new']), os.path.getsize(N['old']) if os.path.exists(N['old']) else 0, 'C++ is still linked' if 'libc++' in l else 'no C++'))

def png(path):
    """Width, height and rows of red, green and blue. Eight bits, not interlaced, as Chrome and we write them."""
    d = open(path, 'rb').read(); w, h, depth, kind, _, _, lace = struct.unpack('>IIBBBBB', d[16:29]); n = {2: 3, 6: 4}[kind]; at, z = 8, []
    if depth != 8 or lace: raise ValueError(path)
    while at < len(d):
        size, name = struct.unpack('>I4s', d[at:at + 8])
        if name == b'IDAT': z.append(d[at + 8:at + 8 + size])
        at += size + 12
    raw = zlib.decompress(b''.join(z)); line = w * n; before = bytearray(line); rows = []
    for y in range(h):
        f = raw[y * (line + 1)]; r = bytearray(raw[y * (line + 1) + 1:(y + 1) * (line + 1)])
        if f == 1:
            for i in range(n, line): r[i] = (r[i] + r[i - n]) & 255
        elif f == 2: r = bytearray((a + b) & 255 for a, b in zip(r, before))
        elif f == 3:
            for i in range(line): r[i] = (r[i] + ((r[i - n] if i >= n else 0) + before[i] >> 1)) & 255
        elif f == 4:
            for i in range(line):
                a, b, c = (r[i - n] if i >= n else 0), before[i], (before[i - n] if i >= n else 0); p = a + b - c; x, y_, q = abs(p - a), abs(p - b), abs(p - c)
                r[i] = (r[i] + (a if x <= y_ and x <= q else b if y_ <= q else c)) & 255
        rows.append(r); before = r
    if n == 4:
        for r in rows: del r[3::4]
    return w, h, rows
def off(a, b, much=24):
    """Per cent of the pixels with a colour off by more than `much`, and the most any is off; none when the sizes differ."""
    if a[:2] != b[:2]: return None
    count = most = 0
    for p, q in zip(a[2], b[2]):
        if p == q: continue
        d = [abs(x - y) for x, y in zip(p, q)]; most = max(most, max(d)); count += sum(max(d[i:i + 3]) > much for i in range(0, len(d), 3)) if max(d) > much else 0
    return 100 * count / (a[0] * a[1]), most

# 1. Ten pages. With Skia 0.000 to 0.052% of their pixels were off from Chrome's by more than 24
PAGES = [('demo-deck/' + f, 1920, 1080) for f in ('01-cover', '02-overview', '03-agents', '04-features')] + [('tideline/01-brand', 1920, 1080), ('tideline/02-landing', 1440, 900), ('tideline/03-app-today', 390, 844), ('tideline/04-app-spot', 390, 844), ('tideline/05-pitch', 1920, 1080), ('tideline/06-social', 1080, 1350)]
PAIRS = os.environ.get('PAIRS') or next((d for d in ('../../parity/rust-chrome', '../parity/rust-chrome') if os.path.isdir(d)), '')
def page(a):
    f, w, h = a; n = f.replace('/', '-'); got = {}
    for k in N:
        to = '%s/%s.%s.png' % (OUT, n, k); r = run([N[k], 'shot', 'examples/%s.html' % f, '-o', to, '--width', w, '--height', h], 60, **HOME)
        if r[0] != 0: return n, None, '%s: %s %s' % (k, r[0], r[2][:200])
        got[k] = png(to)
    c = '%s/%s.chrome.png' % (PAIRS, n); chrome = png(c) if PAIRS and os.path.exists(c) else None
    return n, off(got['new'], got['old']), chrome and (off(got['new'], chrome), off(got['old'], chrome))
seen = []
if 'pages' in PARTS:
    # Forked: a Mac would else run this whole file again in each worker, and that begins by deleting the builds
    with cf.ProcessPoolExecutor(min(4, os.cpu_count() or 1), mp_context=multiprocessing.get_context('fork')) as x: seen = list(x.map(page, PAGES))
bad = [n for n, a, _ in seen if a is None or a[0] > .06]
if seen: part(not bad, 'pages', 'against the landed pictures, pixels off by more than 24: ' + ', '.join('%s %.3f%%' % (n, a[0]) if a else '%s FAILED %s' % (n, why) for n, a, why in seen))
both = [(n, c) for n, a, c in seen if a and c]
if both: part(all(a and b and a[0] <= max(.06, b[0] + .01) for _, (a, b) in both), 'Chrome', '%d pages, ours / landed: ' % len(both) + ', '.join('%s %.3f / %.3f%%' % (n, a[0], b[0]) if a and b else n + ' has another size' for n, (a, b) in both))
elif seen: skip("Chrome's pictures of the ten pages, which are not here (PAIRS)")

# 2. Speed, five times in turns: the middle of each
def bench(k): r = run([N[k], 'bench', '--slides', 20, '--frames', 120, '--json'], 90, 'bench-%s.json' % k, **HOME); return json.loads(r[1]) if r[0] == 0 else None
def numbers(d, at=''):
    if isinstance(d, dict): return {k: v for a, b in d.items() for k, v in numbers(b, at + '/' + a).items()}
    return {at: float(d)} if isinstance(d, (int, float)) and not isinstance(d, bool) else {}
turns = [(k, bench(k)) for i in range(5 if 'speed' in PARTS else 0) for k in (('new', 'old') if i % 2 else ('old', 'new'))]
if any(b is None for _, b in turns): part(False, 'speed', 'bench ended with an error')
elif turns:
    got = {k: [numbers(b) for q, b in turns if q == k] for k in N}; keys = [k for k in got['new'][0] if re.search(r'(mean|p50|p95|average|total)\w*$', k, re.I) and re.search('ms$', k, re.I) and k in got['old'][0]]
    mid = lambda k, w: st.median(x[k] for x in got[w]); slow = []; how = next(b for k, b in turns if k == 'new').get('panZoom', {}).get('backend')
    for k in keys:
        a, b = mid(k, 'new'), mid(k, 'old'); print('       %-44s %8.2f ms, landed %8.2f' % (k, a, b))
        # Means and middles count; what takes less than a millisecond may differ by a tenth of one
        if re.search('mean|p50|average|total', k, re.I) and a > 1.15 * b + .1: slow.append('%s %.2f ms, landed %.2f' % (k, a, b))
    part(not slow and keys, 'speed', '%d numbers, frames drawn by %s; more than 15%% slower: %s' % (len(keys), how, '; '.join(slow) or 'none'))

# 3. The window, as `gpu` draws it, after `gpu` failed, and by the CPU from the first frame. Looked at in the same places
class Window:
    def __init__(w, name, port, **e):
        d = '/tmp/end-%d-%s' % (os.getpid(), name); w.dir = d; shutil.copytree('examples/demo-deck', d + '/deck'); os.makedirs(d + '/home/.napkin'); w.log = open('%s/window-%s.txt' % (OUT, name), 'w')
        w.p = subprocess.Popen([N['new'], 'open', d + '/deck', '--port', str(port), '--dark'], stdout=w.log, stderr=w.log, env={**os.environ, 'HOME': d + '/home', 'NAPKIN_HOME': d + '/home/.napkin', 'NAPKIN_QA_SOCK': d + '/qa', **e})
        for _ in range(150):
            if w.p.poll() is not None: raise RuntimeError('%s ended with %s' % (name, w.p.returncode))
            try:
                if w.ask(op='state').get('ok'): break
            except (OSError, ValueError): pass
            time.sleep(.1)
        else: raise RuntimeError(name + ': no answer in 15 s')
        time.sleep(2)
    def ask(w, **c):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(30); s.connect(w.dir + '/qa'); s.sendall(json.dumps(c).encode() + b'\n'); s.shutdown(socket.SHUT_WR); b = b''
            while x := s.recv(1 << 16): b += x
        return json.loads(b)
    def close(w): w.p.terminate(); w.p.wait(15) if w.p.poll() is None else None; shutil.rmtree(w.dir, ignore_errors=True); w.log.close()
def look(name, port, **e):
    w = None
    try:
        w = Window(name, port, **e); took = []; by = set()
        for i in range(60):
            s = w.ask(op='wheel', x=700, y=400, dx=0, dy=40 if i // 10 % 2 else -40, zoom=i % 40 < 20); took.append(s['frame']['drawMs']); by.add(s['frame']['byCpu'])
        time.sleep(1.5); s = w.ask(op='redraw'); s = w.ask(op='redraw'); time.sleep(.5); to = '%s/window-%s.png' % (OUT, name)
        subprocess.run(['screencapture', '-x', '-o', '-l', str(s['window_id']), to], capture_output=True, timeout=30)
        return st.median(took), sorted(took)[56], s['frame']['byCpu'], by, png(to) if os.path.exists(to) else None, [round(x * s['scale_factor']) for x in s['viewport']]
    finally:
        if w: w.close()
if 'window' not in PARTS: pass
elif not MAC: skip('the window, which is only on a Mac')
elif not (os.environ.get('GITHUB_ACTIONS') or os.environ.get('WINDOW')): skip('the window (WINDOW=1 opens it for half a minute)')
else:
    try:
        way = {n: look(n, 4571 + i, **({'NAPKIN_GPU': e} if e else {})) for i, (n, e) in enumerate((('gpu', ''), ('refuse', 'refuse'), ('cpu', 'cpu')))}
        text = '; '.join('%s: %.1f ms a frame, 57 of 60 under %.1f' % (n, a[0], a[1]) for n, a in way.items()) + '; %d x %d px' % tuple(way['gpu'][5])
        part(way['gpu'][3] == {False} and way['refuse'][2] and way['cpu'][3] == {True}, 'window', text)
        for n in ('refuse', 'cpu'):
            a = off(way[n][4], way['gpu'][4]) if way[n][4] and way['gpu'][4] else None
            part(a is not None and a[0] <= .5, 'window by the CPU, ' + n, 'against the graphics card %s' % ('%.3f%% of the pixels off by more than 24, most %d' % a if a else 'nothing to compare: no picture, or another size'))
    except (RuntimeError, OSError, KeyError, ValueError, subprocess.TimeoutExpired) as x: part(False, 'window', '%s: %s' % (type(x).__name__, x))

# 4. The package tests: `mac` and `app` make the graphics card fail on purpose
r = (0, '', '') if 'tests' not in PARTS else run(['bash', 'scripts/test.sh'] + (os.environ.get('PACKAGES') or 'mac app gpu render shot ras gfx sk pix paint pdf pdfw fonts fontfiles ot txt layout doc server napkin').split(), 700, 'tests.txt'); f = re.search(r'^failed: .*', r[1] + r[2], re.M)
if 'tests' in PARTS: part(r[0] == 0, 'tests', '%d pass%s' % (sum(map(int, re.findall(r'passed=(\d+)', r[1]))), '' if r[0] == 0 else '; %s' % (f[0] if f else r[0])))
if r[0] != 0: print('\n'.join(re.findall(r'^(?:  fail|refused).*(?:\n.*){0,3}', r[1], re.M)[:8])[:2500])

# 5. WPT against what `ras` had in the landed state, which tools/ras_mac.py leaves behind
was = os.environ.get('WPT_OLD') or '../ras/.scratch/mac-check/wpt-blood.json'
if 'wpt' not in PARTS: pass
elif not os.path.isdir('../../wpt') or not os.path.exists(was): skip('WPT, or the run of tools/ras_mac.py to compare it with')
elif END - time.time() < 150: skip('WPT (no time left)')
else:
    run(['blood', 'build', '--release', 'pkg/reftest', '-o', 'target/release/reftest'], 400); to = OUT + '/wpt.json'
    r = run([sys.executable, '-I', 'tools/wpt.py', 'run', '../../wpt', 'css', 'svg', 'html/rendering', '-j', min(4, os.cpu_count() or 1), '-o', to], 900, 'wpt.txt')
    if r[0] == 'time limit' or not os.path.exists(to): skip('WPT (no time left)')
    else: a, b = json.load(open(was)), json.load(open(to)); lost = [n for n in a if a[n]['pass'] and not b.get(n, {}).get('pass')]; part(len(lost) <= 3, 'WPT', '%d of %d, landed with ras %d, lost %d %s' % (sum(x['pass'] for x in b.values()), len(b), sum(x['pass'] for x in a.values()), len(lost), lost[:8]))
print('VERDICT:', 'FAIL: ' + ', '.join(dict.fromkeys(failed)) if failed else 'PASS' + (' of ' + ' '.join(PARTS) if 'PARTS' in os.environ else '') + (', not looked at: ' + '; '.join(skipped) if skipped else '')); sys.exit(bool(failed))
