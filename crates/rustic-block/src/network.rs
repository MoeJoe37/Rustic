//! Static network filtering (BLK-02, BLK-07): a reference matcher that
//! tests every filter, an indexed matcher that tests only the filters
//! whose token occurs in the URL, and the shared decision procedure.
//!
//! Both matchers produce the set of filters that apply to a request; the
//! decision is computed from that set by one function, so the index can
//! only change which filters are tested, never what they decide. The
//! parity tests compare the two sets over generated corpora.
//!
//! Decision order, as uBlock Origin documents it: a page allowed by an
//! `@@…$document` exception loads everything; an `important` block wins
//! over exceptions; otherwise a block applies unless an exception matches.
//! A blocked request may be redirected to a packaged resource
//! (`redirect=`, `redirect-rule=`, highest priority wins, exceptions
//! cancel); an allowed request may lose query parameters (`removeparam`);
//! documents collect `csp=` policies.

use std::collections::{BTreeSet, HashMap};

use rustic_js::regexp::{Flags, Regex};

use crate::filter::{Element, NetworkFilter, Party, Pattern, TypeMask, types};
use crate::request::BlockRequest;

/// Most regex polls (each about 1000 steps) one filter may use on one URL.
pub const REGEX_POLL_BUDGET: u32 = 64;
/// Shortest token the index uses.
pub const MIN_TOKEN_LEN: usize = 2;

/// A network filter ready to match.
#[derive(Debug)]
pub struct CompiledFilter {
    /// The parsed filter.
    pub filter: NetworkFilter,
    regex: Option<Regex>,
    param_regex: Option<Regex>,
}

/// Compile a regular-expression source with the filter's case rule.
pub(crate) fn compile_regex(source: &str, match_case: bool) -> Option<Regex> {
    let units: Vec<u16> = source.encode_utf16().collect();
    Regex::new(
        &units,
        Flags {
            ignore_case: !match_case,
            ..Flags::default()
        },
    )
    .ok()
}

/// Run `regex` over `text` with a bounded budget; exhaustion is no match.
pub(crate) fn regex_matches(regex: &Regex, text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut polls = 0;
    let mut poll = || {
        polls += 1;
        polls > REGEX_POLL_BUDGET
    };
    matches!(regex.search_utf16(&units, 0, false, &mut poll), Ok(Some(_)))
}

impl CompiledFilter {
    /// Compile a parsed filter; `None` if its regex does not compile.
    pub fn new(filter: NetworkFilter) -> Option<Self> {
        let regex = match &filter.pattern {
            Pattern::Regex(source) => Some(compile_regex(source, filter.match_case)?),
            Pattern::Plain { .. } => None,
        };
        let param_regex = match filter.removeparam.as_deref() {
            Some(value) => {
                let value = value.strip_prefix('~').unwrap_or(value);
                match value.strip_prefix('/').and_then(|v| v.rsplit_once('/')) {
                    Some((source, flags)) => Some(compile_regex(source, !flags.contains('i'))?),
                    None => None,
                }
            }
            None => None,
        };
        Some(Self {
            filter,
            regex,
            param_regex,
        })
    }

    /// Whether the filter applies to `request` (every option and the
    /// pattern).
    pub fn applies(&self, request: &BlockRequest) -> bool {
        let filter = &self.filter;
        if filter.types & request.kind == 0 {
            return false;
        }
        let party_ok = match filter.party {
            Party::Any => true,
            Party::Third => request.third_party,
            Party::First => !request.third_party,
            Party::StrictFirst => request.host == request.document_host,
            Party::StrictThird => request.host != request.document_host,
        };
        if !party_ok
            || !filter
                .from
                .matches(&request.document_host, &request.document_domain)
            || !filter.to.matches(&request.host, &request.domain)
            || !methods_allow(&filter.methods, &request.method)
            || filter
                .denyallow
                .iter()
                .any(|entry| crate::filter::host_matches(entry, &request.host, &request.domain))
        {
            return false;
        }
        match (&filter.pattern, &self.regex) {
            (_, Some(regex)) => regex_matches(regex, &request.url),
            (
                Pattern::Plain {
                    hostname,
                    start,
                    end,
                    elements,
                },
                None,
            ) => {
                let url = if filter.match_case {
                    &request.url
                } else {
                    &request.url_lower
                };
                plain_matches(elements, *hostname, *start, *end, url.as_bytes())
            }
            (Pattern::Regex(_), None) => false,
        }
    }

