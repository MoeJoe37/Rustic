#!/usr/bin/env python3
"""Generate rustic-js's Unicode identifier, whitespace and property tables.

ECMAScript source text (ECMA-262 §12) needs three Unicode properties:
ID_Start and ID_Continue for identifier names (§12.7) and General_Category
Zs for the `USP` whitespace class (§12.2). RegExp Unicode property escapes
(§22.2.2.9, tables 67 to 69) need General_Category, Script,
Script_Extensions, the binary properties of table 68 and the properties of
strings of table 69. Inputs are exact Unicode 17.0.0 files from the same
pinned github.com/unicode-org/unicodetools revision as the IDNA and text
data. Every input is verified against the SHA-256 recorded in the committed
manifest before anything is generated.

Download the inputs (URLs are in SOURCES and the manifest) into one directory:

    python3 tools/generate_js_data.py --source-dir /tmp/ucd
    python3 tools/generate_js_data.py --source-dir /tmp/ucd --check

Outputs: crates/rustic-js/src/unicode/tables.rs and
crates/rustic-js/src/unicode/properties.rs (sorted inclusive ranges).
"""

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]
TABLES = ROOT / "crates/rustic-js/src/unicode/tables.rs"
PROPERTIES = ROOT / "crates/rustic-js/src/unicode/properties.rs"
MANIFEST = ROOT / "crates/rustic-js/tests/fixtures/js_data_manifest.json"

_SPEC = importlib.util.spec_from_file_location(
    "rustic_idna_data", Path(__file__).resolve().parent / "generate_idna_data.py")
idna = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(idna)

UNICODE_VERSION = idna.UNICODE_VERSION
UCD = f"{idna.UNICODE_BASE}/ucd/{UNICODE_VERSION}"
EMOJI = f"{idna.UNICODE_BASE}/emoji/{UNICODE_VERSION.rsplit('.', 1)[0]}"

SOURCES = {
    "DerivedCoreProperties.txt": f"{UCD}/DerivedCoreProperties.txt",
    "DerivedGeneralCategory.txt": f"{UCD}/extracted/DerivedGeneralCategory.txt",
    "DerivedBinaryProperties.txt": f"{UCD}/extracted/DerivedBinaryProperties.txt",
    "DerivedNormalizationProps.txt": f"{UCD}/DerivedNormalizationProps.txt",
    "PropList.txt": f"{UCD}/PropList.txt",
    "PropertyAliases.txt": f"{UCD}/PropertyAliases.txt",
    "PropertyValueAliases.txt": f"{UCD}/PropertyValueAliases.txt",
    "Scripts.txt": f"{UCD}/Scripts.txt",
    "ScriptExtensions.txt": f"{UCD}/ScriptExtensions.txt",
    "emoji-data.txt": f"{UCD}/emoji/emoji-data.txt",
    "emoji-sequences.txt": f"{EMOJI}/emoji-sequences.txt",
    "emoji-zwj-sequences.txt": f"{EMOJI}/emoji-zwj-sequences.txt",
}

# ECMA-262 table 68, "Binary Unicode property aliases": the binary
# properties a pattern may name. Aliases come from PropertyAliases.txt.
BINARY = [
    "ASCII", "ASCII_Hex_Digit", "Alphabetic", "Any", "Assigned",
    "Bidi_Control", "Bidi_Mirrored", "Case_Ignorable", "Cased",
    "Changes_When_Casefolded", "Changes_When_Casemapped",
    "Changes_When_Lowercased", "Changes_When_NFKC_Casefolded",
    "Changes_When_Titlecased", "Changes_When_Uppercased", "Dash",
    "Default_Ignorable_Code_Point", "Deprecated", "Diacritic", "Emoji",
    "Emoji_Component", "Emoji_Modifier", "Emoji_Modifier_Base",
    "Emoji_Presentation", "Extended_Pictographic", "Extender",
    "Grapheme_Base", "Grapheme_Extend", "Hex_Digit", "IDS_Binary_Operator",
    "IDS_Trinary_Operator", "ID_Continue", "ID_Start", "Ideographic",
    "Join_Control", "Logical_Order_Exception", "Lowercase", "Math",
    "Noncharacter_Code_Point", "Pattern_Syntax", "Pattern_White_Space",
    "Quotation_Mark", "Radical", "Regional_Indicator", "Sentence_Terminal",
    "Soft_Dotted", "Terminal_Punctuation", "Unified_Ideograph", "Uppercase",
    "Variation_Selector", "White_Space", "XID_Continue", "XID_Start",
]

