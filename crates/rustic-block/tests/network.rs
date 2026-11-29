//! Static network filtering: syntax, decision semantics, hostile input and
//! reference/indexed parity (BLK-02, BLK-07).

use rustic_block::filter::{Filter, FilterError, NetworkFilter, Pattern, parse_line, types};
use rustic_block::network::{
    DocumentState, IndexedMatcher, Matcher, ReferenceMatcher, Verdict, filter_token,
};
use rustic_block::request::BlockRequest;
use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

fn psl() -> PublicSuffixList {
    PublicSuffixList::parse("com\nco.uk\ntest\n").unwrap()
}

fn network(lines: &[&str]) -> Vec<NetworkFilter> {
    lines
        .iter()
        .map(|line| match parse_line(line) {
            Ok(Some(Filter::Network(filter))) => *filter,
            other => panic!("{line}: {other:?}"),
        })
        .collect()
}

fn request(url: &str, document: Option<&str>, kind: u32) -> BlockRequest {
    let url = Url::parse(url, None).unwrap();
    let document = document.map(|d| Url::parse(d, None).unwrap());
    BlockRequest::new(&psl(), &url, document.as_ref(), kind, "GET")
}

fn verdict(lines: &[&str], url: &str, document: &str, kind: u32) -> Verdict {
    let matcher = IndexedMatcher::new(network(lines));
    let request = request(url, Some(document), kind);
    let document_request = request_doc(document);
    let state = matcher.document_state(&document_request);
    let decision = matcher.decide(&request, &state);
    let reference = ReferenceMatcher::new(network(lines));
    let reference_state = reference.document_state(&document_request);
    assert_eq!(state, reference_state);
    assert_eq!(decision, reference.decide(&request, &reference_state));
    decision.verdict
}

fn request_doc(document: &str) -> BlockRequest {
    request(document, None, types::DOCUMENT)
}

const PAGE: &str = "https://news.example.com/article";

#[test]
fn patterns_anchor_and_separate() {
    let block =
        |filter: &str, url: &str| verdict(&[filter], url, PAGE, types::SCRIPT) == Verdict::Block;
    assert!(block("||ads.com^", "https://ads.com/x.js"));
    assert!(block("||ads.com^", "https://cdn.ads.com/x.js"));
    assert!(!block("||ads.com^", "https://badads.com/x.js"));
    assert!(!block("||ads.com^", "https://ads.com.evil.net/x.js"));
    assert!(block("||ads.com^", "https://ads.com:8443/x.js"));
    assert!(block("/banner/*/img^", "https://x.net/banner/a/b/img?x"));
    assert!(block("/banner/*/img^", "https://x.net/banner/a/img"));
    assert!(!block("/banner/*/img^", "https://x.net/banner/a/imgs"));
    assert!(block("|https://x.net/a", "https://x.net/abc"));
    assert!(!block(
        "|https://x.net/a",
        "https://y.net/?u=https://x.net/a"
    ));
    assert!(block("swf|", "https://x.net/movie.swf"));
    assert!(!block("swf|", "https://x.net/movie.swf?x"));
    assert!(block("/\\/ad[0-9]+\\.js/", "https://x.net/ad12.js"));
    assert!(!block("/\\/ad[0-9]+\\.js/", "https://x.net/ad.js"));
    assert!(block("/AdFrame.", "https://x.net/adframe.html"));
    assert!(!block("/AdFrame.$match-case", "https://x.net/adframe.html"));
    assert!(block("/AdFrame.$match-case", "https://x.net/AdFrame.html"));
}