    /// Whether the filter is generic (no `domain=` includes).
    pub fn is_generic(&self) -> bool {
        self.filter.from.include.is_empty()
    }

    /// The filter's role in a decision.
    pub fn role(&self) -> Role {
        let filter = &self.filter;
        if filter.removeparam.is_some() {
            return Role::RemoveParam;
        }
        if filter.csp.is_some() {
            return Role::Csp;
        }
        if filter.header.is_some() {
            return Role::Header;
        }
        if filter.document_exceptions != Default::default() {
            return Role::DocumentOption;
        }
        match &filter.redirect {
            Some((_, _, false)) => Role::RedirectRule,
            Some((_, _, true)) if filter.exception => Role::RedirectRule,
            _ => Role::Plain,
        }
    }
}

/// How a matching filter takes part in a decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// Block, exception or `redirect=` (which also blocks).
    Plain,
    /// `redirect-rule=` (or a redirect exception).
    RedirectRule,
    /// `removeparam`.
    RemoveParam,
    /// `csp=`.
    Csp,
    /// `header=` (decided on the response head).
    Header,
    /// `elemhide`, `generichide`, `specifichide`, `genericblock`.
    DocumentOption,
}

fn methods_allow(methods: &[String], method: &str) -> bool {
    if methods.is_empty() {
        return true;
    }
    if methods
        .iter()
        .any(|entry| entry.strip_prefix('~') == Some(method))
    {
        return false;
    }
    let includes: Vec<&String> = methods.iter().filter(|m| !m.starts_with('~')).collect();
    includes.is_empty() || includes.iter().any(|entry| *entry == method)
}

/// Whether `byte` is a separator for `^` (anything but a letter, digit or
/// one of `_-.%`).
pub fn is_separator(byte: u8) -> bool {
    !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'%'))
}

/// Where the host of a serialized URL starts and ends.
fn host_range(url: &[u8]) -> Option<(usize, usize)> {
    let scheme_end = url.windows(3).position(|w| w == b"://")? + 3;
    let rest = &url[scheme_end..];
    let authority_end = rest
        .iter()
        .position(|&b| matches!(b, b'/' | b'?' | b'#'))
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_start = authority
        .iter()
        .rposition(|&b| b == b'@')
        .map_or(0, |at| at + 1);
    let host = &authority[host_start..];
    // A port follows the last colon outside brackets.
    let host_len = if host.first() == Some(&b'[') {
        host.iter()
            .position(|&b| b == b']')
            .map_or(host.len(), |i| i + 1)
    } else {
        host.iter().rposition(|&b| b == b':').unwrap_or(host.len())
    };
    Some((scheme_end + host_start, scheme_end + host_start + host_len))
}

/// The reference pattern match over a serialized (ASCII) URL.
pub fn plain_matches(
    elements: &[Element],
    hostname: bool,
    start: bool,
    end: bool,
    url: &[u8],
) -> bool {
    if hostname {
        let Some((host_start, host_end)) = host_range(url) else {
            return false;
        };
        let mut position = host_start;
        while position < host_end {
            if match_at(elements, url, position, end) {
                return true;
            }
            // Next label.
            match url[position..host_end].iter().position(|&b| b == b'.') {
                Some(dot) => position += dot + 1,
                None => break,
            }
        }
        return false;
    }
    if start {
        return match_at(elements, url, 0, end);
    }
    if elements.first() == Some(&Element::Star) {
        return match_at(elements, url, 0, end);
    }
    (0..=url.len()).any(|position| match_at(elements, url, position, end))
}

