//! The loading pipeline's speculative side (PERF-09, ADR 0118): the
//! preload scanner over a network document's bytes, and the requests it
//! starts through the document's session.
//!
//! As the body streams in, every byte that arrived is scanned ahead of
//! the parser by [`rustic_html::PreloadScanner`], so the subresources
//! behind a parser-blocking script start loading while the script does.
//! Each candidate becomes the request the parser would make (same URL
//! resolution against the first `<base href>`, the same destination and
//! CORS mode, the same CSP nonce) with an RFC 9218 priority, and goes
//! through [`Session::prefetch`]: the document's CSP, mixed-content
//! checks, Rustic Block and extension request hooks decide it before it is
//! sent, and the parser's own request takes its response
//! ([`crate::network`] keys them alike), so nothing is fetched twice.
//!
//! What the scanner cannot reproduce exactly is not preloaded: elements
//! with their own `referrerpolicy` (Rustic's subresource fetches use the
//! document's policy, TD-288), `as=font` preloads without `crossorigin`
//! (a no-CORS font request no font load would reuse), `as=fetch`, and
//! `preconnect` / `dns-prefetch` hints, which are recognized but warm no
//! connection (TD-288).

use rustic_base::CancellationToken;
use rustic_css::MediaEnvironment;
use rustic_html::{
    Encoding, PreloadCandidate, PreloadKind, PreloadScanner, Scripting, TokenizerLimits,
};
use rustic_net::FetchPriority;
use rustic_net::loading::{LoadRole, request_priority};
use rustic_url::Url;

use crate::network::{Preload, ResourceKind, Session};
use crate::srcset::{ViewInfo, media_matches, speculative_source};

/// Images the scanner reports first are taken to be in the initial
/// viewport (it knows no layout); later ones are delayable.
const LIKELY_VISIBLE_IMAGES: usize = 5;

/// The preload scanner of one network document.
pub(crate) struct Speculation {
    scanner: PreloadScanner,
    document_url: Url,
    view: ViewInfo,
    environment: MediaEnvironment,
    /// Bytes of the body given to the scanner.
    scanned: usize,
    ended: bool,
    /// Preloads handed to the session.
    issued: usize,
}

