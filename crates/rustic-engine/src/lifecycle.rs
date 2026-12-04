use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use rustic_base::CancellationToken;
use rustic_html::{Encoding, HtmlDocumentParser, ParseError, ParsedDocument, ParserLimits};

/// The host's coordinator for pending loads and live documents.
///
/// Each load owns its parser and each live document owns its parsed tree. The
/// coordinator holds only weak references to their cancellation state. A
/// background job can carry a cancellation token without keeping either the
/// parser or the document alive.
#[derive(Debug)]
pub struct Engine {
    documents: Vec<Weak<CancellationToken>>,
    max_documents: usize,
    shutting_down: bool,
    /// The profile's script code cache (PERF-12), shared by the scripted
    /// `http(s)` documents this engine admits.
    code_cache: Option<Rc<RefCell<rustic_js::CodeCache>>>,
}

impl Engine {
    /// Set the maximum number of concurrent pending and completed documents.
    pub const fn new(max_documents: usize) -> Self {
        Self {
            documents: Vec::new(),
            max_documents,
            shutting_down: false,
            code_cache: None,
        }
    }

    /// Share `cache` with every scripted `http(s)` document admitted from
    /// now on (PERF-12, ADR 0120). A document keeps and finds its classic
    /// scripts only under its own origin, so one origin can neither read
    /// another's entries nor learn from a hit's timing that it loaded a
    /// script. Give each profile (and each private session) its own cache;
    /// `None` stops sharing.
    pub fn set_code_cache(&mut self, cache: Option<Rc<RefCell<rustic_js::CodeCache>>>) {
        self.code_cache = cache;
    }

    /// The cache [`Self::set_code_cache`] shares, if any.
    pub fn code_cache(&self) -> Option<&Rc<RefCell<rustic_js::CodeCache>>> {
        self.code_cache.as_ref()
    }

    /// Admit an inert HTML load, with the same independent limits as the parser.
    pub fn begin_document(
        &mut self,
        limits: ParserLimits,
    ) -> Result<DocumentLoad, DocumentStartError> {
        let scope = self.open_document_scope()?;
        let parser = HtmlDocumentParser::new(limits, scope.cancellation().clone())
            .map_err(DocumentStartError::Parser)?;
        Ok(DocumentLoad {
            pending: Some(PendingDocument { scope, parser }),
        })
    }

    pub(crate) fn open_document_scope(&mut self) -> Result<DocumentScope, DocumentStartError> {
        if self.shutting_down {
            return Err(DocumentStartError::Shutdown);
        }
        self.documents
            .retain(|document| document.strong_count() != 0);
        if self.documents.len() == self.max_documents {
            return Err(DocumentStartError::DocumentLimit);
        }
        self.documents
            .try_reserve(1)
            .map_err(|_| DocumentStartError::Capacity)?;
        let scope = DocumentScope(Arc::new(CancellationToken::default()));
        self.documents.push(Arc::downgrade(&scope.0));
        Ok(scope)
    }

    /// Close admission and signal every pending and live document to stop.
    ///
    /// This is idempotent. Cancellation is cooperative. Hosts release their
    /// document owners and join any work they started at their own safe points.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        for document in self.documents.drain(..).filter_map(|weak| weak.upgrade()) {
            document.cancel();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Why the engine could not admit a new document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentStartError {
    /// The engine has shut down.
    Shutdown,
    /// All configured document slots are in use.
    DocumentLimit,
    /// The document registry could not grow.
    Capacity,
    /// Parser initialization failed.
    Parser(ParseError),
}

impl fmt::Display for DocumentStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shutdown => f.write_str("engine has shut down"),
            Self::DocumentLimit => f.write_str("engine document limit reached"),
            Self::Capacity => f.write_str("cannot allocate an engine document slot"),
            Self::Parser(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DocumentStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parser(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct DocumentScope(Arc<CancellationToken>);

impl DocumentScope {
    pub(crate) fn cancellation(&self) -> &CancellationToken {
        &self.0
    }
}

impl Drop for DocumentScope {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Debug)]
struct PendingDocument {
    scope: DocumentScope,
    parser: HtmlDocumentParser,
}

/// An admitted HTML load that privately owns the partial tree.
#[derive(Debug)]
pub struct DocumentLoad {
    pending: Option<PendingDocument>,
}

impl DocumentLoad {
    /// Select the original byte decoder before feeding HTML.
    pub fn set_initial_encoding(&mut self, encoding: Encoding) -> Result<(), ParseError> {
        let pending = self.pending.as_mut().ok_or(ParseError::Poisoned)?;
        pending.parser.set_initial_encoding(encoding)
    }

    /// The shared work token while the load is active.
    pub fn cancellation(&self) -> Option<&CancellationToken> {
        self.pending
            .as_ref()
            .map(|pending| pending.scope.cancellation())
    }

    /// Feed another chunk. A fatal error discards the load and releases its slot.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), ParseError> {
        let pending = self.pending.as_mut().ok_or(ParseError::Poisoned)?;
        let result = pending.parser.feed(bytes);
        if result.is_err() {
            self.pending = None;
        }
        result
    }

    /// Finish input and transfer the completed tree and work token together.
    pub fn finish(self) -> Result<EngineDocument, ParseError> {
        let PendingDocument { scope, mut parser } = self.pending.ok_or(ParseError::Poisoned)?;
        let parsed = parser.finish()?;
        Ok(EngineDocument::new(scope, parsed))
    }
}

/// A completed tree whose owner controls the lifetime of its associated work.
#[derive(Debug)]
pub struct EngineDocument {
    scope: DocumentScope,
    parsed: ParsedDocument,
}

impl EngineDocument {
    pub(crate) fn new(scope: DocumentScope, parsed: ParsedDocument) -> Self {
        Self { scope, parsed }
    }

    /// Inspect the completed document and its parse diagnostics.
    pub fn parsed(&self) -> &ParsedDocument {
        &self.parsed
    }

    pub(crate) fn parsed_mut(&mut self) -> &mut ParsedDocument {
        &mut self.parsed
    }

    /// The token to pass through operations on this document.
    ///
    /// Dropping the document or shutting down its engine signals all clones.
    pub fn cancellation(&self) -> &CancellationToken {
        self.scope.cancellation()
    }
}
