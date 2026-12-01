//! Versioned embedding contract for Rustic hosts (`release.embedding`).
//!
//! # Ownership and Thread Affinity
//!
//! - [`Embedder`] and [`EmbeddedDocument`] are single-thread owned (`!Send` and
//!   `!Sync`). All DOM, script, timer, and rendering calls must execute on the
//!   thread that created them.
//! - [`CancellationToken`] is `Send + Sync` and cheaply cloneable so watchdog
//!   or UI threads can request cooperative cancellation without touching engine
//!   state.
//!
//! # Deterministic Event Ordering
//!
//! Each turn follows [`EVENT_LOOP_ORDER`]:
//! 1. [`EventPhase::Parse`] — incremental HTML tokenization/tree construction
//!    and parser-inserted inline script boundaries.
//! 2. [`EventPhase::MicrotaskCheckpoint`] — promise/microtask drain after every
//!    task.
//! 3. [`EventPhase::Timers`] — due timer tasks ordered by monotonic [`Clock`].
//! 4. [`EventPhase::AnimationFrame`] — `requestAnimationFrame` callbacks when a
//!    rendering opportunity is offered.
//! 5. [`EventPhase::Render`] — host renderer invocation with a
//!    [`crate::RenderFrame`] ticket.
//!
//! # Shutdown
//!
//! [`Embedder::shutdown`] and [`EmbeddedDocument::shutdown`] are idempotent.
//! Shutting down cancels all associated [`CancellationToken`]s and releases
//! pending timers, script queues, and observers cleanly. Post-shutdown calls
//! return [`EmbedderError::Shutdown`].

use std::cell::Ref;
use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::time::Duration;

use rustic_base::{
    CancellationToken, Clock, Diagnostic, DiagnosticLog, SourceId, SourceRevision, SystemClock,
};
use rustic_dom::Document;
use rustic_html::{HtmlError, ParseError as HtmlParseError, ParserLimits};
use rustic_js::Source;
use rustic_url::{Url, UrlParser};

use crate::{
    ConsoleLog, DocumentStartError, DocumentTurn, Engine, EngineDocument, ScriptFailure,
    ScriptLoadError, ScriptQueueError, ScriptStop, ScriptTurn, ScriptedDocument, TaskLimits,
    TimerId, Viewport, ViewportError,
};

/// Current major version of Rustic's host embedding contract.
pub const EMBEDDING_API_VERSION: u32 = 1;

/// Semantic version pair `(major, minor)` for embedding contract negotiation.
///
/// Compatibility follows semver rules: major versions must match exactly, and
/// the host's requested minor version must be less than or equal to the engine's
/// supported minor version.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EmbeddingContractVersion {
    /// Breaking contract revision.
    pub major: u32,
    /// Additive backwards-compatible revision within `major`.
    pub minor: u32,
}

impl EmbeddingContractVersion {
    /// The contract version implemented by this build of `rustic-engine`.
    pub const CURRENT: Self = Self {
        major: EMBEDDING_API_VERSION,
        minor: 0,
    };

    /// Construct a contract version pair.
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Return `true` when `self` (the engine's version) satisfies `requested`.
    pub const fn is_compatible_with(self, requested: Self) -> bool {
        self.major == requested.major && requested.minor <= self.minor
    }
}

impl Default for EmbeddingContractVersion {
    fn default() -> Self {
        Self::CURRENT
    }
}

impl fmt::Display for EmbeddingContractVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Capabilities supported by the engine or required by an embedder host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmbeddingCapabilities {
    /// JavaScript execution (`ScriptedDocument`, microtasks, timers).
    pub scripting: bool,
    /// Isolated script worlds / worker execution contexts.
    pub isolated_workers: bool,
    /// HTML 2D Canvas rendering surface support.
    pub canvas_2d: bool,
    /// IndexedDB transactional storage support.
    pub indexed_db: bool,
    /// Service Worker registration and lifecycle support.
    pub service_workers: bool,
    /// WebAssembly module compilation and execution support.
    pub wasm: bool,
    /// Cross-thread cooperative cancellation via [`CancellationToken`].
    pub cooperative_cancellation: bool,
    /// Structured redaction-aware diagnostics via [`DiagnosticLog`].
    pub structured_diagnostics: bool,
}

impl EmbeddingCapabilities {
    /// Capabilities implemented and supported by this engine build.
    pub const fn engine_supported() -> Self {
        Self {
            scripting: true,
            isolated_workers: true,
            canvas_2d: true,
            indexed_db: true,
            service_workers: true,
            wasm: true,
            cooperative_cancellation: true,
            structured_diagnostics: true,
        }
    }

