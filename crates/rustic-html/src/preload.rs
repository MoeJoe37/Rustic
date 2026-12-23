//! The speculative preload scanner (PERF-09, ADR 0118).
//!
//! While the document parser waits for a parser-blocking script, a second,
//! lightweight tokenizer reads the bytes that have arrived ahead of it and
//! reports the subresources the parser is likely to request: scripts,
//! stylesheets, images (with their `srcset`, `sizes` and `picture`
//! sources, chosen later against the view), and `<link rel=preload>`,
//! `modulepreload`, `preconnect` and `dns-prefetch` hints.
//!
//! The scanner builds no tree. It runs the real [`HtmlTokenizer`] and
//! switches its text mode the way the tree builder would for the
//! raw-text elements (`script`, `style`, `textarea`, `title`, `xmp`,
//! `iframe`, `noembed`, `noframes`, `noscript` when scripting is on, and
//! `plaintext`), so markup inside comments, scripts and other raw text is
//! never mistaken for a resource. It reports nothing inside `<template>`
//! contents or SVG/MathML foreign content, and nothing for lazy images,
//! `nomodule` scripts, data blocks and inline scripts.
//!
//! Its candidates are only hints: they carry the raw attribute values and
//! the first `<base href>` seen before them, and the loader resolves,
//! checks and fetches them through the document's own policies (CSP,
//! mixed content, content filtering), keyed so the parser's own request
//! takes the preload's response instead of fetching again.
//!
//! The scanner stops at the first `<meta http-equiv=content-security-policy>`
//! or `<meta name=referrer>`: a policy declared in the document applies to
//! the requests after it, so nothing past it is fetched speculatively.

use rustic_base::CancellationToken;
use rustic_encoding::Encoding;

use crate::{HtmlError, HtmlTokenizer, Tag, Token, TokenizerLimits, TokenizerMode};

/// Most candidates one scanner reports over a document.
pub const MAX_PRELOAD_CANDIDATES: usize = 512;
/// Most `<source>` elements kept for one `<picture>`.
const MAX_PICTURE_SOURCES: usize = 16;

/// Inline speculation-rule sets kept at most per document.
pub const MAX_SPECULATION_RULE_SETS: usize = 8;

/// Bytes of one inline speculation-rule set kept at most; a longer one is
/// dropped whole.
pub const MAX_SPECULATION_RULES_BYTES: usize = 64 * 1024;

/// A `<source>` of a `<picture>`, in document order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PictureSource {
    /// The `srcset` attribute.
    pub srcset: Option<String>,
    /// The `sizes` attribute.
    pub sizes: Option<String>,
    /// The `media` attribute.
    pub media: Option<String>,
    /// The `type` attribute.
    pub mime_type: Option<String>,
}

/// What a candidate is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreloadKind {
    /// An external classic or module script.
    Script {
        /// A module script (`type=module`).
        module: bool,
        /// The `async` attribute.
        is_async: bool,
        /// The `defer` attribute (meaningful for classic scripts).
        defer: bool,
        /// The `nonce` attribute.
        nonce: Option<String>,
    },
    /// `<link rel=stylesheet>`.
    Stylesheet {
        /// The `media` attribute.
        media: Option<String>,
    },
    /// An `<img>`, possibly inside a `<picture>`.
    Image {
        /// The `srcset` attribute.
        srcset: Option<String>,
        /// The `sizes` attribute.
        sizes: Option<String>,
        /// The `<picture>`'s `<source>` elements before the image.
        sources: Vec<PictureSource>,
        /// How many images the scanner reported before this one.
        index: usize,
    },
    /// `<link rel=preload>`.
    Preload {
        /// The `as` attribute, ASCII-lowercased.
        destination: String,
        /// The `type` attribute.
        mime_type: Option<String>,
        /// The `media` attribute.
        media: Option<String>,
        /// The `imagesrcset` attribute.
        image_srcset: Option<String>,
        /// The `imagesizes` attribute.
        image_sizes: Option<String>,
        /// The `nonce` attribute.
        nonce: Option<String>,
    },
    /// `<link rel=modulepreload>`.
    ModulePreload,
    /// `<link rel=preconnect>`.
    Preconnect,
    /// `<link rel=dns-prefetch>`.
    DnsPrefetch,
}

