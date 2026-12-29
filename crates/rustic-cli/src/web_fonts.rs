//! `@font-face` loading for layout and paint (CSS Fonts 4 §4).
//!
//! The document's applicable `@font-face` rules are read in cascade order.
//! For each rule the first `src` entry that yields a font is used: a
//! `url()` fetched under the same policy as images (local files in the
//! document's directory or below, or the network session as an anonymous
//! CORS-mode `font` request per CSS Fonts 4 §4.8), or a `local()` name
//! matched against the installed families. The face then answers to the
//! rule's family, style ranges and `unicode-range` only.
//!
//! Each rule's `font-display` descriptor (CSS Fonts 4 §4.11) governs the
//! block and swap periods via [`FontDisplay`], [`FontFaceLoadState`],
//! [`FontDisplayDecision`], and [`resolve_font_display`]. A rule whose
//! sources fail, exceed document font budgets, are blocked by CORS, or miss
//! their `font-display` window falls back cleanly without failing the page.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustic_base::CancellationToken;
use rustic_css::{BlockItem, CssParser, Rule, Token, Value, parse_block_contents};
use rustic_style::{FetchError, FontFaceRule, FontFaceSource, FontFaceStyle};
use rustic_text::{Face, FaceDescriptors, FaceStyle, FontDatabase, FontLimits};
use rustic_url::Url;

use crate::network::{NetworkSession, Preload, ResourceKind, Session, default_priority};
use crate::stylesheets::AppliedLocalFiles;

/// Default block period for `font-display: auto` and `font-display: block`
/// (CSS Fonts 4 §4.11: 3 seconds).
pub const BLOCK_PERIOD: Duration = Duration::from_millis(3_000);

/// Default extremely small block period for `font-display: fallback` and
/// `font-display: optional` (CSS Fonts 4 §4.11: 100 milliseconds).
pub const SHORT_BLOCK_PERIOD: Duration = Duration::from_millis(100);

/// Default short swap period for `font-display: fallback`
/// (CSS Fonts 4 §4.11: 3 seconds).
pub const FALLBACK_SWAP_PERIOD: Duration = Duration::from_millis(3_000);

/// Budgets for the web fonts of one document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebFontLimits {
    /// Distinct font resources fetched; later ones are skipped.
    pub max_fonts: usize,
    /// Total encoded bytes fetched across all fonts.
    pub max_bytes: usize,
}

impl Default for WebFontLimits {
    fn default() -> Self {
        Self {
            max_fonts: 64,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

/// The `@font-face` `font-display` descriptor (CSS Fonts 4 §4.11).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontDisplay {
    /// User-agent default display strategy (behaves like [`Self::Block`]).
    #[default]
    Auto,
    /// Short block period (3 s), infinite swap period.
    Block,
    /// Zero block period (immediate fallback), infinite swap period.
    Swap,
    /// Extremely small block period (100 ms), short swap period (3 s).
    Fallback,
    /// Extremely small block period (100 ms), no swap period.
    Optional,
}

impl FontDisplay {
    /// Parse a CSS `font-display` keyword (ASCII case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("block") {
            Some(Self::Block)
        } else if trimmed.eq_ignore_ascii_case("swap") {
            Some(Self::Swap)
        } else if trimmed.eq_ignore_ascii_case("fallback") {
            Some(Self::Fallback)
        } else if trimmed.eq_ignore_ascii_case("optional") {
            Some(Self::Optional)
        } else {
            None
        }
    }

    /// The block period during which unloaded text uses invisible fallback.
    pub const fn block_period(self) -> Duration {
        match self {
            Self::Auto | Self::Block => BLOCK_PERIOD,
            Self::Swap => Duration::ZERO,
            Self::Fallback | Self::Optional => SHORT_BLOCK_PERIOD,
        }
    }

    /// The swap period after the block period, or `None` for an infinite swap
    /// period.
    pub const fn swap_period(self) -> Option<Duration> {
        match self {
            Self::Auto | Self::Block | Self::Swap => None,
            Self::Fallback => Some(FALLBACK_SWAP_PERIOD),
            Self::Optional => Some(Duration::ZERO),
        }
    }

