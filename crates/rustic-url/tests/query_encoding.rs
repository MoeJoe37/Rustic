//! URL Standard "percent-encode after encoding": a document's legacy encoding
//! applies to the queries of special, non-WebSocket URLs only.

use rustic_base::CancellationToken;
use rustic_encoding::Encoding;
use rustic_url::{Url, UrlLimits, UrlParser};

fn parse(input: &str, base: Option<&str>, encoding: Encoding) -> String {
    let parser = UrlParser::new(UrlLimits::default(), CancellationToken::default())
        .with_query_encoding(encoding);
    let base = base.map(|base| Url::parse(base, None).unwrap());
    parser.parse(input, base.as_ref()).unwrap().serialize()
}

#[test]
fn special_queries_use_the_document_encoding() {
    let latin = Encoding::Windows1252;
    assert_eq!(
        parse("http://h/?\u{E9}\u{20AC}\u{2603}", None, latin),
        "http://h/?%E9%80%26%239731%3B"
    );
    assert_eq!(
        parse("https://h/p?a='b c'#\u{E9}", None, latin),
        "https://h/p?a=%27b%20c%27#%C3%A9"
    );
    assert_eq!(
        parse("?\u{E9}", Some("http://h/dir/page"), latin),
        "http://h/dir/page?%E9"
    );
    assert_eq!(parse("file:///x?\u{E9}", None, latin), "file:///x?%E9");
    assert_eq!(parse("http://h/\u{E9}?q", None, latin), "http://h/%C3%A9?q");
    assert_eq!(
        parse("http://h/?\u{3042}", None, Encoding::ShiftJis),
        "http://h/?%82%A0"
    );
    assert_eq!(
        parse("http://h/?\u{3042}", None, Encoding::Iso2022Jp),
        "http://h/?%1B$B$%22%1B(B"
    );
    assert_eq!(
        parse("http://h/?%E9%zz", None, Encoding::Gbk),
        "http://h/?%E9%zz"
    );
}

#[test]
fn other_urls_and_encodings_stay_utf8() {
    let latin = Encoding::Windows1252;
    assert_eq!(parse("ws://h/?\u{E9}", None, latin), "ws://h/?%C3%A9");
    assert_eq!(parse("wss://h/?\u{E9}", None, latin), "wss://h/?%C3%A9");
    assert_eq!(parse("x:/p?\u{E9}'", None, latin), "x:/p?%C3%A9'");
    assert_eq!(parse("mailto:a?\u{E9}", None, latin), "mailto:a?%C3%A9");
    // UTF-16 and replacement documents encode URLs as UTF-8.
    assert_eq!(
        parse("http://h/?\u{E9}", None, Encoding::Utf16Le),
        "http://h/?%C3%A9"
    );
    assert_eq!(
        parse("http://h/?\u{E9}", None, Encoding::Replacement),
        "http://h/?%C3%A9"
    );
    assert_eq!(
        parse("http://h/?\u{E9}", None, Encoding::Utf8),
        "http://h/?%C3%A9"
    );
    // A query copied from the base is not re-encoded.
    assert_eq!(
        parse("#f", Some("http://h/?%C3%A9"), latin),
        "http://h/?%C3%A9#f"
    );
    assert_eq!(parse("/p", Some("http://h/?x"), latin), "http://h/p");
}

#[path = "fixtures/percent_encoding_cases.rs"]
mod percent_encoding_cases;

struct PercentEncodingCase {
    index: usize,
    input: &'static str,
    encoding: &'static str,
    expected: &'static str,
    expected_fragment: &'static str,
}

#[test]
fn pinned_wpt_percent_encoding_cases_pass() {
    assert_eq!(
        percent_encoding_cases::CASES.len(),
        percent_encoding_cases::SELECTED
    );
    assert_eq!(percent_encoding_cases::RECORDS, 7);
    let mut failures = Vec::new();
    for case in percent_encoding_cases::CASES {
        let Some(encoding) = Encoding::for_label(case.encoding) else {
            failures.push(format!(
                "index {} encoding {:?}: unknown encoding label",
                case.index, case.encoding
            ));
            continue;
        };
        let parser = UrlParser::default().with_query_encoding(encoding);
        let raw = format!(
            "https://doesnotmatter.invalid/?{}#{}",
            case.input, case.input
        );
        let url = match parser.parse(&raw, None) {
            Ok(url) => url,
            Err(error) => {
                failures.push(format!(
                    "index {} encoding {:?} input {:?}: parse error {error}",
                    case.index, case.encoding, case.input
                ));
                continue;
            }
        };
        let actual_search = url
            .query()
            .filter(|query| !query.is_empty())
            .map(|query| format!("?{query}"))
            .unwrap_or_default();
        let expected_search = format!("?{}", case.expected);
        if actual_search != expected_search {
            failures.push(format!(
                "index {} encoding {:?} input {:?}: search expected {expected_search:?}, got {actual_search:?}",
                case.index, case.encoding, case.input
            ));
        }
        let actual_hash = url
            .fragment()
            .filter(|fragment| !fragment.is_empty())
            .map(|fragment| format!("#{fragment}"))
            .unwrap_or_default();
        let expected_hash = format!("#{}", case.expected_fragment);
        if actual_hash != expected_hash {
            failures.push(format!(
                "index {} encoding {:?} input {:?}: hash expected {expected_hash:?}, got {actual_hash:?}",
                case.index, case.encoding, case.input
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} / {} pinned WPT percent-encoding cases failed:\n{}",
        failures.len(),
        percent_encoding_cases::SELECTED,
        failures.join("\n")
    );
}
