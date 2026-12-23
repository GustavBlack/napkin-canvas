# Tideline

A sample set for a made-up product: Tideline, a tide and swell forecast app for surfers and sea swimmers.

```bash
napkin open examples/tideline
```

| File | What it is | Size |
|---|---|---|
| `01-brand.html` | Brand board: wordmark, palette, type, icons | 1920×1080 |
| `02-landing.html` | Landing page hero | 1440×900 |
| `03-app-today.html` | Phone screen: today's tide and conditions | 390×844 |
| `04-app-spot.html` | Phone screen: one surf spot | 390×844 |
| `05-pitch.html` | Pitch deck cover | 1920×1080 |
| `06-social.html` | Social card | 1080×1350 |
| `tokens.css` | Colours, type and spacing shared by all six | |

Claude Opus 5.6 designed it on a Napkin Canvas board from a one-paragraph brief, as the project's pre-release test: it wrote each file, looked at it with `napkin shot`, and fixed what was off. There is no JavaScript and there are no image files; the tide curves, maps, waves and icons are inline SVG.

The typeface is [Familjen Grotesk](https://github.com/Familjen-Sthlm/Familjen-Grotesk), under the SIL Open Font License. Its files and the licence are in `fonts/`. Names of water are set in Charter Italic, which macOS has; elsewhere they fall back to a serif italic.