    /// Maximum elapsed load time during which a completed font may still
    /// replace the fallback face, or `None` when swapping is unbounded.
    pub const fn active_window(self) -> Option<Duration> {
        match self {
            Self::Auto | Self::Block | Self::Swap => None,
            Self::Fallback => Some(Duration::from_millis(3_100)),
            Self::Optional => Some(SHORT_BLOCK_PERIOD),
        }
    }
}

/// Lifecycle state of one `@font-face` resource load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontFaceLoadState {
    /// Fetch or decode is still in progress.
    Loading,
    /// Font bytes were fetched and decoded into a usable face.
    Loaded,
    /// Fetch, CORS check, budget check, or font decoding failed.
    Failed,
    /// Font did not finish before its `font-display` window closed.
    TimedOut,
}

/// Rendering decision for text styled with a web font under CSS Fonts 4 §4.11.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontDisplayDecision {
    /// Render text using the loaded web font face.
    UseWebFont,
    /// Render invisible fallback glyphs while inside the block period (FOIT).
    InvisibleFallback,
    /// Render text using the fallback font family (swap/failure/optional).
    UseFallbackFont,
}

/// Resolve the [`FontDisplayDecision`] for a `@font-face` rule given its
/// `font-display` policy, current load [`FontFaceLoadState`], and elapsed
/// load time (CSS Fonts 4 §4.11).
pub fn resolve_font_display(
    display: FontDisplay,
    state: FontFaceLoadState,
    elapsed: Duration,
) -> FontDisplayDecision {
    match state {
        FontFaceLoadState::Failed | FontFaceLoadState::TimedOut => {
            FontDisplayDecision::UseFallbackFont
        }
        FontFaceLoadState::Loading => {
            if elapsed < display.block_period() {
                FontDisplayDecision::InvisibleFallback
            } else {
                FontDisplayDecision::UseFallbackFont
            }
        }
        FontFaceLoadState::Loaded => match display.active_window() {
            Some(window) if elapsed > window => FontDisplayDecision::UseFallbackFont,
            _ => FontDisplayDecision::UseWebFont,
        },
    }
}

/// Outcome recorded for one `@font-face` rule during network loading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontFaceOutcome {
    /// The rule's declared `font-family`.
    pub family: String,
    /// The rule's effective `font-display` descriptor.
    pub display: FontDisplay,
    /// Final load state after fetch, CORS validation, decode, and timing check.
    pub state: FontFaceLoadState,
    /// Rendering decision resolved via [`resolve_font_display`].
    pub decision: FontDisplayDecision,
    /// Encoded bytes downloaded for this face (0 if failed, cached, or local).
    pub bytes: usize,
    /// Whether a cross-origin font fetch was rejected by CORS / client policy.
    pub cors_blocked: bool,
    /// Serialized URL of the last attempted `url(...)` source, if any.
    pub url: Option<String>,
}

/// Aggregate outcome of loading a document's `@font-face` rules over the
/// network.
#[derive(Clone, Debug)]
pub struct FontLoadOutcome {
    /// Merged [`FontDatabase`] containing `base` plus every activated web face,
    /// or `None` when no web face became active.
    pub database: Option<FontDatabase>,
    /// Per-rule outcomes in cascade rule order.
    pub entries: Vec<FontFaceOutcome>,
    /// Number of distinct remote font resources fetched against `max_fonts`.
    pub fetched_count: usize,
    /// Total encoded bytes charged against `max_bytes`.
    pub bytes_spent: usize,
}

fn style(style: FontFaceStyle) -> FaceStyle {
    match style {
        FontFaceStyle::Normal => FaceStyle::Normal,
        FontFaceStyle::Italic => FaceStyle::Italic,
        FontFaceStyle::Oblique => FaceStyle::Oblique,
    }
}

