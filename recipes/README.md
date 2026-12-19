# Optional Starter Recipes

These files are **optional, copy-and-adapt starting points** — never required. Feel free to write custom HTML, CSS, SVG, or imagery from scratch, bring in your own design system, or pull assets with any external tool.

Every rule and SVG primitive here is built to stay lightweight and **100% pure-vector** in PDF export (no rasterized blur/filter layers). Note that Blitz + Skia also natively supports `backdrop-filter`, `background-clip: text`, `mix-blend-mode`, `conic-gradient`, CSS `filter`, `clip-path`, `mask-image`, and SVG `feGaussianBlur`/`feTurbulence` whenever you want richer effects.

## Files

- [`tokens-editorial.css`](./tokens-editorial.css) — Warm off-white editorial theme (`--bg`, `--surface`, `--ink`, `--ink-muted`, `--accent`, `--border`, `--radius-*`, `--space-*`, `--font-display`, `--font-sans`, `--font-mono`) plus a `.slide` / `.artboard` reset defaulting to `1920×1080` via `--w` / `--h`.
- [`tokens-dark-studio.css`](./tokens-dark-studio.css) — Charcoal dark studio theme using the exact same custom property names, so switching themes is a one-line `<link>` swap.
- [`backgrounds.svg`](./backgrounds.svg) — Reusable vector background layers (`#mesh-glow-light`, `#mesh-glow-dark`, `#architectural-grid`, `#dot-matrix`, `#diagonal-horizon`) built from layered `radialGradient`, `linearGradient`, and `<pattern>` elements.

## Quick Usage

### 1. Link a token sheet (and override size if needed)

```html
<meta name="canvas-viewport" content="1080x1350">
<link rel="stylesheet" href="./tokens-editorial.css">
<style>:root { --w: 1080px; --h: 1350px; }</style>
```

### 2. Use `backgrounds.svg`

- **Inline (recommended for full control & crisp PDF):** Copy a `<defs>` block and its matching `<g id="...">` into an `<svg>` placed behind your content with `position: absolute; inset: 0; width: 100%; height: 100%;`.
- **As an image or CSS background:** Copy `backgrounds.svg` into your artboard folder, toggle `display="none"` on the layers you want, and reference it locally:

```html
<img src="./backgrounds.svg" alt="" style="position:absolute; inset:0; width:100%; height:100%;">
```

```css
.artboard { background: var(--bg) url("./backgrounds.svg") center / cover no-repeat; }
```
