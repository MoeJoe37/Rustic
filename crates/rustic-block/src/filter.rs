//! Filter-list syntax (BLK-02, BLK-03): one line at a time, into network,
//! cosmetic, scriptlet, HTML and response-header filters.
//!
//! The syntax is the one uBlock Origin documents (static network filters
//! with options, `##`/`#@#`/`#?#` cosmetic filters, `##+js()` scriptlets,
//! `##^` HTML filters and `##^responseheader()`); this is an original
//! parser for it. Every line is bounded ([`MAX_LINE_BYTES`]); a line that
//! cannot be parsed is reported, never half-applied.

use std::fmt;

/// Longest filter line accepted.
pub const MAX_LINE_BYTES: usize = 8 * 1024;
/// Longest regular-expression filter source.
pub const MAX_REGEX_BYTES: usize = 1024;

/// A request type bit.
pub type TypeMask = u32;

/// Request types, as bits of a [`TypeMask`].
pub mod types {
    use super::TypeMask;
    /// Top-level document.
    pub const DOCUMENT: TypeMask = 1;
    /// Frame document.
    pub const SUBDOCUMENT: TypeMask = 1 << 1;
    /// Style sheet.
    pub const STYLESHEET: TypeMask = 1 << 2;
    /// Script.
    pub const SCRIPT: TypeMask = 1 << 3;
    /// Image.
    pub const IMAGE: TypeMask = 1 << 4;
    /// Font.
    pub const FONT: TypeMask = 1 << 5;
    /// Plugin object.
    pub const OBJECT: TypeMask = 1 << 6;
    /// `fetch`/`XMLHttpRequest`.
    pub const XHR: TypeMask = 1 << 7;
    /// Beacon or ping.
    pub const PING: TypeMask = 1 << 8;
    /// Audio/video.
    pub const MEDIA: TypeMask = 1 << 9;
    /// WebSocket.
    pub const WEBSOCKET: TypeMask = 1 << 10;
    /// Anything else.
    pub const OTHER: TypeMask = 1 << 11;
    /// A popup window.
    pub const POPUP: TypeMask = 1 << 12;
    /// CSP violation report.
    pub const CSP_REPORT: TypeMask = 1 << 13;
    /// Every type except `popup` and `document` (the default).
    pub const DEFAULT: TypeMask = SUBDOCUMENT
        | STYLESHEET
        | SCRIPT
        | IMAGE
        | FONT
        | OBJECT
        | XHR
        | PING
        | MEDIA
        | WEBSOCKET
        | OTHER
        | CSP_REPORT;
    /// Every type (`$all`).
    pub const ALL: TypeMask = DEFAULT | DOCUMENT | POPUP;
}

/// What a filter line is.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// A network filter.
    Network(Box<NetworkFilter>),
    /// An element-hiding or procedural cosmetic filter.
    Cosmetic(CosmeticFilter),
    /// A scriptlet injection.
    Scriptlet(ScriptletFilter),
    /// An HTML filter (removes matching elements from document responses).
    Html(CosmeticFilter),
    /// A response-header removal (`##^responseheader(name)`).
    ResponseHeader {
        /// Where it applies.
        domains: Domains,
        /// The header to remove.
        header: String,
        /// Whether it is an exception.
        exception: bool,
    },
}

/// A parse failure for one line (the line is skipped).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterError {
    /// Longer than [`MAX_LINE_BYTES`].
    TooLong,
    /// An option this port does not know.
    UnknownOption(String),
    /// An option with a bad value.
    BadOption(String),
    /// A regular expression that does not compile or is too long.
    BadRegex,
    /// A cosmetic selector that is empty or unbalanced.
    BadSelector,
    /// A scriptlet call that is malformed.
    BadScriptlet,
    /// A pattern that would match every request without any constraint.
    TooBroad,
}

impl fmt::Display for FilterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => formatter.write_str("filter line is too long"),
            Self::UnknownOption(option) => write!(formatter, "unknown filter option {option}"),
            Self::BadOption(option) => write!(formatter, "invalid value for option {option}"),
            Self::BadRegex => formatter.write_str("invalid regular expression filter"),
            Self::BadSelector => formatter.write_str("invalid cosmetic selector"),
            Self::BadScriptlet => formatter.write_str("invalid scriptlet filter"),
            Self::TooBroad => formatter.write_str("filter would match every request"),
        }
    }
}

