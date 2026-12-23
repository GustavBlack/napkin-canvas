#!/usr/bin/env python3
"""Redraws the expected pictures of the fixtures with Chrome: run from the repository root.

Every NAME.svg is shown 200 by 200 on one page, which is photographed once and cut up by the test
"cut the reference sheet" into NAME.png. In html/ each file holds one filter, clip path or mask, which
is put on a 100 by 60 box at 30, 50 of a page."""
import os, pathlib, subprocess, sys

here = pathlib.Path(__file__).resolve().parent
root = here.parents[2]
tmp = root / ".scratch"
tmp.mkdir(exist_ok=True)
cols = 10


def shoot(folder, cells):
    page = tmp / "sheet.html"
    page.write_text("<!doctype html><body style='margin:0;background:#fff;width:2000px;line-height:0;font-size:0'>" + "".join(cells))
    rows = (len(cells) + cols - 1) // cols
    subprocess.run([sys.executable, root / "tools/chrome_ref.py", page, "-W", "2000", "-H", str(rows * 200),
                    "--png", tmp / "sheet.png"], check=True)
    subprocess.run(["blood", "test", "pkg/vg", "-k", "cut the reference sheet"], check=True, cwd=root,
                   env={**os.environ, "BLOOD_DEV_JIT": "0", "VG_CUT": str(tmp / "sheet.png"), "VG_CUT_TO": str(folder)})


def box(path):
    prop = path.stem.split("-")[0].replace("clip", "clip-path")
    return (f"<div style='position:relative;overflow:hidden;float:left;width:200px;height:200px'>{path.read_text().replace('ID', path.stem)}"
            f"<div style='position:absolute;left:30px;top:50px;width:100px;height:60px;background:#06c;{prop}:url(#{path.stem})'>"
            "<div style='position:absolute;left:20px;top:10px;width:40px;height:40px;background:#fc0'></div></div></div>")


shoot(here, [f"<img src='{p.as_uri()}' width=200 height=200>" for p in sorted(here.glob("*.svg"), key=lambda p: p.stem)])
shoot(here / "html", [box(p) for p in sorted((here / "html").glob("*.svg"), key=lambda p: p.stem)])