/// Parse a fetched font (WOFF, WOFF2, TTF, OTF, or OpenType collection):
/// the first face of a collection, else the standalone font.
fn parse(bytes: Vec<u8>, limits: &FontLimits) -> Option<Face> {
    let bytes = match rustic_text::collection_len(&bytes) {
        Some(_) => rustic_text::collection_face(&bytes, 0, limits).ok()?,
        None => bytes,
    };
    Face::parse(bytes, limits).ok()
}

/// Fast ASCII case-insensitive check before scanning a stylesheet for
/// `@font-face` rules.
pub(crate) fn contains_font_face(css: &str) -> bool {
    const NEEDLE: &[u8] = b"@font-face";
    css.as_bytes()
        .windows(NEEDLE.len())
        .any(|window| window.eq_ignore_ascii_case(NEEDLE))
}

fn extract_family_name(values: &[Value]) -> Option<String> {
    let significant: Vec<&Value> = values.iter().filter(|v| !v.is_whitespace()).collect();
    match significant.as_slice() {
        [one] => match one.token() {
            Some(Token::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Token::Ident(name)) if !name.is_empty() => Some(name.clone()),
            _ => None,
        },
        words if !words.is_empty() => {
            let mut parts = Vec::with_capacity(words.len());
            for word in words {
                match word.token() {
                    Some(Token::Ident(name)) => parts.push(name.as_str()),
                    _ => return None,
                }
            }
            Some(parts.join(" "))
        }
        _ => None,
    }
}

fn extract_display_value(values: &[Value]) -> Option<FontDisplay> {
    let significant: Vec<&Value> = values.iter().filter(|v| !v.is_whitespace()).collect();
    match significant.as_slice() {
        [one] => match one.token() {
            Some(Token::Ident(name)) => FontDisplay::parse(name),
            _ => None,
        },
        _ => None,
    }
}

/// Extract `(font-family, FontDisplay)` pairs for every `@font-face` rule in a
/// CSS stylesheet, traversing nested grouping at-rules iteratively.
pub fn extract_font_displays(css: &str) -> Vec<(String, FontDisplay)> {
    const MAX_DEPTH: usize = 64;
    const MAX_STEPS: usize = 100_000;

    if !contains_font_face(css) {
        return Vec::new();
    }
    let parser = CssParser::default();
    let Ok(parsed) = parser.stylesheet(css) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    let mut stack: Vec<(Rule, usize)> = parsed
        .value
        .rules
        .into_iter()
        .rev()
        .map(|rule| (rule, 0))
        .collect();
    let mut steps = 0usize;
    while let Some((rule, depth)) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            break;
        }
        let Rule::At(at) = rule else {
            continue;
        };
        let Some(block) = at.block else {
            continue;
        };
        if at.name.eq_ignore_ascii_case("font-face") {
            let mut family: Option<String> = None;
            let mut display = FontDisplay::Auto;
            let mut has_src = false;
            for item in parse_block_contents(&block, 0).value {
                let BlockItem::Declaration(decl) = item else {
                    continue;
                };
                if decl.important {
                    continue;
                }
                if decl.name.eq_ignore_ascii_case("font-family") {
                    if let Some(name) = extract_family_name(&decl.value) {
                        family = Some(name);
                    }
                } else if decl.name.eq_ignore_ascii_case("font-display") {
                    if let Some(parsed_display) = extract_display_value(&decl.value) {
                        display = parsed_display;
                    }
                } else if decl.name.eq_ignore_ascii_case("src") {
                    has_src = true;
                }
            }
            if has_src {
                if let Some(family) = family {
                    results.push((family, display));
                }
            }
        } else if depth < MAX_DEPTH
            && (at.name.eq_ignore_ascii_case("media")
                || at.name.eq_ignore_ascii_case("supports")
                || at.name.eq_ignore_ascii_case("layer")
                || at.name.eq_ignore_ascii_case("container")
                || at.name.eq_ignore_ascii_case("scope")
                || at.name.eq_ignore_ascii_case("document"))
        {
            let nested: Vec<Rule> = parse_block_contents(&block, 0)
                .value
                .into_iter()
                .filter_map(|item| match item {
                    BlockItem::Rule(r) => Some(r),
                    BlockItem::Declaration(_) => None,
                })
                .collect();
            for child in nested.into_iter().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
    results
}

