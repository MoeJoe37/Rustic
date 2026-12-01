# Text, fonts and inline policies (REN-03 completion)

Rustic owns Unicode 17 segmentation/bidi, CSS font selection, source mapping,
wrapping, inline layout and paint integration. Reviewed low-level libraries
provide OpenType shaping, CFF outlines and web-font decoding; their boundary,
versions and audit policy are in [ADR 0014](adr/0014-reviewed-font-adapters.md).
The original validated TrueType parser remains in use.

## Unicode data

`tools/generate_text_data.py` generates
`crates/rustic-text/src/unicode/tables.rs` from Unicode 17.0.0 files at the
same pinned `unicode-org/unicodetools` revision the IDNA data uses (unicode.org
itself is blocked from Rustic's cloud sandboxes; the GitHub mirror is
identical). Inputs: `UnicodeData.txt`, `LineBreak.txt`, `EastAsianWidth.txt`,
`emoji/emoji-data.txt`, `auxiliary/GraphemeBreakProperty.txt`,
`DerivedCoreProperties.txt` (InCB), `extracted/DerivedBidiClass.txt`,
`BidiBrackets.txt`, `BidiMirroring.txt`, `VerticalOrientation.txt` (UAX #50,
for upright vertical text) and the four conformance test files.
Every input's SHA-256 and every output's digest are pinned in
`crates/rustic-text/tests/fixtures/text_data_manifest.json`;
`tools/check_repository.py` rejects hand-edited outputs. The generator fails
on property values it does not know, so a Unicode upgrade cannot silently
drop a class. The tables are sorted ranges searched by binary search. The data
is under the [Unicode License v3](../crates/rustic-text/UNICODE-LICENSE.md).

## Font formats and discovery

`Face::parse` accepts TrueType, CFF/CFF2-flavored OpenType, WOFF1 and WOFF2.
Table directories and required metrics/cmap/name tables are checked. Wrapper
headers, table counts, original/padded table sums, transformed data and output
sizes are bounded before publication. Default font bytes are capped at 32 MiB;
table records at 256, outline points at 65,536. CFF cubic paths are subdivided
iteratively at 0.125 font-unit tolerance with a 20-level cap. Bad input returns
`FontError`; output is never silently truncated. Collection/variation/color-font
integration and hinting remain TD-85.

`FontDatabase::discover` traverses only host-granted roots, sorted, without
following symlinks. Defaults cap 16,384 entries, depth 16, 512 faces and 128 MiB
of input and, separately, decoded data. A failure publishes no faces; invalid
individual fonts are counted as rejected. `system_font_roots()` suggests native
paths without opening them. The desktop host uses fontconfig discovery on Linux,
DirectWrite on Windows and Core Text on macOS. The broker applies file and byte
limits when it loads fonts identified by the platform service.
[ADR 0078](adr/0078-platform-font-services.md) describes the adapters.
Directory races, backend caching and advanced font support are tracked in TD-85.
Layout and shaping consume the admitted font data.

## Web fonts

`rustic-style` keeps valid `@font-face` rules in `StyleSheet::font_faces`
(CSS Fonts 4 §4): `font-family`, `src` (`url()` with a supported `format()`,
or `local()`; entries with other formats or any `tech()` are dropped), the
`font-weight` and `font-stretch` ranges, `font-style` and `unicode-range`.
`Cascade::font_faces` lists the document-tree rules whose `@media`
conditions match. `rustic-cli` fetches each rule's first usable source
under the image policy (a file in the document's directory or below, or a
CORS-mode `font` request through the network session, checked against CSP
`font-src`) within 64 fonts and 32 MiB per document, and adds the face to
a per-document copy of the font database with `Face::with_descriptors`.
A web face answers only to its rule's family, hides installed faces of the
same name, offers the point of its weight and width ranges nearest the
request, and maps only the code points of its `unicode-range`, so a family
split into subsets acts as one composite face. Web faces never join the
fallback chain of other families. `FontFace` and `document.fonts`
(CSS Font Loading 3) are in `rustic-bindings` (`page/fonts.rs`); loaded binary
faces script adds to `document.fonts` join the document's font database
after its `@font-face` rules (CLI loader, `script_font_rules`). Limits are
TD-213.

## Segmentation and CSS wrapping

`segment::grapheme_boundaries` implements UAX #29 GB3–GB999, including Indic
GB9c and emoji GB11. `segment::line_breaks` implements untailored Unicode 17
UAX #14 LB1–LB31 and returns one result per scalar boundary. These APIs retain
their original conformance data; CSS tailoring is a separate layout policy.

