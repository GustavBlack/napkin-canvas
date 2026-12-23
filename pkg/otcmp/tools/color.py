"""Compares how glyphs are painted, and their bounds, for fonts named or found in folders named.

    python3 -I tools/color.py OTCMP HB OUT FONT_OR_FOLDER...
"""
import os, random, struct, subprocess, sys

ours, theirs, out = sys.argv[1:4]
os.makedirs(out, exist_ok=True)
fonts = []
for a in sys.argv[4:]:
    fonts += [os.path.join(r, n) for r, _, f in os.walk(a) for n in f] if os.path.isdir(a) else [a]
rnd = random.Random(1)


def axes(d):
    try:
        for i in range(struct.unpack('>H', d[4:6])[0]):
            t, _, a, _ = struct.unpack('>4sIII', d[12 + 16 * i:28 + 16 * i])
            if t == b'fvar':
                f, _, n, z = struct.unpack('>4H', d[a + 4:a + 12])
                return [(struct.unpack('>4s3i', d[a + f + z * k:a + f + z * k + 16])) for k in range(n)]
    except struct.error: pass
    return []


def alike(s, t):
    """The same words, numbers differing by no more than rounding for show allows."""
    if s == t: return True
    a, b = s.replace('|', ' ').replace(';', ' ').split(), t.replace('|', ' ').replace(';', ' ').split()
    if len(a) != len(b): return False
    for x, y in zip(a, b):
        if x == y: continue
        try: u, v = float(x), float(y)
        except ValueError: return False
        if abs(u - v) > 0.011 + abs(u) * 1e-5: return False
    return True


bad = refused = same = crashed = 0
with open(out + '/bad', 'w') as log:
    for p in sorted(fonts):
        d = open(p, 'rb').read()
        ax = [a for a in axes(d) if a[1] <= a[2] <= a[3] and a[0].isalnum()]
        places = [''] + ([','.join('%s=%d' % (t.decode(), rnd.choice([lo, hi, rnd.randint(lo, hi)])) for t, lo, _, hi in ax) for _ in range(4)] if ax else [])
        cases = []
        for w in places: cases += [['E', p, '0', w], ['P', p, '0', w, '0'], ['P', p, '0', w, '1']]
        with open(out + '/one', 'w') as f: f.write(''.join('\t'.join(c) + '\n' for c in cases))
        a, b = [subprocess.run(c + [out + '/one'], capture_output=True, text=True, timeout=300) for c in ([ours, 'cases'], [theirs])]
        if a.returncode: print('ENDED', a.returncode, p, a.stderr[-200:]); crashed += 1; continue
        x, y = a.stdout.split('\n'), b.stdout.split('\n')
        if x[0] == 'REFUSED': refused += 1; continue
        miss = [(c, s.split(' '), t.split(' ')) for c, s, t in zip(cases, x, y) if not alike(s, t)]
        if not miss: same += 1; continue
        bad += 1
        print(os.path.basename(p), len(miss), 'of', len(cases))
        for c, s, t in miss:
            i = next((i for i, (u, v) in enumerate(zip(s, t)) if u != v), min(len(s), len(t)))
            log.write('\t'.join(c) + '\n  ours   ' + ' '.join(s[i:i + 12])[:400] + '\n  theirs ' + ' '.join(t[i:i + 12])[:400] + '\n')
print('fonts', len(fonts), 'same', same, 'different', bad, 'not opened', refused, 'crashed', crashed)