impl std::error::Error for FilterError {}

/// A hostname list (`domain=` option or cosmetic prefix): includes and
/// excludes; `name.*` entity entries match any public suffix.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Domains {
    /// Hosts it applies to (empty: every host not excluded).
    pub include: Vec<String>,
    /// Hosts it never applies to.
    pub exclude: Vec<String>,
}

impl Domains {
    fn parse(text: &str, separator: char) -> Result<Self, FilterError> {
        let mut domains = Self::default();
        for entry in text.split(separator) {
            let entry = entry.trim().to_ascii_lowercase();
            if entry.is_empty() {
                continue;
            }
            let (negated, name) = match entry.strip_prefix('~') {
                Some(name) => (true, name.to_owned()),
                None => (false, entry),
            };
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'*' | b'_'))
            {
                return Err(FilterError::BadOption("domain".to_owned()));
            }
            if negated {
                domains.exclude.push(name);
            } else {
                domains.include.push(name);
            }
        }
        Ok(domains)
    }

    /// Whether the list is empty (applies everywhere).
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    /// Whether `host` (whose registrable domain is `domain`) is selected.
    pub fn matches(&self, host: &str, domain: &str) -> bool {
        if self
            .exclude
            .iter()
            .any(|entry| host_matches(entry, host, domain))
        {
            return false;
        }
        self.include.is_empty()
            || self
                .include
                .iter()
                .any(|entry| host_matches(entry, host, domain))
    }

    /// Whether some include entry names `host` exactly or as a parent
    /// (for specific cosmetic filters).
    pub fn includes(&self, host: &str, domain: &str) -> bool {
        self.include
            .iter()
            .any(|entry| host_matches(entry, host, domain))
    }
}

/// Whether a domain entry (`example.com`, `example.*`) covers `host`.
pub fn host_matches(entry: &str, host: &str, domain: &str) -> bool {
    if let Some(entity) = entry.strip_suffix(".*") {
        // `example.*`: the registrable domain's first label is `example`,
        // or a subdomain chain ending in `entity.<suffix>`.
        let suffix_start = domain.find('.').map_or(domain.len(), |dot| dot + 1);
        let suffix = &domain[suffix_start..];
        let candidate = format!("{entity}.{suffix}");
        return host == candidate || host.ends_with(&format!(".{candidate}"));
    }
    host == entry
        || host.len() > entry.len()
            && host.ends_with(entry)
            && host.as_bytes()[host.len() - entry.len() - 1] == b'.'
}

/// Party constraint.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Party {
    /// Any.
    #[default]
    Any,
    /// Only third-party requests.
    Third,
    /// Only first-party requests.
    First,
    /// Only requests to the exact same host (`strict1p`).
    StrictFirst,
    /// Only requests to another host (`strict3p`).
    StrictThird,
}

/// One pattern element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Element {
    /// A literal character (lowercased unless `match-case`).
    Char(char),
    /// `*`: any run.
    Star,
    /// `^`: a separator character or the end of the URL.
    Separator,
}

/// A network filter's URL pattern.
#[derive(Clone, Debug, PartialEq)]
pub enum Pattern {
    /// Elements with anchors.
    Plain {
        /// `||`: starts at a hostname label boundary.
        hostname: bool,
        /// `|` at the start: starts at the URL's start.
        start: bool,
        /// `|` at the end: ends at the URL's end.
        end: bool,
        /// The elements.
        elements: Vec<Element>,
    },
    /// `/regex/`.
    Regex(String),
}

/// A network filter.
#[derive(Clone, Debug, PartialEq)]
pub struct NetworkFilter {
    /// The line as written.
    pub raw: String,
    /// `@@`.
    pub exception: bool,
    /// The URL pattern.
    pub pattern: Pattern,
    /// Request types it applies to.
    pub types: TypeMask,
    /// Party constraint.
    pub party: Party,
    /// `domain=`/`from=`: the requesting document's host.
    pub from: Domains,
    /// `to=`: the request's host.
    pub to: Domains,
    /// `denyallow=`: hosts excluded from a block.
    pub denyallow: Vec<String>,
    /// `important`.
    pub important: bool,
    /// `badfilter`: cancels the identical filter.
    pub badfilter: bool,
    /// `match-case`.
    pub match_case: bool,
    /// `method=`: methods (uppercase); a `~` prefix excludes one.
    pub methods: Vec<String>,
    /// `redirect=` (block and redirect) or `redirect-rule=` (redirect if
    /// otherwise blocked): resource and priority.
    pub redirect: Option<(String, i32, bool)>,
    /// `removeparam=`.
    pub removeparam: Option<String>,
    /// `csp=`.
    pub csp: Option<String>,
    /// `header=name[:value]`: blocks by response header.
    pub header: Option<(String, Option<String>)>,
    /// `elemhide`/`generichide`/`specifichide`/`genericblock` exceptions.
    pub document_exceptions: DocumentExceptions,
}