    /// Minimal baseline capability requirement (cancellation + diagnostics).
    pub const fn minimal() -> Self {
        Self {
            scripting: false,
            isolated_workers: false,
            canvas_2d: false,
            indexed_db: false,
            service_workers: false,
            wasm: false,
            cooperative_cancellation: true,
            structured_diagnostics: true,
        }
    }

    /// Return the name of the first required capability not supported by `self`.
    pub const fn first_unsupported(&self, required: &Self) -> Option<&'static str> {
        if required.scripting && !self.scripting {
            return Some("scripting");
        }
        if required.isolated_workers && !self.isolated_workers {
            return Some("isolated_workers");
        }
        if required.canvas_2d && !self.canvas_2d {
            return Some("canvas_2d");
        }
        if required.indexed_db && !self.indexed_db {
            return Some("indexed_db");
        }
        if required.service_workers && !self.service_workers {
            return Some("service_workers");
        }
        if required.wasm && !self.wasm {
            return Some("wasm");
        }
        if required.cooperative_cancellation && !self.cooperative_cancellation {
            return Some("cooperative_cancellation");
        }
        if required.structured_diagnostics && !self.structured_diagnostics {
            return Some("structured_diagnostics");
        }
        None
    }

    /// Return `true` when every capability requested in `required` is enabled in `self`.
    pub const fn supports(&self, required: &Self) -> bool {
        self.first_unsupported(required).is_none()
    }
}

impl Default for EmbeddingCapabilities {
    fn default() -> Self {
        Self::minimal()
    }
}

/// Deterministic turn-ordering phases guaranteed by the embedding contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventPhase {
    /// Incremental HTML parsing and parser-inserted inline script execution.
    Parse,
    /// Promise and microtask queue checkpoint following each task.
    MicrotaskCheckpoint,
    /// Monotonic-clock timer callbacks whose deadlines have elapsed.
    Timers,
    /// `requestAnimationFrame` callbacks prior to rendering.
    AnimationFrame,
    /// Host rendering opportunity receiving a validated frame ticket.
    Render,
}

/// Canonical event-loop phase order enforced by [`Embedder`] and [`EmbeddedDocument`].
pub const EVENT_LOOP_ORDER: [EventPhase; 5] = [
    EventPhase::Parse,
    EventPhase::MicrotaskCheckpoint,
    EventPhase::Timers,
    EventPhase::AnimationFrame,
    EventPhase::Render,
];

/// Host configuration and contract negotiation parameters for [`Embedder`].
#[derive(Clone, Copy, Debug)]
pub struct EmbedderConfig {
    /// Contract version requested by the host.
    pub contract_version: EmbeddingContractVersion,
    /// Maximum concurrent live or pending documents admitted by the engine.
    pub max_documents: usize,
    /// Initial validated viewport dimensions.
    pub viewport: Viewport,
    /// Bounded HTML parser limits applied to admitted documents.
    pub parser_limits: ParserLimits,
    /// Bounded script, microtask, and heap limits applied to scripted documents.
    pub task_limits: TaskLimits,
    /// Capabilities the host requires the engine to support.
    pub required_capabilities: EmbeddingCapabilities,
    /// Maximum retained structured diagnostics in the embedder's [`DiagnosticLog`].
    pub max_diagnostic_entries: usize,
    /// Maximum accounted bytes in the embedder's [`DiagnosticLog`].
    pub max_diagnostic_bytes: usize,
}

impl Default for EmbedderConfig {
    fn default() -> Self {
        Self {
            contract_version: EmbeddingContractVersion::CURRENT,
            max_documents: 16,
            viewport: Viewport::new(1280, 720).expect("default viewport is valid"),
            parser_limits: ParserLimits::default(),
            task_limits: TaskLimits::default(),
            required_capabilities: EmbeddingCapabilities::minimal(),
            max_diagnostic_entries: 256,
            max_diagnostic_bytes: 64 * 1024,
        }
    }
}