/// Whether `elements` match `url` starting at `position`; `end`: the match
/// must reach the end of the URL. Greedy glob matching with one backtrack
/// point (linear in practice, `O(n·m)` at worst).
fn match_at(elements: &[Element], url: &[u8], position: usize, end: bool) -> bool {
    let mut text = position;
    let mut pattern = 0;
    let mut star: Option<(usize, usize)> = None;
    loop {
        if pattern == elements.len() {
            if !end || text == url.len() {
                return true;
            }
        } else {
            match elements[pattern] {
                Element::Star => {
                    star = Some((pattern, text));
                    pattern += 1;
                    continue;
                }
                Element::Separator if text == url.len() => {
                    pattern += 1;
                    continue;
                }
                Element::Separator if is_separator(url[text]) => {
                    pattern += 1;
                    text += 1;
                    continue;
                }
                Element::Char(c) if text < url.len() && c.is_ascii() && url[text] == c as u8 => {
                    pattern += 1;
                    text += 1;
                    continue;
                }
                _ => {}
            }
        }
        // Mismatch (or matched but not at the end): retry from the star.
        match star {
            Some((star_pattern, star_text)) if star_text < url.len() => {
                star = Some((star_pattern, star_text + 1));
                pattern = star_pattern + 1;
                text = star_text + 1;
            }
            _ => return false,
        }
    }
}

/// What a request decision says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Verdict {
    /// Send it.
    Allow,
    /// Cancel it.
    Block,
    /// Answer it with this packaged resource.
    Redirect(String),
    /// Send it to this URL instead (parameters removed).
    RemoveParam(String),
}

/// A request decision and the filters behind it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decision {
    /// What happens.
    pub verdict: Verdict,
    /// The filter that decided (block, redirect or removeparam).
    pub filter: Option<String>,
    /// The exception that allowed it, if one did.
    pub exception: Option<String>,
    /// `csp=` policies to add to a document response.
    pub csp: Vec<String>,
}

impl Decision {
    /// No filter matched.
    pub fn allow() -> Self {
        Self {
            verdict: Verdict::Allow,
            filter: None,
            exception: None,
            csp: Vec::new(),
        }
    }
}

/// Document-level facts from the filters that match the document itself.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DocumentState {
    /// An `@@…$document` exception allows the whole page.
    pub allowed_by: Option<String>,
    /// No generic network filters (`$genericblock`).
    pub genericblock: bool,
    /// No cosmetic filtering (`$elemhide`).
    pub elemhide: bool,
    /// No generic cosmetic filtering (`$generichide`).
    pub generichide: bool,
    /// No specific cosmetic filtering (`$specifichide`).
    pub specifichide: bool,
}

/// The set of filters that apply to a request, as indexes into the
/// filter table.
pub trait Matcher {
    /// The filters.
    fn filters(&self) -> &[CompiledFilter];
    /// The indexes of every filter that applies to `request`, ascending.
    fn matching(&self, request: &BlockRequest) -> Vec<usize>;

    /// Document-level state for the document `request` is made by.
    fn document_state(&self, document: &BlockRequest) -> DocumentState {
        let mut state = DocumentState::default();
        for index in self.matching(document) {
            let filter = &self.filters()[index].filter;
            if !filter.exception {
                continue;
            }
            let options = filter.document_exceptions;
            state.genericblock |= options.genericblock;
            state.elemhide |= options.elemhide;
            state.generichide |= options.generichide;
            state.specifichide |= options.specifichide;
            if filter.types & types::DOCUMENT != 0
                && self.filters()[index].role() == Role::Plain
                && filter.redirect.is_none()
                && state.allowed_by.is_none()
            {
                state.allowed_by = Some(filter.raw.clone());
            }
        }
        state
    }

    /// Decide `request`, made by a document in `document` state.
    fn decide(&self, request: &BlockRequest, document: &DocumentState) -> Decision {
        decide(self.filters(), &self.matching(request), request, document)
    }
}