Layout applies `word-break:normal/break-all/keep-all/break-word`,
`line-break:auto/loose/normal/strict/anywhere`, `overflow-wrap` (including the
`word-wrap` alias), and `hyphens:none/manual/auto`, after white-space rules.
Break-all changes letter/number classes to ID; every selected boundary still
respects an original grapheme or larger shaped cluster. Keep-all suppresses
word-internal CJK breaks. CJK punctuation follows the required distinctions in
CSS Text 3 §5.2, with declared Chinese/Japanese language where required.
`auto` uses normal strictness. `anywhere` overrides nonbreaking punctuation;
white-space nowrap/pre still suppress soft wrapping.

Emergency `overflow-wrap:break-word` breaks only a word that cannot otherwise
fit and does not reduce min-content. `anywhere` and legacy `word-break:break-word`
do reduce min-content. Soft hyphens stay invisible until the chosen break;
the inserted glyph width participates in fitting and intrinsic sizing. Automatic
points use the pinned, licensed Knuth–Liang English resource under
`crates/rustic-text/data/hyphenation/`. HTML/XML language follows DOM ancestry,
including `display:contents` and selected subtree roots; empty language resets
knowledge. Only declared `en`/`en-US`, ASCII words up to 256 characters, left
minimum two/right minimum three are supported. Unknown languages do not guess.
Explicit soft hyphens take priority in their word. Wider resources, SA dictionary
breaking and Level 4 phrase segmentation remain TD-87. `auto-phrase` parses
but fails layout explicitly until its resources exist.

## Bidi scopes

`bidi::BidiInfo` implements UAX #9 paragraph, explicit embedding/isolate,
weak/neutral/bracket, implicit and per-line L1/L2 rules. `with_scopes` injects
virtual controls for CSS `unicode-bidi:embed/bidi-override/isolate/isolate-override/
plaintext`, resolves them, then maps levels back to the original character
indexes. Scopes must be nested ranges; crossings, depth over 125, over 65,536
scopes or expansion over two million scalars fail explicitly. Scopes reopen
across paragraph separators. HTML `dir`, `bdi` and `bdo` have UA rules. Plaintext
alignment follows each paragraph's actual base direction. DOM values and UTF-16
source ranges remain unchanged.

## OpenType shaping and positions

HarfRust applies GSUB/GPOS/kern, Arabic joining and Indic reordering. Rustic
chooses one face per Unicode 17 grapheme, forms face/script/direction runs, and
maps backend clusters to original grapheme owners. Ligatures may own several
graphemes. Clusters remain logical; their glyphs are in visual order. Joining
controls participate in shaping before default ignorables are removed. Fallback
tries the best face of requested families, then configured and additional loaded
families. No duplicate weights of an already selected family are appended.

`ShapedGlyph` retains advance and horizontal/vertical offsets. With
`ShapeOptions::vertical` a run is shaped top to bottom: advances come from
`vmtx` (else the ascent plus descent), offsets lead from the glyph's
vertical origin (its top center; without `vmtx`/`VORG`, HarfBuzz's
ink-centered fallback) to its horizontal origin, and `vert`/`vrt2` apply.
Layout carries
absolute glyph origins to paint; mark and cursive positioning reaches the
rasterizer. Nonzero letter spacing disables optional ligatures. Word spacing
is applied to separators and letter spacing after visible clusters.
`shape_with_limits` defaults to 65,536 input scalars and 262,144 output glyphs.
Backend runs are capped at 4,096 scalars; longer text splits only at existing
soft breaks or fails. Cancellation is checked before/after runs. Non-finite
options/positions and invalid output glyph IDs fail. `shape_with_context`
preserves joining across source-node boundaries using eight neighboring scalars.
Cross-source optional ligatures, reshaping at selected breaks and carets remain
TD-86. Backend temporary/cache memory remains TD-85.

## Variable fonts and feature settings (`text.color`, M9)

`Face::axes` lists a face's `fvar` axes. A style's request is a
`Variations` value (CSS Fonts 4 §7.2): `font-weight` sets `wght`,
`font-stretch` sets `wdth`, `font-style: italic` sets `ital` to 1 and
`oblique` sets `slnt` to -14, `font-optical-sizing: auto` sets `opsz` to the
font size in CSS pixels, and `font-variation-settings` comes last and wins.
Automatic `wght` and `wdth` are clamped to a web face's descriptor ranges;
every value is clamped to its axis and normalized through `avar`
(`Face::coords`). The default instance has `Coords::DEFAULT`, so static
fonts and default locations take the old paths unchanged.