impl EmbedderConfig {
    /// Negotiate a host-requested contract version against [`EmbeddingContractVersion::CURRENT`].
    pub fn negotiate_version(
        requested: EmbeddingContractVersion,
    ) -> Result<EmbeddingContractVersion, EmbedderError> {
        let supported = EmbeddingContractVersion::CURRENT;
        if supported.is_compatible_with(requested) {
            Ok(supported)
        } else {
            Err(EmbedderError::UnsupportedVersion {
                requested,
                supported,
            })
        }
    }

    /// Validate contract version, required capabilities, and resource configuration.
    pub fn validate(&self) -> Result<EmbeddingContractVersion, EmbedderError> {
        let negotiated = Self::negotiate_version(self.contract_version)?;
        let supported = EmbeddingCapabilities::engine_supported();
        if !supported.supports(&self.required_capabilities) {
            return Err(EmbedderError::InvalidState(
                "host requested an unsupported engine capability",
            ));
        }
        if self.max_documents == 0 {
            return Err(EmbedderError::InvalidState(
                "max_documents must be at least 1",
            ));
        }
        Ok(negotiated)
    }
}

/// Unified host-facing error taxonomy for the versioned embedding contract.
#[derive(Clone, Debug, PartialEq)]
pub enum EmbedderError {
    /// Host requested an incompatible embedding contract version.
    UnsupportedVersion {
        /// Version requested by the host.
        requested: EmbeddingContractVersion,
        /// Version supported by the engine.
        supported: EmbeddingContractVersion,
    },
    /// Operation stopped because cooperative cancellation was signalled.
    Cancelled,
    /// A configured document, parser, script, heap, or diagnostic budget was reached.
    BudgetExceeded(&'static str),
    /// Fatal HTML parsing failure.
    Parse(HtmlParseError),
    /// Script parse, compile, or uncaught runtime failure.
    Script(ScriptFailure),
    /// The embedder or document has been shut down.
    Shutdown,
    /// Invalid host call, configuration, or lifecycle state.
    InvalidState(&'static str),
}

impl fmt::Display for EmbedderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion {
                requested,
                supported,
            } => write!(
                f,
                "unsupported embedding contract version {requested} (engine supports {supported})"
            ),
            Self::Cancelled => f.write_str("embedding operation cancelled"),
            Self::BudgetExceeded(detail) => write!(f, "embedding budget exceeded: {detail}"),
            Self::Parse(error) => write!(f, "HTML parse error: {error}"),
            Self::Script(failure) => write!(f, "script failure: {failure:?}"),
            Self::Shutdown => f.write_str("embedder or document has shut down"),
            Self::InvalidState(detail) => write!(f, "invalid embedder state: {detail}"),
        }
    }
}