/// Document-level exception options.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DocumentExceptions {
    /// No cosmetic filtering.
    pub elemhide: bool,
    /// No generic cosmetic filtering.
    pub generichide: bool,
    /// No specific cosmetic filtering.
    pub specifichide: bool,
    /// No generic network filters.
    pub genericblock: bool,
}

impl NetworkFilter {
    /// The filter without its `badfilter` option, for cancellation.
    pub fn canonical_key(&self) -> String {
        self.raw
            .replace(",badfilter", "")
            .replace("$badfilter,", "$")
            .replace("$badfilter", "")
    }

    /// Whether the pattern needs a hostname anchor match only
    /// (`||host^` with nothing else): indexable by host.
    pub fn plain_hostname(&self) -> Option<String> {
        let Pattern::Plain {
            hostname: true,
            start: false,
            end: false,
            elements,
        } = &self.pattern
        else {
            return None;
        };
        let (last, body) = elements.split_last()?;
        if *last != Element::Separator {
            return None;
        }
        let mut host = String::new();
        for element in body {
            match element {
                Element::Char(c) if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') => {
                    host.push(*c);
                }
                _ => return None,
            }
        }
        (!host.is_empty()).then_some(host)
    }
}

/// A cosmetic (or HTML) filter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CosmeticFilter {
    /// The line as written.
    pub raw: String,
    /// Where it applies (empty: generic).
    pub domains: Domains,
    /// `#@#`.
    pub exception: bool,
    /// The selector, possibly with procedural operators.
    pub selector: String,
    /// Whether the selector uses procedural operators.
    pub procedural: bool,
}

/// A scriptlet filter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptletFilter {
    /// The line as written.
    pub raw: String,
    /// Where it applies (scriptlets need a domain unless exceptions).
    pub domains: Domains,
    /// `#@#+js()`.
    pub exception: bool,
    /// The scriptlet name (normalized, without `.js`).
    pub name: String,
    /// Its arguments.
    pub args: Vec<String>,
}

/// Procedural operators the cosmetic engine evaluates.
pub const PROCEDURAL_OPERATORS: &[&str] = &[
    ":has-text(",
    ":matches-attr(",
    ":matches-css(",
    ":matches-css-before(",
    ":matches-css-after(",
    ":matches-media(",
    ":matches-path(",
    ":min-text-length(",
    ":not(",
    ":others(",
    ":remove(",
    ":remove-attr(",
    ":remove-class(",
    ":shadow(",
    ":spath(",
    ":style(",
    ":upward(",
    ":watch-attr(",
    ":xpath(",
    ":if(",
    ":if-not(",
    ":-abp-has(",
    ":-abp-contains(",
];

/// Parse one line; `Ok(None)` for comments, blank lines and headers.
pub fn parse_line(line: &str) -> Result<Option<Filter>, FilterError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(FilterError::TooLong);
    }
    let line = line.trim();
    if line.is_empty()
        || line.starts_with('!')
        || line.starts_with('[')
        || line.starts_with("# ")
        || line == "#"
    {
        return Ok(None);
    }
    if let Some((prefix, separator, body)) = split_cosmetic(line) {
        return parse_cosmetic(line, prefix, separator, body).map(Some);
    }
    parse_network(line).map(|filter| Some(Filter::Network(Box::new(filter))))
}