/// The decision for `request` from the filters that apply (`matched`).
pub fn decide(
    filters: &[CompiledFilter],
    matched: &[usize],
    request: &BlockRequest,
    document: &DocumentState,
) -> Decision {
    let mut decision = Decision::allow();
    let of = |index: &usize| &filters[*index];
    let plain: Vec<&CompiledFilter> = matched
        .iter()
        .map(of)
        .filter(|f| f.role() == Role::Plain)
        .collect();
    let blocks: Vec<&&CompiledFilter> = plain
        .iter()
        .filter(|f| !f.filter.exception && !(document.genericblock && f.is_generic()))
        .collect();
    let important = blocks.iter().find(|f| f.filter.important);
    let exception = plain.iter().find(|f| f.filter.exception);
    let blocked_by = if let Some(important) = important {
        Some(important.filter.raw.clone())
    } else if let Some(allowed) = &document.allowed_by {
        decision.exception = Some(allowed.clone());
        None
    } else if let Some(block) = blocks.first() {
        match exception {
            Some(exception) => {
                decision.exception = Some(exception.filter.raw.clone());
                None
            }
            None => Some(block.filter.raw.clone()),
        }
    } else {
        None
    };
    if let Some(blocked_by) = blocked_by {
        decision.verdict = Verdict::Block;
        decision.filter = Some(blocked_by);
        if let Some((resource, raw)) = choose_redirect(filters, matched) {
            decision.verdict = Verdict::Redirect(resource);
            decision.filter = Some(raw);
        }
        return decision;
    }
    if document.allowed_by.is_some() {
        return decision;
    }
    if let Some((url, raw)) = remove_params(filters, matched, &request.url) {
        decision.verdict = Verdict::RemoveParam(url);
        decision.filter = Some(raw);
    }
    if request.kind & (types::DOCUMENT | types::SUBDOCUMENT) != 0 {
        decision.csp = collect_csp(filters, matched);
    }
    decision
}

fn choose_redirect(filters: &[CompiledFilter], matched: &[usize]) -> Option<(String, String)> {
    let mut cancelled_all = false;
    let mut cancelled: BTreeSet<&str> = BTreeSet::new();
    for index in matched {
        let filter = &filters[*index].filter;
        if let (true, Some((resource, _, _))) = (filter.exception, &filter.redirect) {
            if resource.is_empty() {
                cancelled_all = true;
            } else {
                cancelled.insert(resource);
            }
        }
    }
    if cancelled_all {
        return None;
    }
    let mut best: Option<(&str, i32, &str)> = None;
    for index in matched {
        let filter = &filters[*index].filter;
        if filter.exception {
            continue;
        }
        if let Some((resource, priority, _)) = &filter.redirect {
            if resource.is_empty() || cancelled.contains(resource.as_str()) {
                continue;
            }
            if best.is_none_or(|(_, best_priority, _)| *priority > best_priority) {
                best = Some((resource, *priority, &filter.raw));
            }
        }
    }
    best.map(|(resource, _, raw)| (resource.to_owned(), raw.to_owned()))
}

fn remove_params(
    filters: &[CompiledFilter],
    matched: &[usize],
    url: &str,
) -> Option<(String, String)> {
    let mut exceptions: Vec<&str> = Vec::new();
    let mut active: Vec<&CompiledFilter> = Vec::new();
    for index in matched {
        let compiled = &filters[*index];
        if let Some(value) = &compiled.filter.removeparam {
            if compiled.filter.exception {
                exceptions.push(value);
            } else {
                active.push(compiled);
            }
        }
    }
    if exceptions.contains(&"") {
        return None;
    }
    active.retain(|f| !exceptions.contains(&f.filter.removeparam.as_deref().unwrap_or_default()));
    if active.is_empty() {
        return None;
    }
    let (head, fragment) = match url.find('#') {
        Some(hash) => (&url[..hash], &url[hash..]),
        None => (url, ""),
    };
    let (base, query) = head.split_once('?')?;
    let mut kept: Vec<&str> = Vec::new();
    let mut decided_by: Option<&str> = None;
    for pair in query.split('&') {
        let name = pair.split_once('=').map_or(pair, |(name, _)| name);
        let remover = active.iter().find(|f| param_removed(f, name, pair));
        match remover {
            Some(remover) => {
                decided_by.get_or_insert(&remover.filter.raw);
            }
            None => kept.push(pair),
        }
    }
    let decided_by = decided_by?;
    let mut out = base.to_owned();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out.push_str(fragment);
    Some((out, decided_by.to_owned()))
}