impl Error for EmbedderError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Parse(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ViewportError> for EmbedderError {
    fn from(_: ViewportError) -> Self {
        Self::InvalidState("invalid viewport configuration")
    }
}

impl From<DocumentStartError> for EmbedderError {
    fn from(error: DocumentStartError) -> Self {
        match error {
            DocumentStartError::Shutdown => Self::Shutdown,
            DocumentStartError::DocumentLimit => Self::BudgetExceeded("max_documents limit"),
            DocumentStartError::Capacity => Self::BudgetExceeded("document registry capacity"),
            DocumentStartError::Parser(parse) => Self::from_html_parse_error(parse),
        }
    }
}

impl From<ScriptStop> for EmbedderError {
    fn from(stop: ScriptStop) -> Self {
        match stop {
            ScriptStop::DocumentCancelled => Self::Cancelled,
            ScriptStop::StepLimit => Self::BudgetExceeded("script step budget"),
            ScriptStop::JobLimit => Self::BudgetExceeded("microtask job budget"),
            ScriptStop::OutOfMemory => Self::BudgetExceeded("script heap budget"),
            ScriptStop::FrameIdsExhausted => Self::BudgetExceeded("frame identity space"),
        }
    }
}

impl From<ScriptQueueError> for EmbedderError {
    fn from(error: ScriptQueueError) -> Self {
        match error {
            ScriptQueueError::Stopped(stop) => Self::from(stop),
            ScriptQueueError::Limit => Self::BudgetExceeded("pending script task limit"),
            ScriptQueueError::Capacity => Self::BudgetExceeded("script queue capacity"),
            ScriptQueueError::DeadlineOverflow => Self::InvalidState("timer deadline overflow"),
            ScriptQueueError::InvalidInputTarget => {
                Self::InvalidState("input target outside active document tree")
            }
            ScriptQueueError::TimerIdsExhausted => Self::BudgetExceeded("timer identity space"),
            ScriptQueueError::AnimationIdsExhausted => {
                Self::BudgetExceeded("animation frame identity space")
            }
        }
    }
}

impl From<ScriptLoadError> for EmbedderError {
    fn from(error: ScriptLoadError) -> Self {
        match error {
            ScriptLoadError::Admission(start) => Self::from(start),
            ScriptLoadError::Parse(parse) => Self::from_html_parse_error(parse),
            ScriptLoadError::Stopped(stop) => Self::from(stop),
            ScriptLoadError::InvalidDocumentUrl => Self::InvalidState("invalid document URL"),
            ScriptLoadError::UnknownScriptRequest => {
                Self::InvalidState("unknown script fetch request")
            }
            ScriptLoadError::SourceLimit { .. } => {
                Self::BudgetExceeded("inline script source limit")
            }
        }
    }
}

impl EmbedderError {
    fn from_html_parse_error(error: HtmlParseError) -> Self {
        match error {
            HtmlParseError::Tokenizer(HtmlError::Cancelled) => Self::Cancelled,
            HtmlParseError::Tokenizer(
                HtmlError::InputLimit
                | HtmlError::TokenLimit
                | HtmlError::TokenBytesLimit
                | HtmlError::AttributeLimit,
            ) => Self::BudgetExceeded("HTML parser resource limit"),
            other => Self::Parse(other),
        }
    }
}

/// Single-thread owned host coordinator enforcing the versioned embedding contract.
///
/// `Embedder` is intentionally `!Send` and `!Sync` to enforce single-thread
/// affinity for DOM and script execution. Cross-thread cancellation is
/// supported through [`EmbeddedDocument::cancellation`].
#[derive(Debug)]
pub struct Embedder {
    engine: Engine,
    config: EmbedderConfig,
    negotiated_version: EmbeddingContractVersion,
    diagnostics: DiagnosticLog,
    shutting_down: bool,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl Embedder {
    /// Create a new embedder after negotiating the contract version and
    /// validating capabilities and limits.
    pub fn new(config: EmbedderConfig) -> Result<Self, EmbedderError> {
        let negotiated_version = config.validate()?;
        let engine = Engine::new(config.max_documents);
        let diagnostics =
            DiagnosticLog::new(config.max_diagnostic_entries, config.max_diagnostic_bytes);
        Ok(Self {
            engine,
            config,
            negotiated_version,
            diagnostics,
            shutting_down: false,
            _not_send_sync: PhantomData,
        })
    }

    /// Negotiated embedding contract version.
    pub const fn contract_version(&self) -> EmbeddingContractVersion {
        self.negotiated_version
    }

    /// Capabilities supported by this engine build.
    pub const fn capabilities(&self) -> EmbeddingCapabilities {
        EmbeddingCapabilities::engine_supported()
    }

    /// Active embedder configuration.
    pub const fn config(&self) -> &EmbedderConfig {
        &self.config
    }

    /// Whether [`Self::shutdown`] has been invoked.
    pub const fn is_shutdown(&self) -> bool {
        self.shutting_down
    }

    /// Structured diagnostics captured from HTML/URL parsing and host events.
    pub fn diagnostics(&self) -> &DiagnosticLog {
        &self.diagnostics
    }

    /// Append a structured [`Diagnostic`] to this embedder's bounded log.
    pub fn record_diagnostic(&mut self, diagnostic: Diagnostic) -> Result<(), EmbedderError> {
        if self.shutting_down {
            return Err(EmbedderError::Shutdown);
        }
        self.diagnostics
            .push(diagnostic)
            .map_err(|_| EmbedderError::BudgetExceeded("diagnostic log budget"))
    }

    /// Parse a URL and route any validation or fatal diagnostics through
    /// `rustic-base` into [`Self::diagnostics`].
    pub fn parse_url(&mut self, input: &str, base: Option<&Url>) -> Result<Url, EmbedderError> {
        if self.shutting_down {
            return Err(EmbedderError::Shutdown);
        }
        let revision = SourceId::allocate().ok().map(SourceRevision::initial);
        let report = UrlParser::default().parse_with_diagnostics(input, base);
        let _ = report.collect_diagnostics(revision, &mut self.diagnostics);
        report.into_result().map_err(|err| match err {
            rustic_url::ParseError::Cancelled => EmbedderError::Cancelled,
            rustic_url::ParseError::LimitExceeded => {
                EmbedderError::BudgetExceeded("URL parser limit")
            }
            _ => EmbedderError::InvalidState("URL parse failed"),
        })
    }

    /// Load an HTML document using [`SystemClock`], executing parser-inserted
    /// inline scripts and routing HTML diagnostics into [`Self::diagnostics`].
    pub fn load_html(
        &mut self,
        html: &[u8],
    ) -> Result<EmbeddedDocument<SystemClock>, EmbedderError> {
        self.load_html_with_clock(html, SystemClock::default())
    }

    /// Load an HTML document with a caller-supplied [`Clock`], executing
    /// parser-inserted inline scripts and routing HTML diagnostics into
    /// [`Self::diagnostics`].
    pub fn load_html_with_clock<C: Clock>(
        &mut self,
        html: &[u8],
        clock: C,
    ) -> Result<EmbeddedDocument<C>, EmbedderError> {
        if self.shutting_down {
            return Err(EmbedderError::Shutdown);
        }
        let revision = SourceId::allocate().ok().map(SourceRevision::initial);
        let mut load = self
            .engine
            .begin_inline_scripted_document_with_clock(
                self.config.parser_limits,
                self.config.task_limits,
                clock,
            )
            .map_err(EmbedderError::from)?;
        if let Err(err) = load.feed(html) {
            if let ScriptLoadError::Parse(parse_err) = err {
                let _ = self
                    .diagnostics
                    .push(parse_err.to_base_diagnostic(revision));
            }
            return Err(EmbedderError::from(err));
        }
        let scripted = match load.finish() {
            Ok(doc) => doc,
            Err(err) => {
                if let ScriptLoadError::Parse(parse_err) = err {
                    let _ = self
                        .diagnostics
                        .push(parse_err.to_base_diagnostic(revision));
                }
                return Err(EmbedderError::from(err));
            }
        };
        let cancellation = {
            let doc = scripted.document();
            let _ = doc
                .parsed()
                .collect_diagnostics(revision, &mut self.diagnostics);
            doc.cancellation().clone()
        };
        Ok(EmbeddedDocument {
            inner: Some(scripted),
            cancellation,
            max_source_units: self.config.task_limits.pending_source_units,
            _not_send_sync: PhantomData,
        })
    }

    /// Close document admission and cooperatively cancel every live document.
    ///
    /// Idempotent. All subsequent admission calls return
    /// [`EmbedderError::Shutdown`].
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.engine.shutdown();
    }
}

impl Drop for Embedder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Single-thread owned scripted document governed by the embedding contract.
///
/// `EmbeddedDocument` is `!Send` and `!Sync`. Obtain a `Send + Sync`
/// [`CancellationToken`] via [`Self::cancellation`] to cancel work from another
/// thread.
pub struct EmbeddedDocument<C: Clock = SystemClock> {
    inner: Option<ScriptedDocument<C>>,
    cancellation: CancellationToken,
    max_source_units: usize,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl<C: Clock> fmt::Debug for EmbeddedDocument<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddedDocument")
            .field("is_shutdown", &self.inner.is_none())
            .field("is_cancelled", &self.cancellation.is_cancelled())
            .finish()
    }
}