# Files the binary properties of table 68 are read from.
BINARY_FILES = [
    "DerivedCoreProperties.txt", "PropList.txt", "DerivedBinaryProperties.txt",
    "DerivedNormalizationProps.txt", "emoji-data.txt",
]

# ECMA-262 table 69, "Binary Unicode properties of strings". RGI_Emoji is
# the union of the others and is built at run time.
STRING_PROPERTIES = [
    "Basic_Emoji", "Emoji_Keycap_Sequence", "RGI_Emoji_Modifier_Sequence",
    "RGI_Emoji_Flag_Sequence", "RGI_Emoji_Tag_Sequence",
    "RGI_Emoji_ZWJ_Sequence",
]

# The General_Category groups of PropertyValueAliases.txt's comments.
GC_GROUPS = {
    "C": ["Cc", "Cf", "Cn", "Co", "Cs"],
    "L": ["Lu", "Ll", "Lt", "Lm", "Lo"],
    "LC": ["Lu", "Ll", "Lt"],
    "M": ["Mn", "Mc", "Me"],
    "N": ["Nd", "Nl", "No"],
    "P": ["Pc", "Pd", "Ps", "Pe", "Pi", "Pf", "Po"],
    "S": ["Sm", "Sc", "Sk", "So"],
    "Z": ["Zs", "Zl", "Zp"],
}


def data_lines(text):
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            yield [field.strip() for field in line.split(";")]


def parse_range(field):
    if ".." in field:
        lo, hi = field.split("..")
        return int(lo, 16), int(hi, 16)
    value = int(field, 16)
    return value, value


def merged(ranges):
    out = []
    for lo, hi in sorted(ranges):
        if out and lo <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], hi))
        else:
            out.append((lo, hi))
    return out


def property_ranges(text, name):
    return merged(parse_range(f[0]) for f in data_lines(text) if len(f) >= 2 and f[1] == name)


def value_aliases(text, prop):
    """Each value of `prop` in PropertyValueAliases.txt: all its names."""
    out = []
    for f in data_lines(text):
        if f[0] == prop:
            out.append([name for name in f[1:] if name])
    return out


def property_aliases(text):
    """Long name -> every name of a property, from PropertyAliases.txt."""
    out = {}
    for f in data_lines(text):
        out[f[1]] = list(dict.fromkeys([f[1], *f]))
    return out


def complement(ranges):
    out, nxt = [], 0
    for lo, hi in ranges:
        if lo > nxt:
            out.append((nxt, lo - 1))
        nxt = hi + 1
    if nxt <= 0x10FFFF:
        out.append((nxt, 0x10FFFF))
    return out


def sequences(text, kind):
    """Single code points (as ranges) and longer sequences of `kind`."""
    singles, seqs = [], []
    for f in data_lines(text):
        if len(f) < 2 or f[1] != kind:
            continue
        points = f[0].split()
        if len(points) == 1:
            singles.append(parse_range(points[0]))
        else:
            seqs.append([int(p, 16) for p in points])
    return merged(singles), sorted(seqs)


def rust_name(name):
    return re.sub(r"[^A-Za-z0-9]", "_", name).upper()


def render_ranges(lines, name, ranges):
    lines.append(f"static {name}: [(u32, u32); {len(ranges)}] = [")
    for lo, hi in ranges:
        lines.append(f"    (0x{lo:04X}, 0x{hi:04X}),")
    lines.append("];")


