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
"""
from pathlib import Path
import hashlib
import json

from fontTools.designspaceLib import AxisDescriptor, DesignSpaceDocument, SourceDescriptor
from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools import varLib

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


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    fonts = {'RusticVariableTest.ttf': variable_font()}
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
