#!/usr/bin/env python3
"""Reads outlines of an `hvgl` table, for comparison with CoreText and with `hvgl.blood`.

    python3 -I tools/hvgl_read.py [FONT.ttc] [GLYPHS]

On a Mac this draws that many glyphs of PingFang at five places of its axes and compares them with CoreText's paths.
The format: https://developer.apple.com/fonts/TrueType-Reference-Manual/RM06/Chap6hvgl.html"""
import ctypes as C
import math, random, struct, sys

PINGFANG = "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc"
STILL = (1, 0, 0, 1, 0, 0)


def mul(a, b):
    return (a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1], a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3],
            a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5])


def turn(x, y, a):
    return (math.cos(a), math.sin(a), -math.sin(a), math.cos(a), x, y)


def arc(x, y, a, w):
    """A column with a turn and a shift turns about a point; `w` is how far."""
    if not a or not (x or y):
        return turn(w * x, w * y, w * a)
    k = 1 / math.tan(a / 2)
    cx, cy = (x - y * k) / 2, (y + x * k) / 2
    return mul(turn(cx, cy, w * a), (1, 0, 0, 1, -cx, -cy))


def share(axes, column):
    v = axes[column >> 1]
    return max(v, 0) if column & 1 else max(-v, 0)


def between(a, b, t):
    t = max(0, min(1, t))
    return a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])


def nearest(a, p, b):
    dx, dy = b[0] - a[0], b[1] - a[1]
    n = dx * dx + dy * dy
    return between(a, b, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / n if n else 0)


