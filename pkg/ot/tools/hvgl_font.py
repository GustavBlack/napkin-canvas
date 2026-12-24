#!/usr/bin/env python3
"""Makes `testdata/tree.ttf`, a font of one glyph with everything `hvgl` can say, and prints its outline at three places.

    python3 -I tools/hvgl_font.py tools/hvgl_read.py testdata/tree.ttf

The outline comes from `hvgl_read.py`, which draws PingFang as CoreText does."""
import importlib.util, struct, sys

spec = importlib.util.spec_from_file_location("hvgl_read", sys.argv[1])
read = importlib.util.module_from_spec(spec)
spec.loader.exec_module(read)


def pad(b, n):
    return b + bytes(-len(b) % n)


def shape(axes, paths, kinds, points, deltas):
    b = struct.pack(f"<4H{len(paths)}H", 0, axes, len(paths), len(kinds), *paths) + bytes(kinds)
    b = pad(b, 8) + struct.pack(f"<{len(points)}d", *points)
    for d in deltas:
        b += struct.pack(f"<{len(points)}d", *[d.get(i, 0) for i in range(len(points))])
    return b


def composite(axes, tree, tree_axes, subs, still, moving, shifts, shifting, turns, turning):
    """Pairs of a row and a value, and triples of a row, a column and a value."""
    moving = sorted(moving, key=lambda x: (x[1], x[0]))
    parts = [b"".join(struct.pack("<IHH", *s) for s in subs)]
    starts = [sum(m[1] < c for m in moving) for c in range(2 * axes + 1)]
    rows = starts + [r for r, _ in still] + [m[0] for m in moving]
    parts.append(struct.pack(f"<{len(rows)}H", *rows))
    parts.append(struct.pack(f"<{len(still)}f", *[v for _, v in still]))
    parts.append(struct.pack(f"<{len(moving)}f", *[m[2] for m in moving]))
    for a, b, n in ((shifts, shifting, 2), (turns, turning, 1)):
        p = b"".join(struct.pack(f"<{n}f", *(x[-1] if n == 2 else x[-1:])) for x in a + b)
        p += b"".join(struct.pack("<2H", x[0], x[1]) for x in b) + b"".join(struct.pack("<H", x[0]) for x in a)
        parts.append(p)
    at, body, where = 36, b"", []
    for p in parts:
        where.append((at + len(body)) // 4)
        body += pad(p, 4)
    head = [1, axes, len(subs), tree, tree_axes, max(2 * axes, 4), len(still), len(moving), len(shifts), len(turns), len(shifting), len(turning)]
    return struct.pack("<18H", *head, *where) + body


# A curve, a corner, a tangent, two tangents in a row, and a path too short to draw.
points = [0, 0, 100, 0, 200, 0, 200, 0, 200, 90, 210, 200, 0.5, 0, 90, 260, 60, 240, 30, 220, 20, 210, 0, 150, 5, 5, 6, 6, 7, 7, 8, 8]
parts = [
    composite(1, 5, 9, [(1, 0, 0), (2, 3, 6)], [(0, 0.25), (7, -0.5)], [(0, 0, -1), (0, 1, 1.5), (6, 1, 0.75)],
              [(0, (300, 10)), (2, (0, -5))], [(0, 1, (40, 60)), (1, 0, (5, 5)), (2, 1, (-30, 12))], [(0, 1.5707963)], [(0, 1, 0.8), (1, 1, -0.5), (2, 1, 0.3)]),
    composite(2, 3, 6, [(2, 0, 0), (2, 1, 2)], [(1, 0.5)], [(0, 0, 0.5), (0, 1, -0.5), (2, 1, 1), (3, 3, 0.5)],
              [(1, (0, 400))], [(0, 0, (0, 9)), (0, 1, (50, 0)), (1, 1, (20, 20)), (1, 3, (1, 2))], [(1, -0.4)], [(0, 1, 0.6), (0, 3, 0.2)]),
    shape(2, [6, 2], [1, 1, 2, 0, 3, 4, 1, 1], points, [{2: -20, 6: -30}, {8: 60, 9: 40, 12: 0.7}, {11: 50}, {16: 80, 21: -33}]),
]
index, body = [], b""
start = 24 + 4 * (len(parts) + 1)
start += -start % 8
for p in parts:
    index.append(start - 24 + len(body))
    body += pad(p, 8)
index.append(start - 24 + len(body))
hvgl = pad(struct.pack("<HHIIIII", 3, 1, 0, len(parts), 24, 1, 0) + struct.pack(f"<{len(index)}I", *index), 8) + body
tables = {
    b"fvar": struct.pack(">HHHHHHHH", 1, 0, 16, 2, 1, 20, 0, 8) + struct.pack(">4siiiHH", b"wght", 100 << 16, 400 << 16, 900 << 16, 0, 256),
    b"head": struct.pack(">IIIIHH16s4hHHhhh", 0x10000, 0, 0, 0x5F0F3CF5, 0, 1000, bytes(16), 0, 0, 0, 0, 0, 8, 2, 0, 0),
    b"hvgl": hvgl,
    b"maxp": struct.pack(">IH", 0x5000, 1),
}
at, directory, data = 12 + 16 * len(tables), b"", b""
for t, d in tables.items():
    data += bytes(-(at + len(data)) % 8)
    directory += t + struct.pack(">III", 0, at + len(data), len(d))
    data += d
open(sys.argv[2], "wb").write(struct.pack(">IHHHH", 0x10000, len(tables), 0, 0, 0) + directory + data)
font = read.Font(sys.argv[2], 0)
near = lambda a, b: abs(a[0] - b[0]) + abs(a[1] - b[1]) < 0.001
for place in (-1.0, 0.5):
    verbs, points, pen = "", [], (0, 0)
    for e in font.glyph(0, [place]):
        # A curve with its middle on one end is a line.
        line = e[0] == 2 and (near(pen, e[1:3]) or near(e[1:3], e[3:5]))
        verbs += "L" if line else "MLQCZ"[e[0]]
        points += e[3:5] if line else e[1:]
        pen = e[-2:] if len(e) > 1 else pen
    print(place, verbs, [round(v, 2) for v in points])
