#!/usr/bin/env python3
"""Rebuild Rustic's original CC0 variable and color font fixtures
(`text.color`, M9) in crates/rustic-text/tests/fonts/color/.

Requires FontTools (4.69.1 was used). Run it from a scratch virtual
environment, never install into the repository:

    python3 -m venv /tmp/ftvenv && /tmp/ftvenv/bin/pip install fonttools==4.69.1
    /tmp/ftvenv/bin/python tools/generate_color_fonts.py

Fonts:

- RusticVariableTest.ttf: TrueType with `wght` (100..900, default 400) and
  `opsz` (8..72, default 12) axes. The `x` glyph is a box whose advance
  is 400 at wght 100, 500 at 400 and 700 at 900 (450 at opsz 72), whose
  ink is 100 units narrower than its advance. `ss01` substitutes `A` for
  `x`. HVAR carries the advances.
- RusticColorTest.ttf: COLR (v0 and v1) and CPAL. Base glyphs `A`-`G`
  (advance 1000) are drawn from `sq` (the box 50,0-850,800) and `dot`
  (300,200-700,600):
  `A` COLRv0 layers sq (palette entry 0) under dot (entry 1);
  `B` sq with a linear gradient entry 0 to entry 1 from x 100 to 900;
  `C` sq with a radial gradient entry 0 to entry 1 from the centre
  (500,400) out to radius 400; `D` sq with a sweep gradient entry 0 to
  entry 1 around (500,400); `E` dot (entry 1) composited with `multiply`
  over sq (entry 2); `F` sq in the foreground color (entry 0xFFFF);
  `G` dot (entry 0) translated by (200, 0).
  Palettes: 0 = red, blue, green; 1 (dark backgrounds) = yellow, cyan,
  white; 2 (light backgrounds) = black, gray, navy.
  `H` and `I` have SVG glyphs only (`SVG ` table; user space is font
  units with y down): `H` (plain document) is a red box 50,-800-850,0
  with a `context-fill` box 300,-600-700,-200 on it; `I` (gzip-compressed
  document) is the same outer box in green, inherited from its group,
  with that inner box cut out by `fill-rule: evenodd`.
"""
from pathlib import Path
import hashlib
import json

from fontTools.designspaceLib import AxisDescriptor, DesignSpaceDocument, SourceDescriptor
from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools import varLib
from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.ttLib import newTable
from fontTools.ttLib.tables.S_V_G_ import SVGDocument

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'crates/rustic-text/tests/fonts/color'
EPOCH = 2082844800  # 1970-01-01 in head-table seconds, for reproducible bytes


def box(width, top=700):
    pen = TTGlyphPen(None)
    if width > 0:
        pen.moveTo((50, 0))
        pen.lineTo((50, top))
        pen.lineTo((50 + width, top))
        pen.lineTo((50 + width, 0))
        pen.closePath()
    return pen.glyph()


def variable_master(x_advance, a_advance):
    order = ['.notdef', 'space', 'x', 'A']
    advances = {'.notdef': 500, 'space': 250, 'x': x_advance, 'A': a_advance}
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap({32: 'space', 120: 'x', 65: 'A'})
    fb.setupGlyf({
        '.notdef': box(400),
        'space': box(0),
        'x': box(x_advance - 100, 500),
        'A': box(a_advance - 100),
    })
    fb.setupHorizontalMetrics({n: (advances[n], 50) for n in order})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupNameTable({
        'familyName': 'Rustic Variable Test',
        'styleName': 'Regular',
        'psName': 'RusticVariableTest-Regular',
        'fullName': 'Rustic Variable Test Regular',
        'version': 'Version 1.000',
    })
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800,
                usWinDescent=200, sxHeight=500, sCapHeight=700, usWeightClass=400)
    fb.setupPost()
    addOpenTypeFeaturesFromString(fb.font, '''
        languagesystem DFLT dflt;
        feature ss01 { sub x by A; } ss01;
    ''')
    return fb.font


def variable_font():
    doc = DesignSpaceDocument()
    for tag, name, lo, default, hi in [('wght', 'Weight', 100, 400, 900),
                                       ('opsz', 'Optical size', 8, 12, 72)]:
        axis = AxisDescriptor()
        axis.tag, axis.name = tag, name
        axis.minimum, axis.default, axis.maximum = lo, default, hi
        doc.addAxis(axis)
    masters = [
        ({'Weight': 400, 'Optical size': 12}, variable_master(500, 600)),
        ({'Weight': 100, 'Optical size': 12}, variable_master(400, 500)),
        ({'Weight': 900, 'Optical size': 12}, variable_master(700, 800)),
        ({'Weight': 400, 'Optical size': 72}, variable_master(450, 550)),
    ]
    for i, (location, font) in enumerate(masters):
        source = SourceDescriptor()
        source.font = font
        source.location = location
        source.name = f'master{i}'
        doc.addSource(source)
    font, _, _ = varLib.build(doc)
    font['head'].created = font['head'].modified = EPOCH
    return font