/// `base` plus the faces of `rules`, or `None` when no rule loads a face.
/// `fetch(url, max_bytes)` returns a resource's bytes.
pub(crate) fn database(
    rules: &[Arc<FontFaceRule>],
    base: &FontDatabase,
    limits: WebFontLimits,
    mut fetch: impl FnMut(&Url, usize) -> Option<Vec<u8>>,
) -> Option<FontDatabase> {
    let font_limits = FontLimits::default();
    let mut fetched: HashMap<String, Option<Face>> = HashMap::new();
    let mut spent = 0usize;
    let mut faces = Vec::new();
    for rule in rules {
        let mut face = None;
        for source in &rule.sources {
            face = match source {
                FontFaceSource::Url { url: Some(url), .. } => {
                    let key = url.serialize();
                    if let Some(known) = fetched.get(&key) {
                        known.clone()
                    } else if fetched.len() >= limits.max_fonts {
                        None
                    } else {
                        let loaded = fetch(url, limits.max_bytes - spent).and_then(|bytes| {
                            spent += bytes.len().min(limits.max_bytes - spent);
                            parse(bytes, &font_limits)
                        });
                        fetched.insert(key, loaded.clone());
                        loaded
                    }
                }
                FontFaceSource::Url { url: None, .. } => None,
                // Installed faces are matched by family name, not by their
                // full or PostScript names (TD-212).
                FontFaceSource::Local(name) => base
                    .faces()
                    .iter()
                    .find(|f| {
                        !f.is_web() && f.families().iter().any(|n| n.eq_ignore_ascii_case(name))
                    })
                    .cloned(),
            };
            if face.is_some() {
                break;
            }
        }
        if let Some(face) = face {
            faces.push(face.with_descriptors(&FaceDescriptors {
                family: rule.family.to_string(),
                weight: rule.weight,
                style: style(rule.style),
                stretch: rule.stretch,
                unicode_range: rule.unicode_range.clone(),
            }));
        }
    }
    if faces.is_empty() {
        return None;
    }
    let mut database = base.clone();
    // The last matching rule wins, and equal web faces keep insertion order.
    for face in faces.into_iter().rev() {
        database.add_web_face(face);
    }
    Some(database)
}

#[derive(Clone)]
struct CachedNetworkFace {
    face: Option<Face>,
    elapsed: Duration,
    bytes: usize,
    cors_blocked: bool,
}

fn prefetch_font_urls(rules: &[Arc<FontFaceRule>], session: &dyn Session, max_fonts: usize) {
    let mut preloads: Vec<Preload> = Vec::new();
    let priority = default_priority(&ResourceKind::Font);
    for rule in rules {
        if preloads.len() >= max_fonts {
            break;
        }
        for source in &rule.sources {
            if let FontFaceSource::Url { url: Some(url), .. } = source {
                if matches!(url.scheme(), "http" | "https") {
                    preloads.push((url.clone(), ResourceKind::Font, priority));
                    break;
                }
            }
        }
    }
    if !preloads.is_empty() {
        session.prefetch(&preloads);
    }
}

/// Load `@font-face` rules over a [`NetworkSession`] with anonymous CORS
/// (`Destination::Font`, `RequestMode::Cors`), WOFF/WOFF2/TTF/OTF decoding,
/// `font-display` policy resolution, and explicit font count and byte budgets.
///
/// `displays` supplies the [`FontDisplay`] policy for each rule in `rules`
/// (missing entries default to [`FontDisplay::Auto`]).
pub fn load_network_web_fonts(
    rules: &[Arc<FontFaceRule>],
    displays: &[FontDisplay],
    base: &FontDatabase,
    session: &NetworkSession,
    limits: WebFontLimits,
) -> FontLoadOutcome {
    let cancellation = CancellationToken::default();
    load_session_web_fonts(
        rules,
        displays,
        base,
        session,
        limits,
        &cancellation,
        None,
        &[],
        false,
    )
}