impl<C: Clock> EmbeddedDocument<C> {
    /// Return a `Send + Sync` cooperative cancellation token for this document.
    pub fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Whether [`Self::shutdown`] has been called on this document.
    pub fn is_shutdown(&self) -> bool {
        self.inner.is_none()
    }

    fn active(&self) -> Result<&ScriptedDocument<C>, EmbedderError> {
        self.inner.as_ref().ok_or(EmbedderError::Shutdown)
    }

    fn active_mut(&mut self) -> Result<&mut ScriptedDocument<C>, EmbedderError> {
        let doc = self.inner.as_mut().ok_or(EmbedderError::Shutdown)?;
        if self.cancellation.is_cancelled() {
            return Err(EmbedderError::Cancelled);
        }
        Ok(doc)
    }

    /// Inspect the underlying [`EngineDocument`] and parsed DOM tree.
    pub fn document(&self) -> Result<Ref<'_, EngineDocument>, EmbedderError> {
        Ok(self.active()?.document())
    }

    /// Inspect the document's monotonic [`Clock`].
    pub fn clock(&self) -> Result<&C, EmbedderError> {
        Ok(self.active()?.clock())
    }

    /// Queue a classic script task for execution on a subsequent turn.
    pub fn queue_script(&mut self, source: &str) -> Result<(), EmbedderError> {
        let limit = self.max_source_units;
        let doc = self.active_mut()?;
        let parsed = Source::from_str_limited(source, limit)
            .map_err(|_| EmbedderError::BudgetExceeded("script source UTF-16 limit"))?;
        doc.queue_script(parsed).map_err(EmbedderError::from)
    }

    /// Schedule a timer script task after `delay` on this document's clock.
    pub fn schedule_script(
        &mut self,
        delay: Duration,
        source: &str,
    ) -> Result<TimerId, EmbedderError> {
        let limit = self.max_source_units;
        let doc = self.active_mut()?;
        let parsed = Source::from_str_limited(source, limit)
            .map_err(|_| EmbedderError::BudgetExceeded("script source UTF-16 limit"))?;
        doc.schedule_script(delay, parsed)
            .map_err(EmbedderError::from)
    }

    /// Duration until the next scheduled timer is due, if any.
    pub fn time_until_next_timer(&mut self) -> Result<Option<Duration>, EmbedderError> {
        let doc = self.active_mut()?;
        doc.time_until_next_timer().map_err(EmbedderError::from)
    }

    /// Execute the next ready task (script, timer, or input) and its microtask
    /// checkpoint.
    pub fn run_next_turn(&mut self) -> Result<Option<ScriptTurn>, EmbedderError> {
        let doc = self.active_mut()?;
        doc.run_next().map_err(EmbedderError::from)
    }

    /// Offer a rendering opportunity so pending `requestAnimationFrame`
    /// callbacks and host rendering can run on the next turn.
    pub fn offer_rendering_opportunity(&mut self) -> Result<(), EmbedderError> {
        let doc = self.active_mut()?;
        doc.offer_rendering_opportunity()
            .map_err(EmbedderError::from)
    }

    /// Run the next ready task, or invoke `render` for an offered rendering
    /// opportunity (after running any queued `requestAnimationFrame` callbacks).
    pub fn run_next_with_render<T>(
        &mut self,
        render: impl FnOnce(&Document) -> T,
    ) -> Result<Option<DocumentTurn<T>>, EmbedderError> {
        let doc = self.active_mut()?;
        doc.run_next_with_render(|engine_doc, _frame| render(engine_doc.parsed().document()))
            .map_err(EmbedderError::from)
    }

    /// Pump ready script/timer turns until idle, bounded by `max_turns`.
    ///
    /// Returns the number of turns executed. Fails with
    /// [`EmbedderError::BudgetExceeded`] if work remains after `max_turns`.
    pub fn pump_until_idle(&mut self, max_turns: usize) -> Result<usize, EmbedderError> {
        let mut executed = 0usize;
        while executed < max_turns {
            match self.run_next_turn()? {
                Some(_) => {
                    executed = executed.saturating_add(1);
                }
                None => return Ok(executed),
            }
        }
        if self.run_next_turn()?.is_some() {
            return Err(EmbedderError::BudgetExceeded(
                "host pump_until_idle turn cap",
            ));
        }
        Ok(executed)
    }

    /// Drain console messages emitted by scripts in this document.
    pub fn take_console_messages(&self) -> Result<ConsoleLog, EmbedderError> {
        Ok(self.active()?.take_console_messages())
    }

    /// Cooperatively cancel and release this document's script agent, pending
    /// timers, and observers cleanly.
    ///
    /// Idempotent. Subsequent calls return [`EmbedderError::Shutdown`].
    pub fn shutdown(&mut self) {
        self.cancellation.cancel();
        let _ = self.inner.take();
    }
}

impl<C: Clock> Drop for EmbeddedDocument<C> {
    fn drop(&mut self) {
        self.shutdown();
    }
}