fn param_removed(filter: &CompiledFilter, name: &str, pair: &str) -> bool {
    let value = filter.filter.removeparam.as_deref().unwrap_or_default();
    let (negated, value) = match value.strip_prefix('~') {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    let hit = if value.is_empty() {
        true
    } else if let Some(regex) = &filter.param_regex {
        regex_matches(regex, pair)
    } else {
        name == value
    };
    hit != negated
}

fn collect_csp(filters: &[CompiledFilter], matched: &[usize]) -> Vec<String> {
    let mut exceptions: Vec<&str> = Vec::new();
    let mut policies: Vec<String> = Vec::new();
    for index in matched {
        let filter = &filters[*index].filter;
        if let Some(value) = &filter.csp {
            if filter.exception {
                exceptions.push(value);
            } else if !value.is_empty() && !policies.contains(value) {
                policies.push(value.clone());
            }
        }
    }
    if exceptions.contains(&"") {
        return Vec::new();
    }
    policies.retain(|policy| !exceptions.contains(&policy.as_str()));
    policies
}

/// The `header=` filter that blocks a response with these header fields,
/// unless an exception for the same header matches.
pub fn header_block<'a>(
    filters: &'a [CompiledFilter],
    matched: &[usize],
    headers: &[(String, String)],
) -> Option<&'a str> {
    let hits = |filter: &NetworkFilter| {
        let Some((name, value)) = &filter.header else {
            return false;
        };
        headers.iter().any(|(field, field_value)| {
            field.eq_ignore_ascii_case(name)
                && match value.as_deref() {
                    None => true,
                    Some(expected) => {
                        match expected.strip_prefix('/').and_then(|v| v.rsplit_once('/')) {
                            Some((source, flags)) => compile_regex(source, !flags.contains('i'))
                                .is_some_and(|regex| regex_matches(&regex, field_value)),
                            None => field_value.eq_ignore_ascii_case(expected),
                        }
                    }
                }
        })
    };
    let excepted = matched
        .iter()
        .any(|index| filters[*index].filter.exception && hits(&filters[*index].filter));
    if excepted {
        return None;
    }
    matched
        .iter()
        .map(|index| &filters[*index].filter)
        .find(|filter| !filter.exception && hits(filter))
        .map(|filter| filter.raw.as_str())
}

/// Tests every filter.
#[derive(Debug, Default)]
pub struct ReferenceMatcher {
    filters: Vec<CompiledFilter>,
}

impl ReferenceMatcher {
    /// A matcher over `filters` (after `badfilter` cancellation).
    pub fn new(filters: Vec<NetworkFilter>) -> Self {
        Self {
            filters: compile_all(filters),
        }
    }
}

impl Matcher for ReferenceMatcher {
    fn filters(&self) -> &[CompiledFilter] {
        &self.filters
    }

    fn matching(&self, request: &BlockRequest) -> Vec<usize> {
        self.filters
            .iter()
            .enumerate()
            .filter(|(_, filter)| filter.applies(request))
            .map(|(index, _)| index)
            .collect()
    }
}

/// Drop `badfilter`ed filters (and the `badfilter` lines), duplicates, and
/// filters whose regex does not compile; compile the rest.
pub fn compile_all(filters: Vec<NetworkFilter>) -> Vec<CompiledFilter> {
    let cancelled: BTreeSet<String> = filters
        .iter()
        .filter(|filter| filter.badfilter)
        .map(NetworkFilter::canonical_key)
        .collect();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    filters
        .into_iter()
        .filter(|filter| !filter.badfilter && !cancelled.contains(&filter.canonical_key()))
        .filter(|filter| seen.insert(filter.raw.clone()))
        .filter_map(CompiledFilter::new)
        .collect()
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'%'
}

/// The index token of a filter: its longest candidate token (see
/// [`filter_tokens`]). The index prefers the rarest candidate across the
/// whole list instead.
pub fn filter_token(filter: &NetworkFilter) -> Option<String> {
    let mut best: Option<String> = None;
    for token in filter_tokens(filter) {
        if best.as_ref().is_none_or(|b| token.len() > b.len()) {
            best = Some(token);
        }
    }
    best
}

