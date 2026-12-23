#!/usr/bin/env python3
"""Redraws the expected pictures of the fixtures with Chrome: run from the repository root.

Every NAME.svg is shown 200 by 200 on one page, which is photographed once and cut up by the test
"cut the reference sheet" into NAME.png."""
import os, pathlib, subprocess, sys

here = pathlib.Path(__file__).resolve().parent
root = here.parents[2]
tmp = root / ".scratch"
tmp.mkdir(exist_ok=True)
names = sorted(p.stem for p in here.glob("*.svg"))
cols = 10
rows = (len(names) + cols - 1) // cols
page = tmp / "sheet.html"
page.write_text("<!doctype html><body style='margin:0;background:#fff;width:2000px;line-height:0;font-size:0'>"
                + "".join(f"<img src='{(here / n).as_uri()}.svg' width=200 height=200>" for n in names))
subprocess.run([sys.executable, root / "tools/chrome_ref.py", page, "-W", "2000", "-H", str(rows * 200),
                "--png", tmp / "sheet.png"], check=True)
subprocess.run(["blood", "test", "pkg/vg", "-k", "cut the reference sheet"], check=True, cwd=root,
               env={**os.environ, "BLOOD_DEV_JIT": "0", "VG_CUT": str(tmp / "sheet.png")})