/// Find a cosmetic separator: `##`, `#@#`, `#?#`, `#@?#`, `#$#`, `#@$#`.
fn split_cosmetic(line: &str) -> Option<(&str, &str, &str)> {
    let index = line.find('#')?;
    let rest = &line[index..];
    for separator in ["#@?#", "#@$#", "#$?#", "#@#", "#?#", "#$#", "##"] {
        if let Some(body) = rest.strip_prefix(separator) {
            let prefix = &line[..index];
            // A network filter can contain `#` in a URL fragment pattern,
            // but never a cosmetic separator after a `$` options part.
            if prefix.contains('$')
                || prefix.contains('/') && !prefix.contains(',') && prefix.contains("//")
            {
                return None;
            }
            return Some((prefix, separator, body));
        }
    }
    None
}

fn parse_cosmetic(
    raw: &str,
    prefix: &str,
    separator: &str,
    body: &str,
) -> Result<Filter, FilterError> {
    let domains = Domains::parse(prefix, ',')?;
    let exception = separator.contains('@');
    if let Some(call) = body.strip_prefix("+js(") {
        let call = call.strip_suffix(')').ok_or(FilterError::BadScriptlet)?;
        let mut args = split_args(call);
        if args.is_empty() && !exception {
            return Err(FilterError::BadScriptlet);
        }
        let name = if args.is_empty() {
            String::new()
        } else {
            normalize_scriptlet(&args.remove(0))
        };
        if !exception && domains.include.is_empty() {
            // Generic scriptlets are not allowed (they would run everywhere).
            return Err(FilterError::BadScriptlet);
        }
        return Ok(Filter::Scriptlet(ScriptletFilter {
            raw: raw.to_owned(),
            domains,
            exception,
            name,
            args,
        }));
    }
    if let Some(rest) = body.strip_prefix('^') {
        if let Some(header) = rest
            .strip_prefix("responseheader(")
            .and_then(|header| header.strip_suffix(')'))
        {
            let header = header.trim().to_ascii_lowercase();
            if header.is_empty()
                || !rustic_net::is_token(header.as_bytes())
                || domains.include.is_empty()
            {
                return Err(FilterError::BadSelector);
            }
            return Ok(Filter::ResponseHeader {
                domains,
                header,
                exception,
            });
        }
        let selector = check_selector(rest)?;
        return Ok(Filter::Html(CosmeticFilter {
            raw: raw.to_owned(),
            domains,
            exception,
            procedural: is_procedural(&selector),
            selector,
        }));
    }
    let selector = check_selector(body)?;
    Ok(Filter::Cosmetic(CosmeticFilter {
        raw: raw.to_owned(),
        domains,
        exception,
        procedural: separator.contains('?') || is_procedural(&selector),
        selector,
    }))
}

fn is_procedural(selector: &str) -> bool {
    PROCEDURAL_OPERATORS
        .iter()
        .filter(|operator| **operator != ":not(")
        .any(|operator| selector.contains(operator))
}

fn check_selector(selector: &str) -> Result<String, FilterError> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err(FilterError::BadSelector);
    }
    let mut depth: i32 = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in selector.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => {
                depth -= 1;
                if depth < 0 {
                    return Err(FilterError::BadSelector);
                }
            }
            (None, '{' | '}') => return Err(FilterError::BadSelector),
            _ => {}
        }
    }
    if depth != 0 || quote.is_some() {
        return Err(FilterError::BadSelector);
    }
    Ok(selector.to_owned())
}

/// Split scriptlet arguments on unescaped, unquoted commas.
fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    let mut started = false;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\\') if chars.peek() == Some(&',') => {
                current.push(',');
                chars.next();
            }
            (None, '"' | '\'' | '`') if !started => {
                quote = Some(c);
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None, ',') => {
                args.push(current.trim().to_owned());
                current.clear();
                started = false;
            }
            _ => {
                if !c.is_whitespace() {
                    started = true;
                }
                current.push(c);
            }
        }
    }
    if !current.trim().is_empty() || !args.is_empty() {
        args.push(current.trim().to_owned());
    }
    args
}

fn normalize_scriptlet(name: &str) -> String {
    let name = name.trim();
    let name = name.strip_suffix(".js").unwrap_or(name);
    name.strip_prefix("ubo-").unwrap_or(name).to_owned()
}

