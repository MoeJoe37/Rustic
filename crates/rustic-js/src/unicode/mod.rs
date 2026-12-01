//! Unicode properties ECMAScript source text needs (ECMA-262 §12), generated
//! from the Unicode Character Database by `tools/generate_js_data.py`.

// Generated: the generator's digest in the manifest pins its exact bytes.
#[rustfmt::skip]
mod properties;
mod tables;

/// The Unicode version of the identifier and whitespace tables.
pub const UNICODE_VERSION: &str = tables::UNICODE_VERSION;

fn in_ranges(ranges: &[(u32, u32)], cp: u32) -> bool {
    let i = ranges.partition_point(|&(_, hi)| hi < cp);
    ranges.get(i).is_some_and(|&(lo, _)| lo <= cp)
}

/// `ID_Start`, plus `$` and `_` (ECMA-262 `IdentifierStartChar`).
pub fn is_identifier_start(cp: u32) -> bool {
    match cp {
        0x24 | 0x5F => true,
        0x41..=0x5A | 0x61..=0x7A => true,
        0..=0x7F => false,
        _ => in_ranges(&tables::ID_START, cp),
    }
}

/// `ID_Continue`, plus `$`, ZWNJ and ZWJ (ECMA-262 `IdentifierPartChar`).
pub fn is_identifier_part(cp: u32) -> bool {
    match cp {
        0x24 | 0x5F | 0x200C | 0x200D => true,
        0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A => true,
        0..=0x7F => false,
        _ => in_ranges(&tables::ID_CONTINUE, cp),
    }
}

/// ECMA-262 `WhiteSpace`: TAB, VT, FF, ZWNBSP and every `Zs` code point.
pub fn is_whitespace(cp: u32) -> bool {
    matches!(cp, 0x09 | 0x0B | 0x0C | 0xFEFF) || in_ranges(&tables::SPACE_SEPARATOR, cp)
}

/// One part of a property of strings: its single code points, then its
/// longer sequences, each preceded by its length.
pub(crate) type StringsPart = (&'static [(u32, u32)], &'static [u32]);

/// What a RegExp Unicode property escape names.
pub(crate) enum Property {
    /// A property of code points: sorted, disjoint, inclusive ranges.
    Code(&'static [(u32, u32)]),
    /// A property of strings (only with the `v` flag): for each part, its
    /// single code points and its longer sequences, each sequence preceded
    /// by its length.
    Strings(Vec<StringsPart>),
}

/// `UnicodeMatchProperty` and `UnicodeMatchPropertyValue` (ECMA-262
/// §22.2.2.9.1-2): the property `\p{name}` or `\p{name=value}` names,
/// matched exactly (no loose matching), or `None` for a SyntaxError.
/// Properties of strings are found only when `strings` is set.
pub(crate) fn property(name: &str, value: Option<&str>, strings: bool) -> Option<Property> {
    let named = |names: &[&str], wanted: &str| names.contains(&wanted);
    let Some(value) = value else {
        if let Some((_, ranges)) = properties::GENERAL_CATEGORY
            .iter()
            .chain(properties::BINARY)
            .find(|(names, _)| named(names, name))
        {
            return Some(Property::Code(ranges));
        }
        if !strings {
            return None;
        }
        let parts: Vec<_> = properties::STRINGS
            .iter()
            .filter(|(n, _, _)| *n == name || name == "RGI_Emoji")
            .map(|&(_, singles, seqs)| (singles, seqs))
            .collect();
        return (!parts.is_empty()).then_some(Property::Strings(parts));
    };
    match name {
        "General_Category" | "gc" => properties::GENERAL_CATEGORY
            .iter()
            .find(|(names, _)| named(names, value))
            .map(|(_, ranges)| Property::Code(ranges)),
        "Script" | "sc" => properties::SCRIPTS
            .iter()
            .find(|(names, _, _)| named(names, value))
            .map(|(_, sc, _)| Property::Code(sc)),
        "Script_Extensions" | "scx" => properties::SCRIPTS
            .iter()
            .find(|(names, _, _)| named(names, value))
            .map(|(_, _, scx)| Property::Code(scx)),
        _ => None,
    }
}

/// ECMA-262 `LineTerminator`: LF, CR, LS and PS.
pub fn is_line_terminator(cp: u32) -> bool {
    matches!(cp, 0x0A | 0x0D | 0x2028 | 0x2029)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_disjoint_and_cover_known_characters() {
        for table in [
            &tables::ID_START[..],
            &tables::ID_CONTINUE[..],
            &tables::SPACE_SEPARATOR[..],
        ] {
            for pair in table.windows(2) {
                assert!(pair[0].0 <= pair[0].1 && pair[0].1 + 1 < pair[1].0);
            }
        }
        assert!(is_identifier_start(u32::from('é')));
        assert!(is_identifier_start(u32::from('ℵ')));
        assert!(is_identifier_start(0x2_0000)); // CJK Extension B
        assert!(!is_identifier_start(u32::from('1')));
        assert!(is_identifier_part(u32::from('1')));
        assert!(is_identifier_part(0x0301)); // combining acute accent
        assert!(!is_identifier_start(0x0301));
        assert!(!is_identifier_part(u32::from('-')));
        assert!(is_whitespace(0x3000) && is_whitespace(0xA0) && is_whitespace(0xFEFF));
        assert!(!is_whitespace(0x200B)); // ZWSP is Cf, not Zs
        assert!(is_line_terminator(0x2028) && !is_whitespace(0x2028));
    }

    #[test]
    fn property_tables_are_sorted_and_names_match_exactly() {
        let all = properties::GENERAL_CATEGORY
            .iter()
            .chain(properties::BINARY)
            .map(|(_, r)| *r)
            .chain(properties::SCRIPTS.iter().flat_map(|(_, a, b)| [*a, *b]))
            .chain(properties::STRINGS.iter().map(|(_, r, _)| *r));
        for table in all {
            for pair in table.windows(2) {
                assert!(pair[0].0 <= pair[0].1 && pair[0].1 + 1 < pair[1].0);
            }
        }
        let code = |name, value| match property(name, value, false) {
            Some(Property::Code(r)) => r,
            _ => panic!("{name} {value:?}"),
        };
        assert!(in_ranges(code("Lu", None), 0x41));
        assert!(in_ranges(code("gc", Some("Letter")), 0x4E00));
        assert!(!in_ranges(code("L", None), 0x30));
        assert!(in_ranges(code("Script", Some("Greek")), 0x3B1));
        // U+0951 DEVANAGARI STRESS SIGN UDATTA is Inherited, but its
        // extensions name several Indic scripts and not Inherited.
        assert!(in_ranges(code("sc", Some("Zinh")), 0x951));
        assert!(!in_ranges(code("scx", Some("Zinh")), 0x951));
        assert!(in_ranges(code("scx", Some("Beng")), 0x951));
        assert!(in_ranges(code("Alpha", None), u32::from('é')));
        assert!(in_ranges(code("Any", None), 0x10FFFF));
        assert!(!in_ranges(code("Assigned", None), 0x378));
        for (name, value) in [
            ("lu", None),
            ("Latin", None),
            ("Script", Some("Lu")),
            ("ASCII", Some("Yes")),
            ("General_Category", Some("Latin")),
            ("InCB", None),
            ("RGI_Emoji", None),
        ] {
            assert!(property(name, value, false).is_none(), "{name} {value:?}");
        }
        match property("RGI_Emoji", None, true) {
            Some(Property::Strings(parts)) => assert_eq!(parts.len(), properties::STRINGS.len()),
            _ => panic!("RGI_Emoji"),
        }
    }
}