/// The candidate index tokens of a filter: each run of token characters
/// that must appear as a whole URL token (bounded by separators, non-token
/// characters or anchors, never by `*` or an unanchored edge).
pub fn filter_tokens(filter: &NetworkFilter) -> Vec<String> {
    let Pattern::Plain {
        hostname,
        start,
        end,
        elements,
    } = &filter.pattern
    else {
        return Vec::new();
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut index = 0;
    while index < elements.len() {
        let run_start = index;
        let mut run = String::new();
        while let Some(Element::Char(c)) = elements.get(index) {
            if !c.is_ascii() || !is_token_byte(*c as u8) {
                break;
            }
            run.push(c.to_ascii_lowercase());
            index += 1;
        }
        if run.is_empty() {
            index += 1;
            continue;
        }
        let left_ok = if run_start == 0 {
            *hostname || *start
        } else {
            match elements[run_start - 1] {
                Element::Star => false,
                Element::Separator => true,
                Element::Char(c) => !c.is_ascii() || !is_token_byte(c as u8),
            }
        };
        let right_ok = match elements.get(index) {
            None => *end,
            Some(Element::Star) => false,
            Some(_) => true,
        };
        if left_ok && right_ok && run.len() >= MIN_TOKEN_LEN && !tokens.contains(&run) {
            tokens.push(run);
        }
    }
    tokens
}

/// Tests only the filters whose token occurs in the URL (and the filters
/// that have no token).
#[derive(Debug, Default)]
pub struct IndexedMatcher {
    filters: Vec<CompiledFilter>,
    by_token: HashMap<String, Vec<usize>>,
    untokenized: Vec<usize>,
}

impl IndexedMatcher {
    /// An index over `filters` (after `badfilter` cancellation).
    pub fn new(filters: Vec<NetworkFilter>) -> Self {
        let filters = compile_all(filters);
        // Each filter goes in the bucket of its rarest candidate token
        // across the list (the longer one on a tie), so a word many filters
        // share, such as `banners` or `example`, is not one huge bucket.
        let candidates: Vec<Vec<String>> = filters
            .iter()
            .map(|compiled| filter_tokens(&compiled.filter))
            .collect();
        let mut frequency: HashMap<&str, usize> = HashMap::new();
        for tokens in &candidates {
            for token in tokens {
                *frequency.entry(token.as_str()).or_default() += 1;
            }
        }
        let mut by_token: HashMap<String, Vec<usize>> = HashMap::new();
        let mut untokenized = Vec::new();
        for (index, tokens) in candidates.iter().enumerate() {
            let best = tokens.iter().min_by(|a, b| {
                frequency[a.as_str()]
                    .cmp(&frequency[b.as_str()])
                    .then(b.len().cmp(&a.len()))
            });
            match best {
                Some(token) => by_token.entry(token.clone()).or_default().push(index),
                None => untokenized.push(index),
            }
        }
        Self {
            filters,
            by_token,
            untokenized,
        }
    }

    /// How many filters have no token (each is tested on every request).
    pub fn untokenized_len(&self) -> usize {
        self.untokenized.len()
    }

    /// The number of distinct tokens.
    pub fn token_count(&self) -> usize {
        self.by_token.len()
    }
}

impl Matcher for IndexedMatcher {
    fn filters(&self) -> &[CompiledFilter] {
        &self.filters
    }

    fn matching(&self, request: &BlockRequest) -> Vec<usize> {
        let mut candidates: Vec<usize> = self.untokenized.clone();
        let url = request.url_lower.as_bytes();
        let mut seen: BTreeSet<&[u8]> = BTreeSet::new();
        let mut index = 0;
        while index < url.len() {
            if !is_token_byte(url[index]) {
                index += 1;
                continue;
            }
            let start = index;
            while index < url.len() && is_token_byte(url[index]) {
                index += 1;
            }
            let token = &url[start..index];
            if token.len() >= MIN_TOKEN_LEN && seen.insert(token) {
                // Tokens are ASCII.
                if let Some(bucket) = std::str::from_utf8(token)
                    .ok()
                    .and_then(|token| self.by_token.get(token))
                {
                    candidates.extend_from_slice(bucket);
                }
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates.retain(|&index| self.filters[index].applies(request));
        candidates
    }
}

/// The request types a filter applies to, for display.
pub fn type_names(mask: TypeMask) -> Vec<&'static str> {
    [
        (types::DOCUMENT, "document"),
        (types::SUBDOCUMENT, "subdocument"),
        (types::STYLESHEET, "stylesheet"),
        (types::SCRIPT, "script"),
        (types::IMAGE, "image"),
        (types::FONT, "font"),
        (types::OBJECT, "object"),
        (types::XHR, "xmlhttprequest"),
        (types::PING, "ping"),
        (types::MEDIA, "media"),
        (types::WEBSOCKET, "websocket"),
        (types::OTHER, "other"),
        (types::POPUP, "popup"),
        (types::CSP_REPORT, "csp_report"),
    ]
    .into_iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, name)| name)
    .collect()
}