impl Speculation {
    /// A scanner for `session`'s document decoded as `encoding`, or `None`
    /// when nothing would be preloaded (a local file, or speculative
    /// loading is off).
    pub(crate) fn start(
        session: &dyn Session,
        encoding: Encoding,
        scripting: Scripting,
        view: rustic_layout::View,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> Option<Self> {
        if session.is_local() || !crate::network::speculative_loading() {
            return None;
        }
        let limits = TokenizerLimits {
            max_input_bytes: max_bytes,
            ..TokenizerLimits::default()
        };
        let scanner = PreloadScanner::new(
            encoding,
            scripting == Scripting::Enabled,
            limits,
            cancellation,
        )
        .ok()?;
        let viewport = view.viewport();
        let view = ViewInfo {
            width: viewport.width().get(),
            height: viewport.height().get(),
            ratio: view.scale().get(),
        };
        let mut environment = MediaEnvironment::screen(view.width, view.height);
        environment.resolution = view.ratio;
        Some(Self {
            scanner,
            document_url: session.document_url().clone(),
            view,
            environment,
            scanned: 0,
            ended: false,
            issued: 0,
        })
    }

    /// Scan the body that arrived so far (`bytes`, all of it when
    /// `complete`) past what was scanned before, and start what it names.
    pub(crate) fn advance(&mut self, session: &dyn Session, bytes: &[u8], complete: bool) {
        if bytes.len() > self.scanned {
            self.scanner.write(&bytes[self.scanned..]);
            self.scanned = bytes.len();
        }
        if complete && !self.ended {
            self.scanner.end();
            self.ended = true;
        }
        let preloads: Vec<Preload> = self
            .scanner
            .scan()
            .iter()
            .filter_map(|candidate| self.request(candidate))
            .collect();
        if !preloads.is_empty() {
            self.issued += preloads.len();
            session.prefetch(&preloads);
        }
    }

    /// Preloads handed to the session so far.
    #[cfg(test)]
    pub(crate) fn issued(&self) -> usize {
        self.issued
    }

    /// The request the parser would make for `candidate`, if the scanner
    /// can reproduce it exactly.
    fn request(&self, candidate: &PreloadCandidate) -> Option<Preload> {
        if candidate
            .referrer_policy
            .as_deref()
            .is_some_and(|policy| !policy.trim().is_empty())
        {
            return None;
        }
        let base = candidate
            .base
            .as_deref()
            .and_then(|href| Url::parse(href, Some(&self.document_url)).ok())
            .unwrap_or_else(|| self.document_url.clone());
        let hint = candidate
            .fetch_priority
            .as_deref()
            .and_then(FetchPriority::parse)
            .unwrap_or_default();
        let media_matches_view = |media: &Option<String>| {
            media
                .as_deref()
                .is_none_or(|m| media_matches(m, &self.environment))
        };
        let (raw, kind, role) = match &candidate.kind {
            PreloadKind::Script {
                module,
                is_async,
                defer,
                nonce,
            } => {
                let role = match (module, is_async, defer) {
                    (_, true, _) => LoadRole::AsyncScript,
                    (true, false, _) | (false, false, true) => LoadRole::DeferredScript,
                    (false, false, false) => LoadRole::ParserBlockingScript,
                };
                if *module && candidate.cross_origin.as_deref() == Some("use-credentials") {
                    return None;
                }
                let kind = ResourceKind::Script {
                    nonce: nonce.clone(),
                    parser_inserted: true,
                    module: *module,
                };
                (candidate.url.clone()?, kind, role)
            }
            PreloadKind::Stylesheet { media } => {
                let role = if media_matches_view(media) {
                    LoadRole::RenderBlockingStyle
                } else {
                    LoadRole::NonBlockingStyle
                };
                let kind = ResourceKind::Stylesheet { quirks: false };
                (candidate.url.clone()?, kind, role)
            }
            PreloadKind::Image {
                srcset,
                sizes,
                sources,
                index,
            } => {
                let chosen = speculative_source(
                    srcset.as_deref(),
                    sizes.as_deref(),
                    candidate.url.as_deref(),
                    sources,
                    self.view,
                )?;
                let role = if *index < LIKELY_VISIBLE_IMAGES {
                    LoadRole::ImageInViewport
                } else {
                    LoadRole::Image
                };
                (chosen.url, ResourceKind::Image, role)
            }
            PreloadKind::Preload {
                destination,
                media,
                image_srcset,
                image_sizes,
                nonce,
                ..
            } => {
                if !media_matches_view(media) {
                    return None;
                }
                let url = candidate.url.clone()?;
                match destination.as_str() {
                    "style" => (
                        url,
                        ResourceKind::Stylesheet { quirks: false },
                        LoadRole::RenderBlockingStyle,
                    ),
                    "script" => (
                        url,
                        ResourceKind::Script {
                            nonce: nonce.clone(),
                            parser_inserted: true,
                            module: false,
                        },
                        LoadRole::ParserBlockingScript,
                    ),
                    "image" => {
                        let chosen = speculative_source(
                            image_srcset.as_deref(),
                            image_sizes.as_deref(),
                            Some(&url),
                            &[],
                            self.view,
                        )?;
                        (chosen.url, ResourceKind::Image, LoadRole::ImageInViewport)
                    }
                    // Fonts load in CORS mode; only a CORS preload is reused.
                    "font" if candidate.cross_origin.is_some() => {
                        (url, ResourceKind::Font, LoadRole::Font)
                    }
                    _ => return None,
                }
            }
            PreloadKind::ModulePreload => (
                candidate.url.clone()?,
                ResourceKind::Script {
                    nonce: None,
                    parser_inserted: true,
                    module: true,
                },
                LoadRole::DeferredScript,
            ),
            PreloadKind::Preconnect | PreloadKind::DnsPrefetch => return None,
        };
        let url = Url::parse(raw.trim(), Some(&base)).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        Some((url, kind, request_priority(role, hint)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A session that records what it was asked to preload.
    #[derive(Debug)]
    struct Recording {
        url: Url,
        csp: rustic_net::csp::CspList,
        asked: RefCell<Vec<Preload>>,
    }

    impl Session for Recording {
        fn document_url(&self) -> &Url {
            &self.url
        }
        fn csp(&self) -> &rustic_net::csp::CspList {
            &self.csp
        }
        fn fetch(
            &self,
            _: &Url,
            _: &ResourceKind,
            _: usize,
        ) -> Result<Vec<u8>, rustic_style::FetchError> {
            Err(rustic_style::FetchError::Failed)
        }
        fn prefetch(&self, requests: &[Preload]) {
            self.asked.borrow_mut().extend_from_slice(requests);
        }
        fn charset_of(&self, _: &Url) -> Option<String> {
            None
        }
        fn script_fetch(
            &self,
            _: rustic_engine::ScriptRequest,
        ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
            Err(rustic_engine::NetworkFailure)
        }
        fn storage_host(
            &self,
        ) -> Result<Option<std::rc::Rc<dyn rustic_engine::StorageHost>>, String> {
            Ok(None)
        }
        fn finish(&self) -> Result<(), String> {
            Ok(())
        }
    }

    fn scan(html: &[u8]) -> Vec<(String, String, u8)> {
        let session = Recording {
            url: Url::parse("https://a.test/dir/page.html", None).unwrap(),
            csp: rustic_net::csp::CspList::default(),
            asked: RefCell::new(Vec::new()),
        };
        let mut speculation = Speculation::start(
            &session,
            Encoding::Utf8,
            Scripting::Enabled,
            crate::loader::default_view(),
            1 << 20,
            CancellationToken::default(),
        )
        .unwrap();
        // Half, then the rest: what arrives is scanned as it arrives.
        let (first, _) = html.split_at(html.len() / 2);
        speculation.advance(&session, first, false);
        speculation.advance(&session, html, true);
        assert_eq!(speculation.issued(), session.asked.borrow().len());
        session
            .asked
            .borrow()
            .iter()
            .map(|(url, kind, priority)| {
                let kind = match kind {
                    ResourceKind::Stylesheet { .. } => "style".to_owned(),
                    ResourceKind::Image => "image".to_owned(),
                    ResourceKind::Font => "font".to_owned(),
                    ResourceKind::Script { module, nonce, .. } => {
                        format!(
                            "script module={module} nonce={}",
                            nonce.as_deref().unwrap_or("")
                        )
                    }
                };
                (url.serialize(), kind, priority.urgency)
            })
            .collect()
    }

    #[test]
    fn candidates_become_the_parsers_requests_with_priorities() {
        let asked = scan(
            b"<!doctype html><link rel=stylesheet href=a.css><link rel=stylesheet href=p.css media=print>\
              <script src=b.js nonce=n></script><script src=c.js async fetchpriority=low></script>\
              <script type=module src=m.js></script><base href=/other/>\
              <img src=i.png><img srcset='x1.png 1x, x2.png 2x'>\
              <link rel=preload as=font href=f.woff2 crossorigin><link rel=preload as=font href=g.woff2>\
              <link rel=preload as=fetch href=h.json><link rel=preconnect href=https://c.test>\
              <img src=r.png referrerpolicy=no-referrer><img src=data:image/png,x>",
        );
        let expect =
            |url: &str, kind: &str, urgency: u8| (url.to_owned(), kind.to_owned(), urgency);
        assert_eq!(
            asked,
            [
                expect("https://a.test/dir/a.css", "style", 0),
                expect("https://a.test/dir/p.css", "style", 4),
                expect("https://a.test/dir/b.js", "script module=false nonce=n", 1),
                expect("https://a.test/dir/c.js", "script module=false nonce=", 4),
                expect("https://a.test/dir/m.js", "script module=true nonce=", 2),
                expect("https://a.test/other/i.png", "image", 3),
                // The default view is 1x.
                expect("https://a.test/other/x1.png", "image", 3),
                expect("https://a.test/other/f.woff2", "font", 1),
            ]
        );
    }
}
