"""Writes the web UI's files into pkg/server/web_assets.blood, from where the server serves them."""

from pathlib import Path

HERE = Path(__file__).resolve().parent
HEAD = """/// The web UI: `web/index.html`, `web/app.css` and `web/app.js` as they are served. The files are
/// the source; after changing one, run `python3 pkg/server/web/embed.py`.
namespace server

"""

parts = []
for name, file in (("INDEX_HTML", "index.html"), ("APP_CSS", "app.css"), ("APP_JS", "app.js")):
    text = (HERE / file).read_text(encoding="utf-8")
    assert '"###' not in text, f"{file} would end the raw string early"
    parts.append(f'const {name}: str = r###"{text}"###\n')
(HERE.parent / "web_assets.blood").write_text(HEAD + "\n".join(parts), encoding="utf-8")