/// Build `base` merged with the network web fonts activated by `rules`, or
/// `None` when no rule yields an active web font.
pub fn database_network(
    rules: &[Arc<FontFaceRule>],
    displays: &[FontDisplay],
    base: &FontDatabase,
    session: &NetworkSession,
    limits: WebFontLimits,
) -> Option<FontDatabase> {
    load_network_web_fonts(rules, displays, base, session, limits).database
}

/// Shared session-backed web font loader used by both [`load_network_web_fonts`]
/// and `loader.rs` (including split-process renderers and `live_page`).
#[allow(
    clippy::too_many_arguments,
    reason = "session font load joins rules, display policies, base database, session, limits, cancellation, applied cache, and script bytes"
)]
pub(crate) fn load_session_web_fonts(
    rules: &[Arc<FontFaceRule>],
    displays: &[FontDisplay],
    base: &FontDatabase,
    session: &dyn Session,
    limits: WebFontLimits,
    cancellation: &CancellationToken,
    applied: Option<&AppliedLocalFiles>,
    script_data: &[Vec<u8>],
    nonblocking: bool,
) -> FontLoadOutcome {
    const SCRIPT_FONT_SCHEME: &str = "rustic-script-font";

    if rules.is_empty() {
        return FontLoadOutcome {
            database: None,
            entries: Vec::new(),
            fetched_count: 0,
            bytes_spent: 0,
        };
    }

    prefetch_font_urls(rules, session, limits.max_fonts);

    let doc_origin = session.document_url().origin();
    let font_limits = FontLimits::default();
    let mut fetched: HashMap<String, CachedNetworkFace> = HashMap::new();
    let mut spent = 0usize;
    let mut faces = Vec::new();
    let mut entries = Vec::with_capacity(rules.len());
    // Allow fast/cached `font-display: swap` fonts to finish within a brief
    // 50 ms FCP grace window without FOUT; defer slower network downloads.
    let fcp_font_deadline = Instant::now() + Duration::from_millis(50);

    for (index, rule) in rules.iter().enumerate() {
        let display = displays.get(index).copied().unwrap_or_default();
        let mut chosen_face: Option<Face> = None;
        let mut chosen_elapsed = Duration::ZERO;
        let mut chosen_bytes = 0usize;
        let mut cors_blocked = false;
        let mut last_url: Option<String> = None;

        for source in &rule.sources {
            if cancellation.check().is_err() {
                break;
            }
            match source {
                FontFaceSource::Url { url: Some(url), .. } => {
                    let key = url.serialize();
                    last_url = Some(key.clone());

                    if url.scheme() == SCRIPT_FONT_SCHEME {
                        let data = key
                            .strip_prefix(SCRIPT_FONT_SCHEME)
                            .and_then(|rest| rest.strip_prefix(':'))
                            .and_then(|idx| idx.parse::<usize>().ok())
                            .and_then(|idx| script_data.get(idx));
                        if let Some(bytes) = data {
                            if bytes.len() <= limits.max_bytes.saturating_sub(spent) {
                                if let Some(face) = parse(bytes.clone(), &font_limits) {
                                    chosen_bytes = bytes.len();
                                    chosen_face = Some(face);
                                    break;
                                }
                            }
                        }
                        continue;
                    }

                    if url.scheme() == "data" {
                        if let Some(decoded) = rustic_net::data_url::process_data_url(url) {
                            let bytes = decoded.body;
                            if bytes.len() <= limits.max_bytes.saturating_sub(spent) {
                                if let Some(face) = parse(bytes.clone(), &font_limits) {
                                    spent = spent.saturating_add(bytes.len());
                                    chosen_bytes = bytes.len();
                                    chosen_face = Some(face);
                                    break;
                                }
                            }
                        }
                        continue;
                    }

                    if let Some(cached) = fetched.get(&key) {
                        cors_blocked |= cached.cors_blocked;
                        if let Some(face) = &cached.face {
                            chosen_face = Some(face.clone());
                            chosen_elapsed = cached.elapsed;
                            break;
                        }
                        continue;
                    }

                    if fetched.len() >= limits.max_fonts {
                        continue;
                    }

                    let remaining = limits.max_bytes.saturating_sub(spent);
                    if remaining == 0 {
                        continue;
                    }

                    if nonblocking && display == FontDisplay::Swap {
                        if let Some(applied_files) = applied {
                            if !applied_files.contains(url) {
                                while session.resource_pending(url, &ResourceKind::Font) {
                                    if Instant::now() >= fcp_font_deadline {
                                        applied_files.defer_font(url.clone());
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(1));
                                }
                                if session.resource_pending(url, &ResourceKind::Font) {
                                    applied_files.defer_font(url.clone());
                                    continue;
                                }
                            }
                        }
                    }

                    let started = Instant::now();
                    let fetched_result = match applied {
                        Some(applied_files) => applied_files
                            .read(url, remaining, || {
                                session.fetch(url, &ResourceKind::Font, remaining)
                            })
                            .map(|bytes| bytes.to_vec()),
                        None => session.fetch(url, &ResourceKind::Font, remaining),
                    };
                    let elapsed = started.elapsed();

                    let cross_origin = !url.origin().is_same_origin(&doc_origin);
                    let cached = match fetched_result {
                        Ok(bytes) => {
                            let len = bytes.len();
                            spent = spent.saturating_add(len).min(limits.max_bytes);
                            let face = parse(bytes, &font_limits);
                            CachedNetworkFace {
                                face,
                                elapsed,
                                bytes: len,
                                cors_blocked: false,
                            }
                        }
                        Err(FetchError::Blocked) => CachedNetworkFace {
                            face: None,
                            elapsed,
                            bytes: 0,
                            cors_blocked: cross_origin,
                        },
                        Err(_) => CachedNetworkFace {
                            face: None,
                            elapsed,
                            bytes: 0,
                            cors_blocked: false,
                        },
                    };
                    cors_blocked |= cached.cors_blocked;
                    let found_face = cached.face.clone();
                    let found_bytes = cached.bytes;
                    fetched.insert(key, cached);
                    if let Some(face) = found_face {
                        chosen_face = Some(face);
                        chosen_elapsed = elapsed;
                        chosen_bytes = found_bytes;
                        break;
                    }
                }
                FontFaceSource::Url { url: None, .. } => {}
                FontFaceSource::Local(name) => {
                    let local = base
                        .faces()
                        .iter()
                        .find(|f| {
                            !f.is_web() && f.families().iter().any(|n| n.eq_ignore_ascii_case(name))
                        })
                        .cloned();
                    if let Some(face) = local {
                        chosen_face = Some(face);
                        chosen_elapsed = Duration::ZERO;
                        break;
                    }
                }
            }
        }

        let (state, decision) = match chosen_face {
            Some(face) => {
                let decision =
                    resolve_font_display(display, FontFaceLoadState::Loaded, chosen_elapsed);
                if decision == FontDisplayDecision::UseWebFont {
                    faces.push(face.with_descriptors(&FaceDescriptors {
                        family: rule.family.to_string(),
                        weight: rule.weight,
                        style: style(rule.style),
                        stretch: rule.stretch,
                        unicode_range: rule.unicode_range.clone(),
                    }));
                    (FontFaceLoadState::Loaded, decision)
                } else {
                    (FontFaceLoadState::TimedOut, decision)
                }
            }
            None => (
                FontFaceLoadState::Failed,
                resolve_font_display(display, FontFaceLoadState::Failed, chosen_elapsed),
            ),
        };

        entries.push(FontFaceOutcome {
            family: rule.family.to_string(),
            display,
            state,
            decision,
            bytes: chosen_bytes,
            cors_blocked,
            url: last_url,
        });
    }

    let database = if faces.is_empty() {
        None
    } else {
        let mut db = base.clone();
        // The last matching rule wins, and equal web faces keep insertion order.
        for face in faces.into_iter().rev() {
            db.add_web_face(face);
        }
        Some(db)
    };

    FontLoadOutcome {
        database,
        entries,
        fetched_count: fetched.len(),
        bytes_spent: spent,
    }
}