Shaping uses a HarfRust instance at those coordinates, so `HVAR` (or
`gvar` phantom points) varies advances and feature variations apply; each
`ShapedCluster` records its `coords`. Layout keeps them on `TextFragment`
(`coords()`), lines never join text of different instances, and paint
draws `Face::outline_at`, which applies `gvar` or `CFF2` deltas through
skrifa under the same point budget. An installed variable face matches any
weight or width inside its axis range. `font-feature-settings` features are
appended after the letter-spacing ligature switches, at most 256 per run.

Fixtures come from `tools/generate_color_fonts.py` (FontTools, run from a
scratch virtual environment) into `crates/rustic-text/tests/fonts/color/`.
What is left out is TD-251.

### Color glyphs and palettes

`Face::palettes` reads `CPAL` (colors and the light/dark background
flags). `Face::color_glyph` walks a glyph's `COLR` paint graph with skrifa
(v1 preferred over v0; skrifa rejects cycles and deep graphs) at the
face's instance and returns `ColorOp`s in font units: clip outlines
already transformed (`PaintGlyph` clips, clip boxes), fills with a solid,
linear, radial or sweep `ColorBrush` and the brush-to-font transform,
and layers with their composite mode. Palette entry 0xFFFF and missing
entries are the text color; colors interpolate premultiplied. A glyph is
capped at 4,096 operations and 262,144 clip points.

Paint (`rustic-paint/src/colr.rs`) draws each color glyph after the
fragment's plain glyphs: clips become clip layers of flattened polygons,
solid fills cover the clip's bounds, gradients paint as one-color bands
(64 per unit of offset, at most 512; slabs, discs painted so each point
keeps the circle through it, two-degree sweep wedges) cut by the clip
layers, and blend composites become blend groups. Approximations are
TD-252.

`font-palette: light` and `dark` pick the first flagged palette, `normal`
the default one. A `<dashed-ident>` names an `@font-palette-values` rule
(`rustic-style/src/font_palette.rs`: `font-family`, `base-palette` and
`override-colors` with absolute colors). The cascade lists the rules from
lowest to highest precedence (`Cascade::font_palette_values`), the CLI
loader converts their colors to sRGB and stores them in the document's
`FontDatabase` (`set_palette_values`), and paint takes the last rule for
the name whose families include the face's family: its base palette with
the overrides applied. An unknown name, or one for other families, keeps
the default palette. `palette-mix()` mixes its items' resolved palettes
entry by entry with the normalized weights, premultiplied in sRGB.

### SVG glyphs

`Face::svg_glyph_document` finds the `SVG ` table record covering a
glyph and `Face::svg_document` returns its text, gzip-decoded when
compressed (at most `MAX_SVG_DOCUMENT_BYTES`, 8 MiB). A glyph with both
`COLR` and SVG data paints from `COLR`. Paint parses each document once
per display list with the HTML parser (SVG documents are well-formed
markup, and the parser puts `<svg>` content in the SVG namespace with its
camel-case names), then draws the element `id="glyph<N>"` through the
inline SVG painter (`svg::paint_glyph`): user space is font units with y
down and the origin at the glyph origin, ancestors give their styles and
transforms, `currentColor`, `context-fill` and `context-stroke` are the
text color, and everything the inline SVG painter supports (gradients,
clips, strokes, `use`, opacity groups) applies. Limits are TD-252.

## WPT reftests and M9 conformance (`text.conformance`)

