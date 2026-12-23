#!/usr/bin/env python3
"""Writes pkg/app/example_files.blood from examples/demo-deck. Run it after changing the deck."""
import pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
files = sorted(f for f in (ROOT / "examples/demo-deck").iterdir() if f.is_file() and not f.name.startswith("."))


def raw(text):
    marks = "#"
    while '"' + marks in text:
        marks += "#"
    return f'r{marks}"{text}"{marks}'


rows = "".join(f'    ("{f.name}", {raw(f.read_text())}),\n' for f in files)
(ROOT / "pkg/app/example_files.blood").write_text(f"""/// The example deck, carried in the program so that it is there however it was installed. A copy of
/// `examples/demo-deck`, written by `tools/example_files.py`; a test compares them.
namespace app

priv const EXAMPLE_FILES: [(str, str); {len(files)}] = [
{rows}]
""")