class Font:
    def __init__(self, path, face):
        self.f = open(path, "rb")
        self.dir = 0
        if self.read(0, 4) == b"ttcf":
            self.dir = struct.unpack(">I", self.read(12 + 4 * face, 4))[0]
        n = struct.unpack(">H", self.read(self.dir + 4, 2))[0]
        d = self.read(self.dir + 12, 16 * n)
        self.tables = {d[i:i + 4]: struct.unpack(">II", d[i + 8:i + 16]) for i in range(0, 16 * n, 16)}
        self.at = self.tables[b"hvgl"][0]
        self.count, self.index, self.glyphs = struct.unpack("<III", self.read(self.at + 8, 12))
        self.parts = {}

    def read(self, at, n):
        self.f.seek(at)
        return self.f.read(n)

    def table(self, tag):
        return self.read(*self.tables[tag])

    def part(self, p):
        if p not in self.parts:
            a, b = struct.unpack("<II", self.read(self.at + self.index + 4 * p, 8))
            self.parts[p] = self.parse(self.read(self.at + self.index + a, b - a))
        return self.parts[p]

    def parse(self, d):
        get = lambda kind, n, at: struct.unpack_from(f"<{n}{kind}", d, at)
        composite, axes = get("H", 2, 0)
        if not composite & 1:
            paths, n = get("H", 2, 4)
            at = (8 + 2 * paths + n + 7) & ~7
            return dict(axes=axes, paths=get("H", paths, 8), kinds=d[8 + 2 * paths:8 + 2 * paths + n], points=[get("d", 4 * n, at + 32 * n * c) for c in range(1 + 2 * axes)])
        subs, tree, tree_axes, _, still, moving, shifts, turns, shifting, turning, a_subs, a_starts, a_still, a_moving, a_shifts, a_turns = get("H", 16, 4)
        starts = get("H", 2 * axes + 1, 4 * a_starts)
        rows = get("H", still + moving, 4 * a_starts + 2 * len(starts))
        v = get("f", moving, 4 * a_moving)
        values = list(zip(rows, [None] * still, get("f", still, 4 * a_still)))
        values += [(rows[still + i], c, v[i]) for c in range(2 * axes) for i in range(starts[c], starts[c + 1])]
        places = {}
        for at, a, b, k in ((4 * a_shifts, shifts, shifting, 2), (4 * a_turns, turns, turning, 1)):
            v = get("f", (a + b) * k, at)
            at += 4 * k * (a + b)
            rc = get("H", 2 * b, at)
            r = get("H", a, at + 4 * b)
            for i in range(a + b):
                key = (r[i], -1) if i < a else (rc[2 * (i - a)], rc[2 * (i - a) + 1])
                e = places.setdefault(key, [0, 0, 0])
                e[2 if k == 1 else 0] = v[i * k]
                if k == 2:
                    e[1] = v[i * 2 + 1]
        return dict(axes=axes, subs=[struct.unpack_from("<IHH", d, 4 * a_subs + 8 * i) for i in range(subs)], tree=tree, tree_axes=tree_axes, values=values, places=places)

    def glyph(self, g, coords):
        p = self.part(g)
        out = []
        self.draw(g, list(coords) + [0.0] * (p.get("tree_axes", p["axes"]) - len(coords)), [STILL] * p.get("tree", 1), STILL, out)
        return out

    def draw(self, p, axes, places, place, out):
        p = self.part(p)
        own = axes[:p["axes"]]
        if "subs" not in p:
            return self.shape(p, own, place, out)
        axes, places = axes[p["axes"]:], places[1:]
        for r, c, v in p["values"]:
            axes[r] += v if c is None else share(own, c) * v
        for (r, c), (x, y, a) in sorted(p["places"].items(), reverse=True):
            places[r] = mul(turn(x, y, a) if c < 0 else arc(x, y, a, share(own, c)), places[r])
        for part, row, axis in p["subs"]:
            self.draw(part, axes[axis:], places[row:], mul(place, places[row]), out)

    def shape(self, p, own, m, out):
        q = list(p["points"][0])
        for c, d in enumerate(p["points"][1:]):
            w = share(own, c)
            if w:
                q = [a + w * b for a, b in zip(q, d)]
        first = 0
        for n in p["paths"]:
            s = q[4 * first:4 * (first + n)]
            kinds = p["kinds"][first:first + n]
            first += n
            if n < 3:
                continue
            on = [(s[4 * i], s[4 * i + 1]) for i in range(n)]
            off = [(s[4 * i + 2], s[4 * i + 3]) for i in range(n)]
            for i, k in enumerate(kinds):
                if k == 0:
                    on[i] = between(off[i - 1], off[i], on[i][0])
                elif k in (2, 3, 4):
                    on[i] = nearest(off[i - 2 if k == 4 else i - 1], on[i], off[(i + (k == 3)) % n])
            at = lambda v: (m[0] * v[0] + m[2] * v[1] + m[4], m[1] * v[0] + m[3] * v[1] + m[5])
            out.append((0,) + at(on[0]))
            out += [(2,) + at(off[i]) + at(on[(i + 1) % n]) for i in range(n)]
            out.append((4,))

    def place(self, values):
        """Where the axes are for values in the font's units, by `fvar` and `avar`."""
        out = []
        d = self.table(b"avar")
        at = 8
        for (_, lo, normal, hi), v in zip(self.axes(), values):
            x = 0 if v == normal else (v - normal) / (normal - lo if v < normal else hi - normal)
            n = struct.unpack_from(">H", d, at)[0]
            m = [(a / 16384, b / 16384) for a, b in struct.iter_unpack(">hh", d[at + 2:at + 2 + 4 * n])]
            at += 2 + 4 * n
            here = [b for a, b in m if a == x]
            if here:
                x = here[1] if len(here) == 3 else here[-1] if x < 0 else here[0] if x > 0 else min(here, key=abs)
            else:
                for (a, b), (c, e) in zip(m, m[1:]):
                    if a < x < c:
                        x = b + (e - b) * (x - a) / (c - a)
                        break
            out.append(round(x * 16384) / 16384)
        return out

    def axes(self):
        d = self.table(b"fvar")
        first, _, n, size = struct.unpack(">4H", d[4:12])
        return [(struct.unpack_from(">I", d, first + i * size)[0],) + tuple(v / 65536 for v in struct.unpack_from(">3i", d, first + i * size + 4)) for i in range(n)]


