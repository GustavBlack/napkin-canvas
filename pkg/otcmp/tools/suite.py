"""Runs HarfBuzz's own shaping tests (test/shape/data) through `otcmp cases` and HarfBuzz and compares the two.

    python3 -I tools/suite.py OTCMP HB DATA OUT

The expected values written in the tests are not used: they name glyphs and leave parts out, while HarfBuzz itself
answers in full. What is asked for (font, axes, features, direction, flags, text before and after) comes from the test.
"""
import glob, os, shlex, subprocess, sys

ours, theirs, data, out = sys.argv[1:5]
os.makedirs(out, exist_ok=True)
DIRS = {'ltr': 4, 'l': 4, 'rtl': 5, 'r': 5, 'ttb': 6, 't': 6, 'btt': 7, 'b': 7}
skipped = {}


def skip(why):
    skipped[why] = skipped.get(why, 0) + 1


def points(s):
    out = []
    for p in s.replace(' ', ',').split(','):
        p = p.strip().upper()
        if p: out.append(int(p[2:] if p.startswith(('U+', '0X')) else p, 16))
    return out


def feature(f):
    f = f.strip().strip('"\'')
    value, start, end = 1, 0, 4294967295
    if f[0] == '-': value, f = 0, f[1:]
    elif f[0] == '+': f = f[1:]
    if '=' in f:
        f, v = f.split('=')
        value = {'on': 1, 'off': 0}.get(v) if v in ('on', 'off') else int(v)
    if '[' in f:
        f, r = f[:-1].split('[')
        if ':' in r:
            a, b = r.split(':')
            start, end = int(a or 0), int(b) if b else end
        elif r: start, end = int(r), int(r) + 1
    return '%s:%d:%d:%d' % (f.ljust(4), value & 0xffffffff, start, end)


cases = []
for path in sorted(glob.glob(data + '/*/tests/*.tests')):
    for number, line in enumerate(open(path, encoding='utf-8'), 1):
        line = line.rstrip('\n')
        if not line or line[0] in '#@': continue
        font, options, text = line.split(';')[:3]
        font = os.path.normpath(os.path.join(os.path.dirname(path), font))
        axes, features, flags, level, size, direction, script, lang, index, before, after = [], [], 0, 0, 0, '', '', '', 0, [], []
        bad = '' if os.path.exists(font) else 'no font'
        words = shlex.split(options)
        k = 0
        while k < len(words):
            w, _, v = words[k].partition('=')
            if '=' not in words[k] and w in ('--features', '--variations', '--direction', '--script', '--language', '--cluster-level', '--font-ptem', '--face-index', '--unicodes-before', '--unicodes-after', '--font-size', '--font-funcs', '--shaper', '--shapers', '--not-found-variation-selector-glyph', '--font-slant', '--font-bold'):
                k += 1
                v = words[k]
            k += 1
            if w == '--features': features = [feature(f) for f in v.split(',') if f.strip()]
            elif w == '--variations':
                for a in v.split(','):
                    if '=' in a:
                        t, x = a.split('=')
                        axes.append('%s=%d' % (t.strip().ljust(4), round(float(x) * 65536)))
            elif w == '--direction': direction = v
            elif w == '--script': script = v
            elif w == '--language': lang = v
            elif w == '--cluster-level': level = int(v)
            elif w == '--font-ptem': size = float(v)
            elif w == '--face-index': index = int(v)
            elif w == '--unicodes-before': before = points(v)
            elif w == '--unicodes-after': after = points(v)
            elif w == '--remove-default-ignorables': flags |= 8
            elif w == '--preserve-default-ignorables': flags |= 4
            elif w == '--unsafe-to-concat': flags |= 0x40
            elif w == '--safe-to-insert-tatweel': flags |= 0x80
            elif w == '--bot': flags |= 1
            elif w == '--eot': flags |= 2
            elif w in ('--font-slant', '--font-bold', '--not-found-variation-selector-glyph'): bad = w
            elif w in ('--shaper', '--shapers') and v != 'ot': bad = w + ' ' + v
        parts = [before, points(text), after]
        if any(0xd800 <= c < 0xe000 or c > 0x10ffff for p in parts for c in p): bad = 'text no UTF-8 can hold'
        if bad:
            skip(bad)
            continue
        raw = [''.join(map(chr, p)).encode() for p in parts]
        cases.append([path[len(data) + 1:] + ':%d' % number,
                      ['S', font, str(index), ','.join(axes), direction, script, lang, str(flags), str(level), str(size or 12), ','.join(features),
                       b''.join(raw).hex(), str(len(raw[0])), str(len(raw[0]) + len(raw[1]))]])


def ask(program, lines):
    with open(out + '/list', 'w') as f: f.write(''.join('\t'.join(l) + '\n' for l in lines))
    r = subprocess.run(program + [out + '/list'], capture_output=True, text=True)
    if r.returncode: print(program[0], 'ended with', r.returncode, r.stderr[-300:])
    return r.stdout.split('\n')


for (_, c), g in zip(cases, ask([theirs], [['G'] + c[1:4] + ['4'] + c[5:] for _, c in cases])):
    d, s = (g.replace(chr(0), "") + " ").split(" ")[:2]
    if not c[5]: c[5] = '' if s in ("", "Zyyy") else s
    c[4] = str(DIRS[c[4]] if c[4] else int(d) if int(d) >= 4 else 4)
a, b = ask([ours, 'cases'], [c for _, c in cases]), ask([theirs], [c for _, c in cases])
different = 0
with open(out + '/bad', 'w') as f:
    for (name, c), x, y in zip(cases, a, b):
        if x != y:
            different += 1
            f.write('\t'.join(c) + '\n' + x + '\n' + y + '\n')
            print(name, os.path.basename(c[1]), c[3])
print('tests', len(cases), 'different', different, 'left out', skipped)
