"""Reads fonts as they are and in damaged copies, and lists those that end the program, hang or eat memory.

    python3 -I tools/fuzz.py OTCMP COUNT FIRST JOBS FONT_OR_FOLDER...
"""
import os, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

prog, count, first, jobs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
fonts = []
for a in sys.argv[5:]:
    fonts += [os.path.join(r, n) for r, _, f in os.walk(a) for n in f] if os.path.isdir(a) else [a]
fonts = sorted(p for p in fonts if os.path.getsize(p) < 6 << 20)


def run(first, count, p, trace=()):
    try: return subprocess.run(['/usr/bin/time', '-l', prog, 'fuzz', p, str(first), str(count), *trace], capture_output=True, text=True, errors='replace', timeout=60 + count)
    except subprocess.TimeoutExpired as e: return e


def one(p):
    found, i = [], first
    end = first + count
    while i < end and len(found) < 4:
        r = run(i, end - i, p)
        out = r.stdout if isinstance(r.stdout, str) else (r.stdout or b'').decode()
        if not isinstance(r, subprocess.TimeoutExpired) and r.returncode == 0:
            m = re.search(r'(\d+)\s+maximum resident', r.stderr)
            return p, found + [l for l in out.split('\n') if l.startswith('SLOW')], int(m[1]) >> 20 if m else 0, end - first
        t = run(i, end - i, p, ('trace',))
        o = t.stdout if isinstance(t.stdout, str) else (t.stdout or b'').decode()
        at = [int(x) for x in re.findall(r'^AT (\d+)', o, re.M)]
        if not at: found.append('ENDED ? '); break
        err = '' if isinstance(t, subprocess.TimeoutExpired) else ' '.join(l for l in t.stderr.split('\n')[:3])[:240]
        found.append('%s %d %s' % ('HANG' if isinstance(t, subprocess.TimeoutExpired) else 'ENDED', at[-1], err))
        i = at[-1] + 1
    return p, found, 0, i - first


total = bad = most = 0
with ThreadPoolExecutor(jobs) as pool:
    for p, found, mem, n in pool.map(one, fonts):
        total += n
        most = max(most, mem)
        if found or mem > 300:
            bad += 1
            print(p, mem, 'MB', *found[:4], sep='\n   ')
print('fonts', len(fonts), 'copies', total, 'with trouble', bad, 'most memory', most, 'MB')
