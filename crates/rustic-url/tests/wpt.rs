use rustic_url::{ParseError, Url};

#[path = "fixtures/wpt_cases.rs"]
mod cases;

struct Case {
    index: usize,
    input: &'static str,
    base: Option<&'static str>,
    expected: Option<Expected>,
}

struct Expected {
    href: &'static str,
    protocol: &'static str,
    username: &'static str,
    password: &'static str,
    host: &'static str,
    hostname: &'static str,
    port: &'static str,
    pathname: &'static str,
    search: &'static str,
    hash: &'static str,
    origin: Option<&'static str>,
}

fn run(case: &Case) -> Result<Url, ParseError> {
    let base = case.base.map(|base| Url::parse(base, None)).transpose()?;
    Url::parse(case.input, base.as_ref())
}

fn compare(case: &Case) -> Vec<String> {
    let mut failures = Vec::new();
    match (run(case), &case.expected) {
        (Err(error), Some(_)) => failures.push(format!("unexpected error: {error}")),
        (Ok(url), None) => {
            failures.push(format!("accepted an expected failure: {}", url.serialize()))
        }
        (Err(_), None) => {}
        (Ok(url), Some(expected)) => {
            let hostname = url.host().map(|host| host.serialize()).unwrap_or_default();
            let port = url.port().map(|port| port.to_string()).unwrap_or_default();
            let host = if port.is_empty() {
                hostname.clone()
            } else {
                format!("{hostname}:{port}")
            };
            let search = url
                .query()
                .filter(|query| !query.is_empty())
                .map(|query| format!("?{query}"))
                .unwrap_or_default();
            let hash = url
                .fragment()
                .filter(|fragment| !fragment.is_empty())
                .map(|fragment| format!("#{fragment}"))
                .unwrap_or_default();
            for (field, actual, expected) in [
                ("href", url.serialize(), expected.href),
                ("protocol", format!("{}:", url.scheme()), expected.protocol),
                ("username", url.username().to_owned(), expected.username),
                ("password", url.password().to_owned(), expected.password),
                ("host", host, expected.host),
                ("hostname", hostname, expected.hostname),
                ("port", port, expected.port),
                ("pathname", url.pathname(), expected.pathname),
                ("search", search, expected.search),
                ("hash", hash, expected.hash),
            ] {
                if actual != expected {
                    failures.push(format!("{field}: expected {expected:?}, got {actual:?}"));
                }
            }
            if let Some(expected) = expected.origin {
                let actual = url.origin().serialize();
                if actual != expected {
                    failures.push(format!("origin: expected {expected:?}, got {actual:?}"));
                }
            }
            if Url::parse(&url.serialize(), None).as_ref() != Ok(&url) {
                failures.push("record changed after serialization/reparse".into());
            }
        }
    }
    failures
}

#[test]
fn pinned_upstream_url_subset_has_no_unexpected_failures() {
    assert_eq!(cases::CASES.len(), cases::SELECTED);
    assert_eq!(
        cases::CASES
            .iter()
            .filter(|case| case.expected.is_some())
            .count(),
        cases::POSITIVE
    );
    assert_eq!(cases::POSITIVE + cases::NEGATIVE, cases::SELECTED);
    let mut failed_cases = Vec::new();
    for case in cases::CASES {
        let failures = compare(case);
        if !failures.is_empty() {
            failed_cases.push(format!(
                "upstream array index {} input {:?}, base {:?}: {}",
                case.index,
                case.input,
                case.base,
                failures.join("; ")
            ));
        }
    }
    assert!(
        failed_cases.is_empty(),
        "{} / {} selected cases failed:\n{}",
        failed_cases.len(),
        cases::SELECTED,
        failed_cases.join("\n")
    );
    println!(
        "{} pinned cases passed: {} positive and {} negative",
        cases::SELECTED,
        cases::POSITIVE,
        cases::NEGATIVE
    );
}