/// A subresource the parser is likely to request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreloadCandidate {
    /// What it is.
    pub kind: PreloadKind,
    /// The raw URL (`src` or `href`), not resolved; `None` for an image
    /// whose `srcset` alone names its sources.
    pub url: Option<String>,
    /// The first `<base href>` seen before the candidate.
    pub base: Option<String>,
    /// The `fetchpriority` attribute.
    pub fetch_priority: Option<String>,
    /// The `crossorigin` attribute (present with an empty value counts).
    pub cross_origin: Option<String>,
    /// The `referrerpolicy` attribute.
    pub referrer_policy: Option<String>,
    /// The `integrity` attribute.
    pub integrity: Option<String>,
}

/// Why the scanner stopped reporting candidates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanStop {
    /// A `<meta http-equiv=content-security-policy>`.
    MetaPolicy,
    /// A `<meta name=referrer>`.
    MetaReferrer,
    /// [`MAX_PRELOAD_CANDIDATES`] were reported.
    CandidateLimit,
    /// The tokenizer hit a limit or was cancelled.
    Tokenizer,
}

/// The speculative scanner of one document's bytes.
#[derive(Debug)]
pub struct PreloadScanner {
    tokenizer: HtmlTokenizer,
    scripting: bool,
    template_depth: usize,
    foreign_depth: usize,
    picture: Option<Vec<PictureSource>>,
    base: Option<String>,
    images: usize,
    reported: usize,
    stopped: Option<ScanStop>,
    /// The text of the inline `<script type=speculationrules>` being read,
    /// `None` outside one (or once it grew too long).
    rules_text: Option<String>,
    /// Whether the speculation-rule set being read is still within
    /// [`MAX_SPECULATION_RULES_BYTES`].
    rules_fit: bool,
    /// Finished inline speculation-rule sets not taken yet.
    rules: Vec<String>,
    /// Inline speculation-rule sets seen so far.
    rule_sets: usize,
}

fn attribute<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attributes()
        .iter()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn owned(tag: &Tag, name: &str) -> Option<String> {
    attribute(tag, name).map(str::to_owned)
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')
}

fn trimmed(value: &str) -> &str {
    value.trim_matches(is_space)
}