`tools/import_wpt_text_reftests.py` imports the static reftests under
`css/css-text` and `css/css-fonts` of the pinned WPT revision (HTML tests
without scripts whose files are all in the checkout: 1,573 tests) into
`crates/rustic-cli/tests/fixtures/wpt-text/files`, flattened so that
`rustic reftest` finds every reference, stylesheet and font beside the
test. `tests/wpt_text.rs` runs each through `rustic reftest` at 800×600
with the bundled test fonts installed (so results do not depend on the
machine's fonts) and compares the outcomes with the reasoned list
`expected_failures.txt`: a listed test that passes, or an unlisted test
that fails, fails the gate. `tools/check_repository.py` verifies the fixture
digests.

Pass counts grew from **734 / 1,573** at import (2026-11-29) to
**1,079 / 1,573** (+345 net; remaining 494 tracked with per-test reasons in
`expected_failures.txt` under TD-258):

- **White-space processing & wrapping** (`css-text/white-space`: 100 → 277/399,
  `css-text/tab-size`: 1 → 12/15): `white-space-collapse`, `text-wrap-mode`,
  `white-space: break-spaces`, `tab-size` (numbers and lengths with the 0.5ch
  tab-stop threshold), U+000D treated as U+0020 per CSS Text 3 §4.1, and RTL
  hanging trailing spaces positioned off the visual line-end edge (§4.1.2).
- **Line/word breaking & overflow-wrap** (`css-text/line-break`: 17 → 53/56,
  `css-text/overflow-wrap`: 27 → 42/49, `css-text/word-break`: 22 → 36/71):
  `line-break: anywhere` overriding UAX #14 non-breaking rules, refined
  `word-break: break-all`/`keep-all`, `overflow-wrap: anywhere`/`break-word`
  interaction with `white-space`, and `hyphenate-character`.
- **Alignment, indentation, justification & spacing** (`css-text/text-align`:
  48 → 82/88, `css-text/text-indent`: 8 → 10/18, `css-text/word-spacing`:
  2 → 4/7, `css-text/text-justify`: 2 → 3/13): `text-align-last`,
  `text-justify` (`auto`/`none`/`inter-word`/`inter-character`), `text-indent`
  `hanging` and `each-line` modifiers, trailing `letter-spacing` trimmed at
  line end, optional ligatures disabled under `text-justify: inter-character`,
  and single-application `word-spacing` per word-separator cluster.
- **Font matching, synthesis & features** (`css-fonts`: 147 → 196/283):
  first-available-font selection requiring U+0020 coverage (CSS Fonts 4 §5.2),
  `@font-face` `size-adjust`, `ascent-override`/`descent-override`/
  `line-gap-override`, `font-feature-settings`/`font-variation-settings`
  descriptors and `auto` weight/stretch ranges, `font-kerning`,
  `font-variant-ligatures`, `font-variant-numeric`, `font-variant-east-asian`,
  `font-variant-position`, `font-size-adjust`, `font-language-override`,
  `font-synthesis-*`, and BCP-47 language tag propagation to HarfRust.
- **Platform parity** (`crates/rustic-text/tests/platform_parity.rs`):
  `bundled_and_discovered_fonts_match_across_reference_scripts` verifies
  identical cluster ranges, glyph IDs, advances and offsets between bundled
  in-memory loading and `FontDatabase::discover` across Latin, Arabic, Hebrew
  bidi, Devanagari, CJK and emoji reference strings;
  `native_host_font_discovery_matches_bundled_shaping_invariants` validates
  native host font discovery (when system fonts are present) against the same
  grapheme-cluster, finite-advance, UAX #14 and UAX #9 invariants.

## CLI and evidence

`--font FILE` grants a local TTF/OTF/WOFF/WOFF2 file to rendering and computed
font metrics (repeat up to 64; 32 MiB per input, 128 MiB aggregate input and
separately decoded data). The first family maps generics; other loaded families
provide fallback. Configuration is published only after all fonts validate.
Without the option the original bundled test fonts keep fixtures deterministic.

```sh
cargo run --locked -p rustic-cli -- render --font /path/to/font.woff2 --viewport 640x400 --output out.png page.html
cargo build --locked -p rustic-text --example shape_font
python3 tools/compare_shaping.py
```

Tests cover format/outline equivalence, ligatures/kerning/marks, Arabic/Indic,
fallback, limits/cancellation, wrapper/CFF mutations, discovery atomicity, CSS
policies, language inheritance, source scopes, paint positions and platform
parity. Thirty pinned independent native HarfBuzz 10.2.0 cases compare glyph
IDs/advances/offsets offline; Unicode-version-sensitive cluster ownership is
checked against Rustic's Unicode 17 grapheme data separately. Native HarfBuzz
is test tooling only.

All 19,338 committed line-break and 766 grapheme cases remain covered, together
with the unchanged 5,732 bidi character and 7,670 bidi class samples. Full bidi
files can be run with `RUSTIC_UCD_DIR=<dir> cargo test -p rustic-text --test bidi
-- --ignored`; this does not imply full CSS Text WPT conformance. `text-shaping`
fuzzes source partitions/graphemes/glyph bounds/positions, while `text-sfnt`
mutates the formats and accepted GSUB/GPOS tables. Resource manifests preserve
licenses, exact sources and output digests. `tools/check_repository.py` verifies
them alongside the reviewed dependency graph.

Specification basis: Unicode 17 UAX #9/#14/#29; CSS Writing Modes 3 §2;
[CSS Text 3 CR draft, 14 August 2026](https://www.w3.org/TR/2026/CRD-css-text-3-20260814/)
§4–§9; CSS Text 4 §3–§5; CSS Fonts 4 §4–§7; CSS Fonts 5 §4.6. M3 catalog
completion covers the declared static pipeline; native host acceptance is M8
and broader text conformance is M9.