#[test]
fn diagnostic_parsing_matches_plain_parsing_for_every_case() {
    // Upstream records no expected validation errors, and canonical hrefs are not
    // always valid URL strings (credentials, stray `%`), so only the result and
    // offset invariants are checked here; tests/diagnostics.rs pins the kinds.
    let parser = rustic_url::UrlParser::default();
    for case in cases::CASES {
        let base = case.base.map(|base| Url::parse(base, None).unwrap());
        let report = parser.parse_with_diagnostics(case.input, base.as_ref());
        assert_eq!(
            report.result(),
            run(case).as_ref().map_err(|error| *error),
            "upstream array index {}",
            case.index
        );
        for diagnostic in report.diagnostics() {
            assert!(case.input.is_char_boundary(diagnostic.offset()));
        }
        if case.expected.is_none() {
            assert!(
                !report.diagnostics().is_empty() || report.result().is_ok(),
                "upstream array index {}: failure without a diagnostic",
                case.index
            );
        }
    }
}

#[path = "fixtures/setters_cases.rs"]
mod setters_cases;

struct SetterCase {
    setter: &'static str,
    index: usize,
    href: &'static str,
    new_value: &'static str,
    expected: &'static [(&'static str, &'static str)],
}

fn component_value(url: &Url, field: &str) -> String {
    match field {
        "href" => url.serialize(),
        "protocol" => format!("{}:", url.scheme()),
        "username" => url.username().to_owned(),
        "password" => url.password().to_owned(),
        "host" => {
            let hostname = url.host().map(|host| host.serialize()).unwrap_or_default();
            match url.port() {
                Some(port) => format!("{hostname}:{port}"),
                None => hostname,
            }
        }
        "hostname" => url.host().map(|host| host.serialize()).unwrap_or_default(),
        "port" => url.port().map(|port| port.to_string()).unwrap_or_default(),
        "pathname" => url.pathname(),
        "search" => url
            .query()
            .filter(|query| !query.is_empty())
            .map(|query| format!("?{query}"))
            .unwrap_or_default(),
        "hash" => url
            .fragment()
            .filter(|fragment| !fragment.is_empty())
            .map(|fragment| format!("#{fragment}"))
            .unwrap_or_default(),
        other => panic!("unexpected URL getter field {other:?}"),
    }
}

#[test]
fn pinned_wpt_url_setters_have_no_unexpected_failures() {
    use rustic_url::{UrlComponent, UrlParser};

    assert_eq!(setters_cases::CASES.len(), setters_cases::SELECTED);
    let parser = UrlParser::default();
    let mut failed_cases = Vec::new();
    for case in setters_cases::CASES {
        let initial = match parser.parse(case.href, None) {
            Ok(url) => url,
            Err(error) => {
                failed_cases.push(format!(
                    "{}[{}] initial href {:?}: unexpected parse error {error}",
                    case.setter, case.index, case.href
                ));
                continue;
            }
        };
        let updated = match case.setter {
            "href" => match parser.parse(case.new_value, None) {
                Ok(url) => url,
                Err(error) => {
                    failed_cases.push(format!(
                        "href[{}] {:?} -> {:?}: unexpected parse error {error}",
                        case.index, case.href, case.new_value
                    ));
                    continue;
                }
            },
            setter => {
                let component = match setter {
                    "protocol" => UrlComponent::Protocol,
                    "username" => UrlComponent::Username,
                    "password" => UrlComponent::Password,
                    "host" => UrlComponent::Host,
                    "hostname" => UrlComponent::Hostname,
                    "port" => UrlComponent::Port,
                    "pathname" => UrlComponent::Pathname,
                    "search" => UrlComponent::Search,
                    "hash" => UrlComponent::Hash,
                    other => panic!("unexpected setter {other:?}"),
                };
                match parser.with_component(&initial, component, case.new_value) {
                    Ok(url) => url,
                    Err(error) => {
                        failed_cases.push(format!(
                            "{}[{}] {:?} = {:?}: unexpected error {error}",
                            case.setter, case.index, case.href, case.new_value
                        ));
                        continue;
                    }
                }
            }
        };
        let mut mismatches = Vec::new();
        for &(field, expected) in case.expected {
            let actual = component_value(&updated, field);
            if actual != expected {
                mismatches.push(format!("{field}: expected {expected:?}, got {actual:?}"));
            }
        }
        if !mismatches.is_empty() {
            failed_cases.push(format!(
                "{}[{}] href {:?}, new_value {:?}: {}",
                case.setter,
                case.index,
                case.href,
                case.new_value,
                mismatches.join("; ")
            ));
        }
    }
    assert!(
        failed_cases.is_empty(),
        "{} / {} pinned WPT setter cases failed:\n{}",
        failed_cases.len(),
        setters_cases::SELECTED,
        failed_cases.join("\n")
    );
}