#[test]
fn options_constrain_requests() {
    let v =
        |lines: &[&str], url: &str, document: &str, kind: u32| verdict(lines, url, document, kind);
    // Types.
    assert_eq!(
        v(&["||t.com^$image"], "https://t.com/p", PAGE, types::SCRIPT),
        Verdict::Allow
    );
    assert_eq!(
        v(&["||t.com^$image"], "https://t.com/p", PAGE, types::IMAGE),
        Verdict::Block
    );
    assert_eq!(
        v(&["||t.com^$~image"], "https://t.com/p", PAGE, types::IMAGE),
        Verdict::Allow
    );
    assert_eq!(
        v(&["||t.com^$~image"], "https://t.com/p", PAGE, types::SCRIPT),
        Verdict::Block
    );
    // Documents need `$document` (or `$all`).
    assert_eq!(
        v(
            &["||t.com^"],
            "https://t.com/",
            "https://t.com/",
            types::DOCUMENT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^$document"],
            "https://t.com/",
            "https://t.com/",
            types::DOCUMENT
        ),
        Verdict::Block
    );
    // Party.
    assert_eq!(
        v(
            &["||t.com^$3p"],
            "https://t.com/x",
            "https://t.com/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(&["||t.com^$3p"], "https://t.com/x", PAGE, types::SCRIPT),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["||t.com^$1p"],
            "https://cdn.t.com/x",
            "https://www.t.com/",
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["||t.com^$strict1p"],
            "https://cdn.t.com/x",
            "https://www.t.com/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    // Domains, entities, `to=`, `denyallow=`.
    assert_eq!(
        v(
            &["||t.com^$domain=example.com"],
            "https://t.com/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["||t.com^$domain=~news.example.com"],
            "https://t.com/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^$domain=example.*"],
            "https://t.com/x",
            "https://example.co.uk/",
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["*$script,to=t.com|~ok.t.com,domain=example.com"],
            "https://ok.t.com/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["*$script,to=t.com|~ok.t.com,domain=example.com"],
            "https://ads.t.com/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["*$3p,script,denyallow=cdn.net,domain=example.com"],
            "https://cdn.net/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["*$3p,script,denyallow=cdn.net,domain=example.com"],
            "https://other.net/x",
            PAGE,
            types::SCRIPT
        ),
        Verdict::Block
    );
    // Methods.
    assert_eq!(
        v(
            &["||t.com^$method=post"],
            "https://t.com/x",
            PAGE,
            types::XHR
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^$method=~post"],
            "https://t.com/x",
            PAGE,
            types::XHR
        ),
        Verdict::Block
    );
}

#[test]
fn exceptions_important_badfilter_and_document_options() {
    let v = |lines: &[&str], url: &str| verdict(lines, url, PAGE, types::SCRIPT);
    assert_eq!(
        v(&["||t.com^", "@@||t.com/ok^"], "https://t.com/ok/x.js"),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^$important", "@@||t.com/ok^"],
            "https://t.com/ok/x.js"
        ),
        Verdict::Block
    );
    assert_eq!(
        v(&["||t.com^", "||t.com^$badfilter"], "https://t.com/x.js"),
        Verdict::Allow
    );
    // A page exception allows everything on it, except `important`.
    assert_eq!(
        v(
            &["||t.com^", "@@||news.example.com^$document"],
            "https://t.com/x.js"
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^$important", "@@||news.example.com^$document"],
            "https://t.com/x.js"
        ),
        Verdict::Block
    );
    // `genericblock` turns off filters without a domain.
    assert_eq!(
        v(
            &["||t.com^", "@@||news.example.com^$genericblock"],
            "https://t.com/x.js"
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &[
                "||t.com^$domain=example.com",
                "@@||news.example.com^$genericblock"
            ],
            "https://t.com/x.js"
        ),
        Verdict::Block
    );
}

