#!/usr/bin/env python3
"""Writes pkg/model/forms_data.blood: letters that are also a letter and a mark, by Unicode's canonical decomposition."""
import pathlib, unicodedata

rows = []
for c in range(0x80, 0x110000):
    if 0xAC00 <= c < 0xD7A4:
        continue  # Korean syllables are worked out
    d = unicodedata.decomposition(chr(c))
    if d and not d.startswith("<") and " " in d:
        rows.append(f"0x{c:x}, " + ", ".join("0x" + p.lower().lstrip("0") for p in d.split()))
out = ["/// Made by tools/gen_forms.py.", "namespace model", "", "/// A letter, and the two characters it is made of, by letter.", "priv const LETTER_FORMS: [u32; %d] = [" % (3 * len(rows))]
out += ["    " + ", ".join(rows[i : i + 6]) + "," for i in range(0, len(rows), 6)] + ["]", ""]
(pathlib.Path(__file__).resolve().parent.parent / "pkg/model/forms_data.blood").write_text("\n".join(out))