class CoreText:
    class Element(C.Structure):
        _fields_ = [("kind", C.c_int32), ("points", C.POINTER(C.c_double))]

    def __init__(self, path):
        P = C.c_void_p
        lib = {n: C.CDLL(f"/System/Library/Frameworks/{n}.framework/{n}") for n in ("CoreFoundation", "CoreText", "CoreGraphics")}

        def fn(l, name, result, *args):
            f = getattr(lib[l], name)
            f.restype, f.argtypes = result, list(args)
            return f

        self.lib, self.P = lib, P
        self.number = fn("CoreFoundation", "CFNumberCreate", P, P, C.c_long, P)
        self.dictionary = fn("CoreFoundation", "CFDictionaryCreate", P, P, P, P, C.c_long, P, P)
        self.copy = fn("CoreText", "CTFontDescriptorCreateCopyWithAttributes", P, P, P)
        self.make = fn("CoreText", "CTFontCreateWithFontDescriptor", P, P, C.c_double, P)
        self.path = fn("CoreText", "CTFontCreatePathForGlyph", P, P, C.c_uint16, P)
        self.visit = C.CFUNCTYPE(None, P, C.POINTER(self.Element))
        self.apply = fn("CoreGraphics", "CGPathApply", None, P, P, self.visit)
        url = fn("CoreFoundation", "CFURLCreateFromFileSystemRepresentation", P, P, C.c_char_p, C.c_long, C.c_bool)
        fonts = fn("CoreText", "CTFontManagerCreateFontDescriptorsFromURL", P, P)
        first = fn("CoreFoundation", "CFArrayGetValueAtIndex", P, P, C.c_long)
        self.descriptor = first(fonts(url(None, path.encode(), len(path.encode()), False)), 0)

    def table(self, pairs):
        k, v = (self.P * len(pairs))(*[a for a, _ in pairs]), (self.P * len(pairs))(*[b for _, b in pairs])
        calls = [C.addressof(C.c_char.in_dll(self.lib["CoreFoundation"], n)) for n in ("kCFTypeDictionaryKeyCallBacks", "kCFTypeDictionaryValueCallBacks")]
        return self.dictionary(None, k, v, len(pairs), *calls)

    def font(self, size, axes):
        v = self.table([(self.number(None, 4, C.byref(C.c_int64(t))), self.number(None, 13, C.byref(C.c_double(x)))) for t, x in axes])
        name = self.P.in_dll(self.lib["CoreText"], "kCTFontVariationAttribute").value
        return self.make(self.copy(self.descriptor, self.table([(name, v)])), size, None)

    def glyph(self, font, g):
        out = []

        def add(_, e):
            n = [1, 1, 2, 3, 0][e.contents.kind]
            out.append((e.contents.kind,) + tuple(e.contents.points[i] for i in range(n * 2)))

        p = self.path(font, g, None)
        if p:
            self.apply(p, None, self.visit(add))
        return out


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else PINGFANG
    many = int(sys.argv[2]) if len(sys.argv) > 2 else 1500
    font, system, dice = Font(path, 0), CoreText(path), random.Random(11)
    size = struct.unpack(">H", font.table(b"head")[18:20])[0]
    wrong = 0
    for values in ([1, 900, 1000], [1000, 100, 1], [500, 501, 500], [1000, 900, 1000], [300.5, 650, 777]):
        theirs = system.font(size, [(a[0], v) for a, v in zip(font.axes(), values)])
        coords, worst = font.place(values), 0
        for g in dice.sample(range(font.glyphs), many):
            a, b = font.glyph(g, coords), system.glyph(theirs, g)
            same = [e[0] for e in a] == [e[0] for e in b]
            far = max((abs(u - v) for x, y in zip(a, b) for u, v in zip(x[1:], y[1:])), default=0) if same else math.inf
            worst = max(worst, far)
            wrong += far > 1e-4
        print(values, "glyphs", many, "furthest point", worst)
    print("different", wrong)
    sys.exit(wrong > 0)


if __name__ == "__main__":
    main()