/// HTML's JavaScript MIME type essence match, for classic script `type`.
fn is_javascript_type(value: &str) -> bool {
    let value = trimmed(value).to_ascii_lowercase();
    matches!(
        value.as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

impl PreloadScanner {
    /// A scanner for a document decoded with `encoding`, with scripting
    /// on or off (it decides how `<noscript>` is read). The tokenizer
    /// gets `limits`; hitting one stops the scan, never the load.
    pub fn new(
        encoding: Encoding,
        scripting: bool,
        limits: TokenizerLimits,
        cancellation: CancellationToken,
    ) -> Result<Self, HtmlError> {
        let mut tokenizer = HtmlTokenizer::new(limits, cancellation)?;
        tokenizer.set_initial_encoding(encoding);
        Ok(Self {
            tokenizer,
            scripting,
            template_depth: 0,
            foreign_depth: 0,
            picture: None,
            base: None,
            images: 0,
            reported: 0,
            stopped: None,
            rules_text: None,
            rules_fit: false,
            rules: Vec::new(),
            rule_sets: 0,
        })
    }

    /// The inline `<script type=speculationrules>` texts read since the
    /// last call, in document order (at most
    /// [`MAX_SPECULATION_RULE_SETS`] per document, each at most
    /// [`MAX_SPECULATION_RULES_BYTES`]). The caller parses and checks them.
    pub fn take_speculation_rules(&mut self) -> Vec<String> {
        std::mem::take(&mut self.rules)
    }

    /// Why the scanner stopped, if it did.
    pub fn stopped(&self) -> Option<ScanStop> {
        self.stopped
    }

    /// Add document bytes that arrived; a stopped scanner ignores them.
    pub fn write(&mut self, bytes: &[u8]) {
        if self.stopped.is_none() && self.tokenizer.write(bytes).is_err() {
            self.stopped = Some(ScanStop::Tokenizer);
        }
    }

    /// The document's bytes all arrived.
    pub fn end(&mut self) {
        if self.stopped.is_none() && self.tokenizer.end().is_err() {
            self.stopped = Some(ScanStop::Tokenizer);
        }
    }

    /// Read every token available now and return the candidates found.
    pub fn scan(&mut self) -> Vec<PreloadCandidate> {
        let mut found = Vec::new();
        while self.stopped.is_none() {
            let token = match self.tokenizer.next_token() {
                Ok(Some(token)) => token,
                Ok(None) => break,
                Err(_) => {
                    self.stopped = Some(ScanStop::Tokenizer);
                    break;
                }
            };
            match token {
                Token::StartTag(tag) => self.start_tag(&tag, &mut found),
                Token::EndTag(name) => self.end_tag(&name),
                Token::Characters(text) => {
                    if let Some(rules) = self.rules_text.as_mut() {
                        if self.rules_fit && rules.len() + text.len() <= MAX_SPECULATION_RULES_BYTES
                        {
                            rules.push_str(&text);
                        } else {
                            self.rules_fit = false;
                        }
                    }
                }
                Token::Eof => break,
                _ => {}
            }
        }
        found
    }

    fn end_tag(&mut self, name: &str) {
        if name == "script" {
            if let Some(text) = self.rules_text.take() {
                if self.rules_fit && self.rule_sets < MAX_SPECULATION_RULE_SETS {
                    self.rules.push(text);
                }
                self.rule_sets += 1;
            }
        }
        match name {
            "template" => self.template_depth = self.template_depth.saturating_sub(1),
            "svg" | "math" => self.foreign_depth = self.foreign_depth.saturating_sub(1),
            "picture" => self.picture = None,
            _ => {}
        }
    }

    fn start_tag(&mut self, tag: &Tag, found: &mut Vec<PreloadCandidate>) {
        let name = tag.name();
        if self.foreign_depth > 0 {
            // Foreign content: no raw-text modes, no HTML resources.
            if matches!(name, "svg" | "math") && !tag.self_closing() {
                self.foreign_depth += 1;
            }
            return;
        }
        // The tree builder's text modes for raw-text elements, chosen
        // right after their start tag.
        let mode = match name {
            "script" => Some(TokenizerMode::ScriptData),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => Some(TokenizerMode::Rawtext),
            "noscript" if self.scripting => Some(TokenizerMode::Rawtext),
            "title" | "textarea" => Some(TokenizerMode::Rcdata),
            "plaintext" => Some(TokenizerMode::Plaintext),
            _ => None,
        };
        if let Some(mode) = mode {
            if self.tokenizer.set_text_mode(mode).is_err() {
                self.stopped = Some(ScanStop::Tokenizer);
                return;
            }
        }
        match name {
            "svg" | "math" => {
                if !tag.self_closing() {
                    self.foreign_depth += 1;
                }
                return;
            }
            "template" => {
                self.template_depth += 1;
                return;
            }
            _ => {}
        }
        if self.template_depth > 0 {
            return;
        }
        // An inline speculation-rule set: its text is read until its end
        // tag (the script data mode was chosen above).
        if name == "script"
            && attribute(tag, "src").is_none()
            && attribute(tag, "type")
                .is_some_and(|value| trimmed(value).eq_ignore_ascii_case("speculationrules"))
        {
            self.rules_text = Some(String::new());
            self.rules_fit = true;
            return;
        }
        let candidate = match name {
            "base" => {
                if self.base.is_none() {
                    self.base = owned(tag, "href");
                }
                None
            }
            "meta" => {
                let http_equiv = attribute(tag, "http-equiv").map(trimmed);
                let meta_name = attribute(tag, "name").map(trimmed);
                if http_equiv.is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy")) {
                    self.stopped = Some(ScanStop::MetaPolicy);
                } else if meta_name.is_some_and(|v| v.eq_ignore_ascii_case("referrer")) {
                    self.stopped = Some(ScanStop::MetaReferrer);
                }
                None
            }
            "script" => Self::script(tag),
            "link" => Self::link(tag),
            "picture" => {
                self.picture = Some(Vec::new());
                None
            }
            "source" => {
                if let Some(sources) = self.picture.as_mut() {
                    if sources.len() < MAX_PICTURE_SOURCES {
                        sources.push(PictureSource {
                            srcset: owned(tag, "srcset"),
                            sizes: owned(tag, "sizes"),
                            media: owned(tag, "media"),
                            mime_type: owned(tag, "type"),
                        });
                    }
                }
                None
            }
            "img" => self.image(tag),
            _ => None,
        };
        if let Some(kind) = candidate {
            let url = match &kind {
                PreloadKind::Image { .. } => owned(tag, "src").filter(|s| !trimmed(s).is_empty()),
                PreloadKind::Script { .. } => owned(tag, "src"),
                _ => owned(tag, "href"),
            };
            found.push(PreloadCandidate {
                kind,
                url,
                base: self.base.clone(),
                fetch_priority: owned(tag, "fetchpriority"),
                cross_origin: owned(tag, "crossorigin"),
                referrer_policy: owned(tag, "referrerpolicy"),
                integrity: owned(tag, "integrity"),
            });
            self.reported += 1;
            if self.reported >= MAX_PRELOAD_CANDIDATES {
                self.stopped = Some(ScanStop::CandidateLimit);
            }
        }
    }

    fn script(tag: &Tag) -> Option<PreloadKind> {
        attribute(tag, "src").filter(|src| !trimmed(src).is_empty())?;
        let module = match attribute(tag, "type") {
            None => false,
            Some(value) if trimmed(value).is_empty() => false,
            Some(value) if trimmed(value).eq_ignore_ascii_case("module") => true,
            Some(value) if is_javascript_type(value) => false,
            // Data blocks, import maps and speculation rules.
            Some(_) => return None,
        };
        if !module {
            if attribute(tag, "language").is_some_and(|value| {
                !value.is_empty() && !is_javascript_type(&format!("text/{value}"))
            }) && attribute(tag, "type").is_none()
            {
                return None;
            }
            // Rustic runs modules, so `nomodule` classics never run.
            if attribute(tag, "nomodule").is_some() {
                return None;
            }
        }
        Some(PreloadKind::Script {
            module,
            is_async: attribute(tag, "async").is_some(),
            defer: attribute(tag, "defer").is_some(),
            nonce: owned(tag, "nonce"),
        })
    }

    fn link(tag: &Tag) -> Option<PreloadKind> {
        let rel = attribute(tag, "rel")?.to_ascii_lowercase();
        attribute(tag, "href").filter(|href| !trimmed(href).is_empty())?;
        let tokens: Vec<&str> = rel.split(is_space).filter(|t| !t.is_empty()).collect();
        let has = |token: &str| tokens.contains(&token);
        if has("stylesheet") {
            let css = attribute(tag, "type").is_none_or(|value| {
                let value = trimmed(value);
                value.is_empty() || value.eq_ignore_ascii_case("text/css")
            });
            if has("alternate") || !css || attribute(tag, "disabled").is_some() {
                return None;
            }
            return Some(PreloadKind::Stylesheet {
                media: owned(tag, "media"),
            });
        }
        if has("modulepreload") {
            return Some(PreloadKind::ModulePreload);
        }
        if has("preload") {
            let destination = attribute(tag, "as")?
                .trim_matches(is_space)
                .to_ascii_lowercase();
            return Some(PreloadKind::Preload {
                destination,
                mime_type: owned(tag, "type"),
                media: owned(tag, "media"),
                image_srcset: owned(tag, "imagesrcset"),
                image_sizes: owned(tag, "imagesizes"),
                nonce: owned(tag, "nonce"),
            });
        }
        if has("preconnect") {
            return Some(PreloadKind::Preconnect);
        }
        if has("dns-prefetch") {
            return Some(PreloadKind::DnsPrefetch);
        }
        None
    }

    fn image(&mut self, tag: &Tag) -> Option<PreloadKind> {
        if attribute(tag, "loading").is_some_and(|v| trimmed(v).eq_ignore_ascii_case("lazy")) {
            return None;
        }
        let srcset = owned(tag, "srcset").filter(|s| !trimmed(s).is_empty());
        let sources = self.picture.clone().unwrap_or_default();
        let has_src = attribute(tag, "src").is_some_and(|s| !trimmed(s).is_empty());
        if !has_src && srcset.is_none() && sources.iter().all(|s| s.srcset.is_none()) {
            return None;
        }
        let index = self.images;
        self.images += 1;
        Some(PreloadKind::Image {
            srcset,
            sizes: owned(tag, "sizes"),
            sources,
            index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_all(html: &[u8], scripting: bool) -> (Vec<PreloadCandidate>, Option<ScanStop>) {
        let mut scanner = PreloadScanner::new(
            Encoding::Utf8,
            scripting,
            TokenizerLimits::default(),
            CancellationToken::default(),
        )
        .unwrap();
        let mut found = Vec::new();
        // One byte at a time: chunking never changes what is found.
        for byte in html {
            scanner.write(std::slice::from_ref(byte));
            found.extend(scanner.scan());
        }
        scanner.end();
        found.extend(scanner.scan());
        (found, scanner.stopped())
    }

    fn urls(found: &[PreloadCandidate]) -> Vec<&str> {
        found.iter().filter_map(|c| c.url.as_deref()).collect()
    }

    #[test]
    fn finds_scripts_sheets_images_and_hints_in_order() {
        let (found, stop) = scan_all(
            b"<!doctype html><link rel=stylesheet href=a.css media=print>\
              <script src=b.js async nonce=n></script><script type=module src=c.js></script>\
              <link rel=preload as=FONT href=d.woff2 crossorigin><link rel=modulepreload href=e.js>\
              <link rel=preconnect href=//f.test><link rel=dns-prefetch href=//g.test>\
              <img src=h.png fetchpriority=high><img srcset='i.png 2x'>",
            true,
        );
        assert_eq!(stop, None);
        assert_eq!(
            urls(&found),
            [
                "a.css", "b.js", "c.js", "d.woff2", "e.js", "//f.test", "//g.test", "h.png"
            ]
        );
        assert_eq!(
            found[0].kind,
            PreloadKind::Stylesheet {
                media: Some("print".into())
            }
        );
        assert_eq!(
            found[1].kind,
            PreloadKind::Script {
                module: false,
                is_async: true,
                defer: false,
                nonce: Some("n".into())
            }
        );
        assert!(
            matches!(&found[3].kind, PreloadKind::Preload { destination, .. } if destination == "font")
        );
        assert_eq!(found[3].cross_origin.as_deref(), Some(""));
        assert_eq!(found[7].fetch_priority.as_deref(), Some("high"));
        assert!(
            matches!(&found[8].kind, PreloadKind::Image { srcset: Some(s), index: 1, .. } if s == "i.png 2x")
        );
        assert_eq!(found[8].url, None);
    }

    #[test]
    fn captures_nonce_on_script_preload() {
        let (found, _) = scan_all(
            b"<link rel='preload' as='script' href='/app.js' nonce='abc123'>",
            true,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url.as_deref(), Some("/app.js"));
        assert!(matches!(
            &found[0].kind,
            PreloadKind::Preload {
                destination,
                nonce: Some(nonce),
                ..
            } if destination == "script" && nonce == "abc123"
        ));
    }

    #[test]
    fn raw_text_comments_templates_and_foreign_content_hide_markup() {
        let (found, _) = scan_all(
            b"<!-- <img src=comment.png> --><script>var s = '<img src=script.png>';</script>\
              <style>/* <link rel=stylesheet href=style.css> */</style>\
              <textarea><img src=textarea.png></textarea><title><img src=title.png></title>\
              <noscript><img src=noscript.png></noscript>\
              <template><img src=template.png></template>\
              <svg><style><img src=svg.png></style><image href=svg-image.png /></svg>\
              <img src=real.png><xmp><img src=xmp.png></xmp><plaintext><img src=plain.png>",
            true,
        );
        assert_eq!(urls(&found), ["real.png"]);
        // With scripting off, `noscript` content is markup.
        let (found, _) = scan_all(b"<noscript><img src=noscript.png></noscript>", false);
        assert_eq!(urls(&found), ["noscript.png"]);
    }

    #[test]
    fn skips_scripts_and_images_that_will_not_load() {
        let (found, _) = scan_all(
            b"<script type=speculationrules src=a.json></script>\
              <script type=importmap src=b.json></script><script nomodule src=c.js></script>\
              <script type=text/plain src=d.txt></script><script>inline()</script>\
              <script type=' text/javascript ' src=e.js></script>\
              <img src=lazy.png loading=LAZY><img><img src=''>\
              <link rel='alternate stylesheet' href=f.css><link rel=stylesheet href=g.css disabled>\
              <link rel=stylesheet type=text/less href=h.less><link rel=preload href=i.js>",
            true,
        );
        assert_eq!(urls(&found), ["e.js"]);
    }

    #[test]
    fn inline_speculation_rules_are_collected_in_order() {
        let mut scanner = PreloadScanner::new(
            Encoding::Utf8,
            true,
            TokenizerLimits::default(),
            CancellationToken::default(),
        )
        .unwrap();
        scanner.write(
            br#"<script type=speculationrules>{"prefetch":[{"urls":["/a<b>"]}]}</script>
              <script type=speculationrules src=x.json></script>
              <template><script type=speculationrules>{"hidden":1}</script></template>
              <script type=" SpeculationRules ">{"second":</script><script>{"js":1}</script>"#,
        );
        scanner.end();
        let found = scanner.scan();
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(
            scanner.take_speculation_rules(),
            [r#"{"prefetch":[{"urls":["/a<b>"]}]}"#, r#"{"second":"#]
        );
        assert!(scanner.take_speculation_rules().is_empty());
    }

    #[test]
    fn base_applies_to_later_candidates_and_picture_sources_travel_with_the_image() {
        let (found, _) = scan_all(
            b"<img src=before.png><base href=/assets/><base href=/ignored/>\
              <picture><source srcset=wide.webp media='(min-width: 900px)' type=image/webp>\
              <source srcset=narrow.png><img src=fallback.png sizes=50vw></picture>\
              <img src=after.png>",
            true,
        );
        assert_eq!(urls(&found), ["before.png", "fallback.png", "after.png"]);
        assert_eq!(found[0].base, None);
        assert_eq!(found[1].base.as_deref(), Some("/assets/"));
        let PreloadKind::Image { sources, index, .. } = &found[1].kind else {
            panic!("an image");
        };
        assert_eq!(*index, 1);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].media.as_deref(), Some("(min-width: 900px)"));
        assert!(matches!(&found[2].kind, PreloadKind::Image { sources, .. } if sources.is_empty()));
    }

    #[test]
    fn document_policies_stop_the_scan() {
        let (found, stop) = scan_all(
            b"<img src=a.png><meta http-equiv=Content-Security-Policy content=\"img-src 'none'\">\
              <img src=b.png>",
            true,
        );
        assert_eq!(urls(&found), ["a.png"]);
        assert_eq!(stop, Some(ScanStop::MetaPolicy));
        let (found, stop) = scan_all(
            b"<img src=a.png><meta name=referrer content=no-referrer><img src=b.png>",
            true,
        );
        assert_eq!(urls(&found), ["a.png"]);
        assert_eq!(stop, Some(ScanStop::MetaReferrer));
    }

    #[test]
    fn limits_stop_the_scan_not_the_load() {
        let mut html = Vec::new();
        for i in 0..MAX_PRELOAD_CANDIDATES + 10 {
            html.extend_from_slice(format!("<img src={i}.png>").as_bytes());
        }
        let (found, stop) = scan_all(&html, true);
        assert_eq!(found.len(), MAX_PRELOAD_CANDIDATES);
        assert_eq!(stop, Some(ScanStop::CandidateLimit));
        let mut scanner = PreloadScanner::new(
            Encoding::Utf8,
            true,
            TokenizerLimits {
                max_input_bytes: 8,
                ..TokenizerLimits::default()
            },
            CancellationToken::default(),
        )
        .unwrap();
        scanner.write(b"<img src=a.png>");
        assert!(scanner.scan().is_empty());
        assert_eq!(scanner.stopped(), Some(ScanStop::Tokenizer));
    }

    #[test]
    fn legacy_encodings_decode_before_scanning() {
        let mut scanner = PreloadScanner::new(
            Encoding::Windows1252,
            true,
            TokenizerLimits::default(),
            CancellationToken::default(),
        )
        .unwrap();
        scanner.write(b"<img src=caf\xe9.png>");
        scanner.end();
        assert_eq!(urls(&scanner.scan()), ["caf\u{e9}.png"]);
    }
}