fn parse_network(line: &str) -> Result<NetworkFilter, FilterError> {
    let (exception, body) = match line.strip_prefix("@@") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    // Options start at the last `$` that is not inside a regex.
    let (pattern_text, options_text) = if body.starts_with('/') && body[1..].contains('/') {
        let close = body.rfind('/').unwrap_or(0);
        match body[close..].find('$') {
            Some(dollar) => (&body[..close + dollar], Some(&body[close + dollar + 1..])),
            None => (body, None),
        }
    } else {
        match body.rfind('$') {
            Some(dollar)
                if !body[dollar + 1..].contains('/') || body[dollar + 1..].contains('=') =>
            {
                (&body[..dollar], Some(&body[dollar + 1..]))
            }
            _ => (body, None),
        }
    };
    let mut filter = NetworkFilter {
        raw: line.to_owned(),
        exception,
        pattern: Pattern::Plain {
            hostname: false,
            start: false,
            end: false,
            elements: Vec::new(),
        },
        types: 0,
        party: Party::Any,
        from: Domains::default(),
        to: Domains::default(),
        denyallow: Vec::new(),
        important: false,
        badfilter: false,
        match_case: false,
        methods: Vec::new(),
        redirect: None,
        removeparam: None,
        csp: None,
        header: None,
        document_exceptions: DocumentExceptions::default(),
    };
    let mut include_types = 0;
    let mut exclude_types = 0;
    if let Some(options) = options_text {
        for option in split_options(options) {
            let (negated, option) = match option.strip_prefix('~') {
                Some(rest) => (true, rest),
                None => (false, option),
            };
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (option, None),
            };
            if let Some(bits) = type_bits(name) {
                if negated {
                    exclude_types |= bits;
                } else {
                    include_types |= bits;
                }
                continue;
            }
            let bad = || FilterError::BadOption(name.to_owned());
            match (name, value) {
                ("third-party" | "3p", None) => {
                    filter.party = if negated { Party::First } else { Party::Third };
                }
                ("first-party" | "1p", None) => {
                    filter.party = if negated { Party::Third } else { Party::First };
                }
                ("strict1p", None) => filter.party = Party::StrictFirst,
                ("strict3p", None) => filter.party = Party::StrictThird,
                ("domain" | "from", Some(value)) => filter.from = Domains::parse(value, '|')?,
                ("to", Some(value)) => filter.to = Domains::parse(value, '|')?,
                ("denyallow", Some(value)) => {
                    filter.denyallow = Domains::parse(value, '|')?.include;
                }
                ("important", None) => filter.important = true,
                ("badfilter", None) => filter.badfilter = true,
                ("match-case", None) => filter.match_case = true,
                ("method", Some(value)) => {
                    filter.methods = value
                        .split('|')
                        .map(|method| method.trim().to_ascii_uppercase())
                        .filter(|method| !method.is_empty() && method != "~")
                        .collect();
                }
                ("redirect" | "rewrite" | "redirect-rule", Some(value)) => {
                    let (resource, priority) = match value.rsplit_once(':') {
                        Some((resource, priority)) => {
                            (resource, priority.parse().map_err(|_| bad())?)
                        }
                        None => (value, 0),
                    };
                    let resource = resource.strip_prefix("abp-resource:").unwrap_or(resource);
                    if resource.is_empty() {
                        return Err(bad());
                    }
                    filter.redirect =
                        Some((resource.to_owned(), priority, name != "redirect-rule"));
                }
                ("redirect" | "redirect-rule", None) if exception => {
                    filter.redirect = Some((String::new(), 0, name != "redirect-rule"));
                }
                ("empty", None) => filter.redirect = Some(("empty".to_owned(), 0, true)),
                ("mp4", None) => filter.redirect = Some(("noopmp4-1s".to_owned(), 0, true)),
                ("removeparam" | "queryprune", value) => {
                    filter.removeparam = Some(value.unwrap_or("").to_owned());
                }
                ("csp", value) => filter.csp = Some(value.unwrap_or("").to_owned()),
                ("header", Some(value)) => {
                    let (name, value) = match value.split_once(':') {
                        Some((name, value)) => (name, Some(value.to_owned())),
                        None => (value, None),
                    };
                    filter.header = Some((name.to_ascii_lowercase(), value));
                }
                ("elemhide" | "ehide", None) => filter.document_exceptions.elemhide = true,
                ("generichide" | "ghide", None) => filter.document_exceptions.generichide = true,
                ("specifichide" | "shide", None) => filter.document_exceptions.specifichide = true,
                ("genericblock", None) => filter.document_exceptions.genericblock = true,
                (
                    "cname" | "ipaddress" | "reason" | "permissions" | "uritransform" | "replace"
                    | "urlskip",
                    _,
                ) => {
                    // Inventoried as not yet ported (feature matrix): the
                    // line is refused rather than applied without them.
                    return Err(FilterError::UnknownOption(name.to_owned()));
                }
                _ => return Err(FilterError::UnknownOption(name.to_owned())),
            }
        }
    }
    let document_option = filter.document_exceptions != DocumentExceptions::default();
    filter.types = if include_types != 0 {
        include_types & !exclude_types
    } else if exclude_types != 0 {
        types::DEFAULT & !exclude_types
    } else if document_option || filter.csp.is_some() {
        types::DOCUMENT | types::SUBDOCUMENT
    } else {
        types::DEFAULT
    };
    if filter.csp.is_some() && include_types == 0 {
        filter.types = types::DOCUMENT | types::SUBDOCUMENT;
    }
    filter.pattern = parse_pattern(pattern_text, filter.match_case)?;
    let unconstrained = matches!(&filter.pattern, Pattern::Plain { elements, hostname: false, start: false, end: false }
        if elements.iter().all(|e| *e == Element::Star));
    if unconstrained
        && !filter.exception
        && filter.from.is_empty()
        && filter.to.is_empty()
        && filter.redirect.is_none()
        && filter.removeparam.is_none()
        && filter.csp.is_none()
        && filter.header.is_none()
        && filter.party == Party::Any
        && filter.types == types::DEFAULT
    {
        return Err(FilterError::TooBroad);
    }
    Ok(filter)
}

