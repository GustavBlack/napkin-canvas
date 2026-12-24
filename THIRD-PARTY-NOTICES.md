# Work by others in Napkin Canvas

Napkin Canvas is under the [MIT licence](LICENSE). Parts of it are translated from other projects or hold their data. The full
licence texts are in the files named here. Whoever passes on a built `napkin` has to pass these texts on with it.

| From | What of it | Licence | Text |
|---|---|---|---|
| [Skia](https://skia.org), milestone 157 | Paths, strokes, drawing on the CPU, how profiles and paints are read, line metrics | BSD 3-Clause | [`gfx`](pkg/gfx/LICENSE-THIRD-PARTY), [`ras`](pkg/ras/LICENSE-THIRD-PARTY), [`pix`](pkg/pix/LICENSE-THIRD-PARTY), [`pdfw`](pkg/pdfw/LICENSE-THIRD-PARTY), [`ot`](pkg/ot/LICENSE-THIRD-PARTY) |
| The Skia libraries that `pkg/sk/native/build.sh` downloads | Linked into the program as they are, with the libraries inside them (among them libjpeg-turbo, libpng, zlib, HarfBuzz and ICU) | BSD 3-Clause and others | [Skia's repository](https://skia.googlesource.com/skia/+/refs/heads/chrome/m157/third_party/) |
| [HarfBuzz](https://github.com/harfbuzz/harfbuzz) 14.5.1 | Shaping, reading OpenType and AAT tables, colour glyphs | Old MIT | [`ot`](pkg/ot/LICENSE-THIRD-PARTY) |
| [FreeType](https://freetype.org) 2.13.2 | The light automatic hinter and its tables, and the hints of PostScript fonts. Portions of this software are copyright © 1996-2023 The FreeType Project (www.freetype.org). All rights reserved | FreeType License | [`ras`](pkg/ras/LICENSE-THIRD-PARTY) |
| [ICU](https://github.com/unicode-org/icu) 78, with the rules and word lists Chromium builds it with | Where lines and words break: rules, the word lists for Thai, Khmer, Lao and Burmese, and the weights for Japanese phrases (the model is [BudouX](https://github.com/google/budoux)) | Unicode License v3, ICU License; the Lao and Burmese lists have their own | [`breaks`](pkg/breaks/LICENSE-THIRD-PARTY) |
| [Unicode Character Database](https://www.unicode.org/ucd/) | Properties of characters in `breaks`, `css`, `fonts`, `model`, `ot` and `txt` | Unicode License v3 | [`breaks`](pkg/breaks/LICENSE-THIRD-PARTY) |
| [libjpeg-turbo](https://libjpeg-turbo.org) | What is done with damaged JPEG files, arithmetic decoding, the JPEG writer. This software is based in part on the work of the Independent JPEG Group | BSD 3-Clause, IJG | [`pix`](pkg/pix/LICENSE-THIRD-PARTY) |
| [HTML](https://html.spec.whatwg.org) and [Encoding](https://encoding.spec.whatwg.org) standards of the WHATWG | The named characters and the tables of old character sets | BSD 3-Clause | [`dom`](pkg/dom/LICENSE-THIRD-PARTY), [`doc`](pkg/doc/LICENSE-THIRD-PARTY) |
| [MathML Core](https://w3c.github.io/mathml-core/) of the W3C | The dictionary of operators | W3C Software and Document License | [`layout`](pkg/layout/LICENSE-THIRD-PARTY) |
| [Blood](https://github.com/anomalyco/blood) | Its standard library and the packages `brotli`, `image`, `walk` and `watch`, compiled into the program | MIT | Blood's own [notices](https://github.com/anomalyco/blood/blob/HEAD/THIRD-PARTY-NOTICES.md) |

## Only in this repository, not in the program

| From | What of it | Licence | Text |
|---|---|---|---|
| [Familjen Grotesk](https://github.com/Familjen-Sthlm/Familjen-Grotesk) | The font of `examples/tideline` | SIL Open Font License 1.1 | [`OFL.txt`](examples/tideline/fonts/OFL.txt) |
| [html5lib-tests](https://github.com/html5lib/html5lib-tests) | Tests of the HTML parser | MIT | [`LICENSE`](pkg/dom/testdata/html5lib/LICENSE) |
| [Tailwind CSS](https://tailwindcss.com) | The style sheets of one test page | MIT | [`css`](pkg/css/LICENSE-THIRD-PARTY) |

All other fonts in the repository are small test fonts made here, by the scripts in `pkg/layout/tools`, `pkg/ot/tools` and `pkg/txt/tools`.