#[test]
fn redirects_removeparam_and_csp() {
    let v = |lines: &[&str], url: &str, kind: u32| verdict(lines, url, PAGE, kind);
    assert_eq!(
        v(
            &["||t.com/a.js$script,redirect=noop.js"],
            "https://t.com/a.js",
            types::SCRIPT
        ),
        Verdict::Redirect("noop.js".to_owned())
    );
    // `redirect-rule` only redirects what something else blocks.
    assert_eq!(
        v(
            &["||t.com/a.js$redirect-rule=noop.js"],
            "https://t.com/a.js",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    assert_eq!(
        v(
            &["||t.com^", "||t.com/a.js$redirect-rule=noop.js"],
            "https://t.com/a.js",
            types::SCRIPT
        ),
        Verdict::Redirect("noop.js".to_owned())
    );
    // Highest priority wins; exceptions cancel.
    assert_eq!(
        v(
            &["||t.com^$redirect=noop.js", "||t.com^$redirect=noop.txt:10"],
            "https://t.com/a",
            types::SCRIPT
        ),
        Verdict::Redirect("noop.txt".to_owned())
    );
    assert_eq!(
        v(
            &["||t.com^$redirect=noop.js", "@@||t.com^$redirect"],
            "https://t.com/a",
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        v(
            &["$removeparam=utm_source", "$removeparam=/^fbclid=/"],
            "https://x.net/p?a=1&utm_source=z&fbclid=q#f",
            types::XHR
        ),
        Verdict::RemoveParam("https://x.net/p?a=1#f".to_owned())
    );
    assert_eq!(
        v(
            &["$removeparam=utm_source", "@@||x.net^$removeparam"],
            "https://x.net/p?utm_source=z",
            types::XHR
        ),
        Verdict::Allow
    );
    let matcher = IndexedMatcher::new(network(&[
        "||example.com^$csp=script-src 'self'",
        "||example.com^$csp=worker-src 'none'",
        "@@||news.example.com^$csp=worker-src 'none'",
    ]));
    let document = request_doc(PAGE);
    let decision = matcher.decide(&document, &DocumentState::default());
    assert_eq!(decision.csp, vec!["script-src 'self'".to_owned()]);
}

#[test]
fn hostile_lines_are_refused_not_applied() {
    assert_eq!(parse_line("*"), Err(FilterError::TooBroad));
    assert_eq!(
        parse_line("$image,popup"),
        Ok(parse_line("$image,popup").unwrap())
    );
    assert!(matches!(
        parse_line("/(unclosed/"),
        Err(FilterError::BadRegex)
    ));
    assert!(matches!(
        parse_line("||x.com^$cname"),
        Err(FilterError::UnknownOption(_))
    ));
    assert!(matches!(
        parse_line("||x.com^$nonsense"),
        Err(FilterError::UnknownOption(_))
    ));
    assert!(matches!(
        parse_line(&"a".repeat(9000)),
        Err(FilterError::TooLong)
    ));
    assert!(matches!(
        parse_line("example.com##div{color:red}"),
        Err(FilterError::BadSelector)
    ));
    assert!(matches!(
        parse_line("##+js(set-constant, a, 1)"),
        Err(FilterError::BadScriptlet)
    ));
    assert_eq!(parse_line("! comment").unwrap(), None);
    assert_eq!(parse_line("[Adblock Plus 2.0]").unwrap(), None);
    // A catastrophic regex is bounded by the matcher's budget.
    let matcher = IndexedMatcher::new(network(&["/(a+)+$/"]));
    let url = format!("https://x.net/{}b", "a".repeat(2000));
    let request = request(&url, Some(PAGE), types::SCRIPT);
    let started = std::time::Instant::now();
    let _ = matcher.decide(&request, &DocumentState::default());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn tokens_are_whole_url_tokens() {
    let token = |line: &str| filter_token(&network(&[line])[0]);
    assert_eq!(token("||doubleclick.net^"), Some("doubleclick".to_owned()));
    assert_eq!(token("/banner/*/img^"), Some("banner".to_owned()));
    assert_eq!(token("ads*"), None);
    assert_eq!(token("*ads"), None);
    assert_eq!(token("/(ad)/"), None);
    assert!(matches!(network(&["/x/"])[0].pattern, Pattern::Regex(_)));
}

/// A deterministic generator (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

#[test]
fn indexed_matcher_agrees_with_the_reference_on_a_generated_corpus() {
    let hosts = [
        "ads.com",
        "cdn.ads.com",
        "track.net",
        "example.com",
        "news.example.com",
        "static.cdn.net",
        "x.co.uk",
    ];
    let words = [
        "ad",
        "ads",
        "banner",
        "track",
        "pixel",
        "img",
        "js",
        "api",
        "v1",
        "utm_source",
        "id",
    ];
    let separators = ["/", "^", "*", ".", "-", "?", "="];
    let options = [
        "",
        "$script",
        "$image",
        "$3p",
        "$1p",
        "$domain=example.com",
        "$domain=~news.example.com",
        "$important",
        "$redirect=noop.js",
        "$removeparam=utm_source",
        "$csp=img-src 'none'",
        "$~script",
        "$match-case",
        "$xhr,3p",
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut lines = Vec::new();
    while lines.len() < 400 {
        let mut line = String::new();
        if random.next() % 6 == 0 {
            line.push_str("@@");
        }
        match random.next() % 4 {
            0 => {
                line.push_str("||");
                line.push_str(random.pick(&hosts));
            }
            1 => line.push('|'),
            _ => {}
        }
        for _ in 0..(1 + random.next() % 3) {
            line.push_str(random.pick(&separators));
            line.push_str(random.pick(&words));
        }
        if random.next() % 3 == 0 {
            line.push('^');
        }
        line.push_str(random.pick(&options));
        if let Ok(Some(Filter::Network(_))) = parse_line(&line) {
            lines.push(line);
        }
    }
    let filters = network(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let reference = ReferenceMatcher::new(filters.clone());
    let indexed = IndexedMatcher::new(filters);
    assert!(indexed.token_count() > 10, "the index uses tokens");
    let kinds = [
        types::SCRIPT,
        types::IMAGE,
        types::XHR,
        types::SUBDOCUMENT,
        types::STYLESHEET,
    ];
    let mut decisions = std::collections::BTreeMap::new();
    for _ in 0..3000 {
        let mut url = format!("https://{}", random.pick(&hosts));
        for _ in 0..(1 + random.next() % 4) {
            url.push_str(random.pick(&["/", "/", "-", "."]));
            url.push_str(random.pick(&words));
        }
        if random.next() % 2 == 0 {
            url.push_str(&format!("?{}=1&id=2", random.pick(&words)));
        }
        let document = format!("https://{}/", random.pick(&hosts));
        let kind = kinds[(random.next() % kinds.len() as u64) as usize];
        let request = request(&url, Some(&document), kind);
        assert_eq!(
            reference.matching(&request),
            indexed.matching(&request),
            "{url} from {document}"
        );
        let state = reference.document_state(&request_doc(&document));
        let decision = reference.decide(&request, &state);
        assert_eq!(decision, indexed.decide(&request, &state));
        *decisions
            .entry(format!("{:?}", std::mem::discriminant(&decision.verdict)))
            .or_insert(0) += 1;
    }
    // The corpus exercises more than one outcome.
    assert!(decisions.len() >= 3, "{decisions:?}");
}