fn split_options(text: &str) -> Vec<&str> {
    // Commas inside `removeparam=/regex/` or `csp=` values are escaped in
    // lists as `\,`; keep them inside the value.
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b',' {
            out.push(&text[start..index]);
            start = index + 1;
        }
        index += 1;
    }
    out.push(&text[start..]);
    out.into_iter()
        .filter(|option| !option.is_empty())
        .collect()
}

fn type_bits(name: &str) -> Option<TypeMask> {
    Some(match name {
        "document" | "doc" => types::DOCUMENT,
        "subdocument" | "frame" => types::SUBDOCUMENT,
        "stylesheet" | "css" => types::STYLESHEET,
        "script" => types::SCRIPT,
        "image" => types::IMAGE,
        "font" => types::FONT,
        "object" | "object-subrequest" => types::OBJECT,
        "xmlhttprequest" | "xhr" => types::XHR,
        "ping" | "beacon" => types::PING,
        "media" => types::MEDIA,
        "websocket" => types::WEBSOCKET,
        "other" => types::OTHER,
        "popup" => types::POPUP,
        "csp_report" => types::CSP_REPORT,
        "all" => types::ALL,
        _ => return None,
    })
}

fn parse_pattern(text: &str, match_case: bool) -> Result<Pattern, FilterError> {
    if text.len() >= 2 && text.starts_with('/') && text.ends_with('/') {
        let source = &text[1..text.len() - 1];
        if source.len() > MAX_REGEX_BYTES {
            return Err(FilterError::BadRegex);
        }
        let units: Vec<u16> = source.encode_utf16().collect();
        let flags = rustic_js::regexp::Flags {
            ignore_case: !match_case,
            ..Default::default()
        };
        rustic_js::regexp::Regex::validate(&units, flags).map_err(|_| FilterError::BadRegex)?;
        return Ok(Pattern::Regex(source.to_owned()));
    }
    let mut rest = text;
    let hostname = rest.starts_with("||");
    if hostname {
        rest = &rest[2..];
    }
    let start = !hostname && rest.starts_with('|');
    if start {
        rest = &rest[1..];
    }
    let end = rest.ends_with('|') && !rest.ends_with("\\|");
    if end {
        rest = &rest[..rest.len() - 1];
    }
    let mut elements = Vec::with_capacity(rest.len());
    for c in rest.chars() {
        let element = match c {
            '*' => Element::Star,
            '^' => Element::Separator,
            c if match_case => Element::Char(c),
            c => Element::Char(c.to_ascii_lowercase()),
        };
        // Collapse runs of stars.
        if element == Element::Star && elements.last() == Some(&Element::Star) {
            continue;
        }
        elements.push(element);
    }
    if elements.is_empty() {
        elements.push(Element::Star);
    }
    Ok(Pattern::Plain {
        hostname,
        start,
        end,
        elements,
    })
}