def color_font():
    bases = ['A', 'B', 'C', 'D', 'E', 'F', 'G']
    svg_bases = ['H', 'I']
    order = ['.notdef', 'space', 'sq', 'dot'] + bases + svg_bases
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap({32: 'space', **{ord(b): b for b in bases + svg_bases}})
    square = box(800, 800)
    pen = TTGlyphPen(None)
    pen.moveTo((300, 200))
    pen.lineTo((300, 600))
    pen.lineTo((700, 600))
    pen.lineTo((700, 200))
    pen.closePath()
    glyphs = {'.notdef': box(400), 'space': box(0), 'sq': square, 'dot': pen.glyph()}
    glyphs.update({b: box(800, 800) for b in bases + svg_bases})
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics({n: (250 if n == 'space' else 1000, 0) for n in order})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupNameTable({
        'familyName': 'Rustic Color Test',
        'styleName': 'Regular',
        'psName': 'RusticColorTest-Regular',
        'fullName': 'Rustic Color Test Regular',
        'version': 'Version 1.000',
    })
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800,
                usWinDescent=200, sxHeight=500, sCapHeight=700)
    fb.setupPost()

    def solid(index):
        return {'Format': 2, 'PaletteIndex': index, 'Alpha': 1.0}

    def glyph(name, paint):
        return {'Format': 10, 'Glyph': name, 'Paint': paint}

    def line(extend='pad'):
        return {'Extend': extend, 'ColorStop': [
            {'StopOffset': 0.0, 'PaletteIndex': 0, 'Alpha': 1.0},
            {'StopOffset': 1.0, 'PaletteIndex': 1, 'Alpha': 1.0},
        ]}

    color_glyphs = {
        'A': [('sq', 0), ('dot', 1)],
        'B': glyph('sq', {'Format': 4, 'ColorLine': line(), 'x0': 100, 'y0': 0,
                          'x1': 900, 'y1': 0, 'x2': 100, 'y2': 800}),
        'C': glyph('sq', {'Format': 6, 'ColorLine': line(), 'x0': 500, 'y0': 400,
                          'r0': 0, 'x1': 500, 'y1': 400, 'r1': 400}),
        'D': glyph('sq', {'Format': 8, 'ColorLine': line(), 'centerX': 500,
                          'centerY': 400, 'startAngle': 0.0, 'endAngle': 360.0}),
        'E': {'Format': 32, 'SourcePaint': glyph('dot', solid(1)),
              'CompositeMode': 'multiply', 'BackdropPaint': glyph('sq', solid(2))},
        'F': glyph('sq', solid(0xFFFF)),
        'G': {'Format': 14, 'dx': 200, 'dy': 0, 'Paint': glyph('dot', solid(0))},
    }
    fb.font['COLR'] = buildCOLR(color_glyphs, glyphMap=fb.font.getReverseGlyphMap())
    fb.font['CPAL'] = buildCPAL(
        [
            [(1, 0, 0, 1), (0, 0, 1, 1), (0, 1, 0, 1)],
            [(1, 1, 0, 1), (0, 1, 1, 1), (1, 1, 1, 1)],
            [(0, 0, 0, 1), (0.5, 0.5, 0.5, 1), (0, 0, 0.5, 1)],
        ],
        paletteTypes=[0, 2, 1],
    )
    svg = newTable('SVG ')
    h, i = order.index('H'), order.index('I')
    svg.docList = [
        SVGDocument(
            '<svg xmlns="http://www.w3.org/2000/svg">'
            f'<g id="glyph{h}">'
            '<rect x="50" y="-800" width="800" height="800" fill="#ff0000"/>'
            '<rect x="300" y="-600" width="400" height="400" fill="context-fill"/>'
            '</g></svg>',
            h, h, False),
        SVGDocument(
            '<svg xmlns="http://www.w3.org/2000/svg"><g fill="#00ff00">'
            f'<path id="glyph{i}" fill-rule="evenodd" '
            'd="M50 -800 H850 V0 H50 Z M300 -600 H700 V-200 H300 Z"/>'
            '</g></svg>',
            i, i, True),
    ]
    fb.font['SVG '] = svg
    fb.font['head'].created = fb.font['head'].modified = EPOCH
    return fb.font


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    fonts = {
        'RusticVariableTest.ttf': variable_font(),
        'RusticColorTest.ttf': color_font(),
    }
    outputs = []
    for name, font in fonts.items():
        path = OUT / name
        font.save(path)
        outputs.append({'path': name, 'sha256': sha(path)})
    manifest = {
        'generator': 'tools/generate_color_fonts.py',
        'fonttools': '4.69.1',
        'license': 'CC0-1.0',
        'outputs': outputs,
    }
    (OUT / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')


if __name__ == '__main__':
    main()