def render_properties(text):
    gc_text = text["DerivedGeneralCategory.txt"]
    pva = text["PropertyValueAliases.txt"]
    aliases = property_aliases(text["PropertyAliases.txt"])
    leaves = {}
    for f in data_lines(gc_text):
        leaves.setdefault(f[1], []).append(parse_range(f[0]))
    leaves = {k: merged(v) for k, v in leaves.items()}
    lines = [
        "// @generated by tools/generate_js_data.py from Unicode "
        f"{UNICODE_VERSION}; do not edit.",
        "//",
        "// RegExp Unicode property escapes (ECMA-262 §22.2.2.9): sorted,",
        "// merged, inclusive code point ranges, with every name a pattern may",
        "// use for them.",
        "",
        "/// Every name of a property value, then its code points.",
        "pub(crate) type Named = (&'static [&'static str], &'static [(u32, u32)]);",
        "/// Every name of a script, then its Script and Script_Extensions code points.",
        "pub(crate) type Script = (",
        "    &'static [&'static str],",
        "    &'static [(u32, u32)],",
        "    &'static [(u32, u32)],",
        ");",
        "/// A property of strings: its name, single code points and sequences.",
        "pub(crate) type Strings = (&'static str, &'static [(u32, u32)], &'static [u32]);",
    ]
    gc_entries = []
    for names in value_aliases(pva, "gc"):
        short = names[0]
        parts = GC_GROUPS.get(short, [short])
        ranges = merged(r for part in parts for r in leaves.get(part, []))
        ident = "GC_" + rust_name(short)
        lines.append("")
        render_ranges(lines, ident, ranges)
        gc_entries.append((names, ident))
    script_ranges = {}
    for f in data_lines(text["Scripts.txt"]):
        script_ranges.setdefault(f[1], []).append(parse_range(f[0]))
    sc_values = value_aliases(pva, "sc")
    short_to_long = {names[0]: names[1] for names in sc_values}
    extensions = []
    for f in data_lines(text["ScriptExtensions.txt"]):
        extensions.append((parse_range(f[0]), [short_to_long[s] for s in f[1].split()]))
    # Code points Scripts.txt does not list are Unknown (Zzzz).
    script_ranges["Unknown"] = complement(merged(r for v in script_ranges.values() for r in v))
    script_entries = []
    for names in sc_values:
        long = names[1]
        sc = merged(script_ranges.get(long, []))
        # Script_Extensions is Script except where ScriptExtensions.txt
        # lists a code point, which then has exactly the listed scripts.
        listed = merged(r for r, _ in extensions)
        scx = merged(
            [(max(lo, a), min(hi, b)) for lo, hi in sc for a, b in complement(listed)
             if max(lo, a) <= min(hi, b)]
            + [r for r, scripts in extensions if long in scripts])
        ident = "SC_" + rust_name(names[0])
        lines.append("")
        render_ranges(lines, ident, sc)
        lines.append("")
        render_ranges(lines, ident + "_X", scx)
        script_entries.append((names, ident))
    binary_entries = []
    for name in BINARY:
        if name == "Any":
            ranges = [(0, 0x10FFFF)]
        elif name == "ASCII":
            ranges = [(0, 0x7F)]
        elif name == "Assigned":
            ranges = complement(leaves["Cn"])
        else:
            ranges = merged(r for file in BINARY_FILES
                            for r in property_ranges(text[file], name))
            if not ranges:
                sys.exit(f"binary property {name} has no code points")
        ident = "BIN_" + rust_name(name)
        lines.append("")
        render_ranges(lines, ident, ranges)
        binary_entries.append((aliases.get(name, [name]), ident))
    string_entries = []
    for name in STRING_PROPERTIES:
        source = "emoji-zwj-sequences.txt" if "ZWJ" in name else "emoji-sequences.txt"
        singles, seqs = sequences(text[source], name)
        if not singles and not seqs:
            sys.exit(f"property of strings {name} is empty")
        ident = "STR_" + rust_name(name)
        lines.append("")
        render_ranges(lines, ident, singles)
        flat = []
        for seq in seqs:
            flat.append(len(seq))
            flat.extend(seq)
        lines.append("")
        lines.append(f"static {ident}_SEQ: [u32; {len(flat)}] = [")
        for i in range(0, len(flat), 8):
            lines.append("    " + " ".join(f"0x{v:X}," for v in flat[i:i + 8]))
        lines.append("];")
        string_entries.append((name, ident))

    def names_list(names):
        return "&[" + ", ".join(f'"{n}"' for n in dict.fromkeys(names)) + "]"

    lines.append("")
    lines.append("/// General_Category values and groups: every name, then the ranges.")
    lines.append("pub(crate) static GENERAL_CATEGORY: &[Named] = &[")
    for names, ident in gc_entries:
        lines.append(f"    ({names_list(names)}, &{ident}),")
    lines.append("];")
    lines.append("")
    lines.append("/// Script values: every name, then Script and Script_Extensions ranges.")
    lines.append("pub(crate) static SCRIPTS: &[Script] = &[")
    for names, ident in script_entries:
        lines.append(f"    ({names_list(names)}, &{ident}, &{ident}_X),")
    lines.append("];")
    lines.append("")
    lines.append("/// The binary properties of table 68: every name, then the ranges.")
    lines.append("pub(crate) static BINARY: &[Named] = &[")
    for names, ident in binary_entries:
        lines.append(f"    ({names_list(names)}, &{ident}),")
    lines.append("];")
    lines.append("")
    lines.append("/// The properties of strings of table 69 but RGI_Emoji: the name, single")
    lines.append("/// code points, then sequences, each preceded by its length.")
    lines.append("pub(crate) static STRINGS: &[Strings] = &[")
    for name, ident in string_entries:
        lines.append(f'    ("{name}", &{ident}, &{ident}_SEQ),')
    lines.append("];")
    return "\n".join(lines) + "\n"


def render(tables):
    lines = [
        "// @generated by tools/generate_js_data.py from Unicode "
        f"{UNICODE_VERSION}; do not edit.",
        "//",
        "// Sorted, merged, inclusive code point ranges.",
        "",
        f"pub(crate) const UNICODE_VERSION: &str = \"{UNICODE_VERSION}\";",
    ]
    for name, ranges in tables:
        lines.append("")
        lines.append(f"pub(crate) static {name}: [(u32, u32); {len(ranges)}] = [")
        for lo, hi in ranges:
            lines.append(f"    (0x{lo:04X}, 0x{hi:04X}),")
        lines.append("];")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--source-dir", type=Path, required=True)
    parser.add_argument("--check", action="store_true",
                        help="verify the committed output instead of writing it")
    args = parser.parse_args()

    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    text = {}
    for name in SOURCES:
        data = (args.source_dir / name).read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        if digest != manifest["sources"][name]["sha256"]:
            sys.exit(f"{name}: SHA-256 {digest} does not match the manifest")
        text[name] = data.decode("utf-8")

    core = text["DerivedCoreProperties.txt"]
    tables = [
        ("ID_START", property_ranges(core, "ID_Start")),
        ("ID_CONTINUE", property_ranges(core, "ID_Continue")),
        ("SPACE_SEPARATOR", property_ranges(text["DerivedGeneralCategory.txt"], "Zs")),
    ]
    outputs = {
        TABLES: render(tables).encode("utf-8"),
        PROPERTIES: render_properties(text).encode("utf-8"),
    }
    digests = {str(path.relative_to(ROOT)): hashlib.sha256(data).hexdigest()
               for path, data in outputs.items()}
    if args.check:
        for path, data in outputs.items():
            key = str(path.relative_to(ROOT))
            if path.read_bytes() != data or manifest["outputs"].get(key) != digests[key]:
                sys.exit(f"{key} is stale; rerun without --check")
            print(f"{key} is current")
        return
    for path, data in outputs.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    manifest["outputs"] = digests
    MANIFEST.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {', '.join(digests)} ({', '.join(f'{n}: {len(r)} ranges' for n, r in tables)})")


if __name__ == "__main__":
    main()
