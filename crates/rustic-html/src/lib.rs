//! Original incremental HTML input, tokenization and document construction.
//!
//! The tokenizer supports data, tags, ordered attributes, comments, doctypes and
//! processing instructions and named/numeric references in HTML context.
//! RCDATA/RAWTEXT/script/plaintext modes use caller-selected contexts. The inert
//! document and fragment parsers implement WHATWG tree construction and support
//! opt-in scripting rules. The document parser can suspend before preparing a
//! script.
//!
//! ```
//! use rustic_html::{HtmlTokenizer, Token};
//!
//! let mut tokenizer = HtmlTokenizer::default();
//! let mut tokens = tokenizer.feed(b"<B cl")?;
//! tokens.extend(tokenizer.feed(b"ass='sample'>Hello</B>")?);
//! tokens.extend(tokenizer.finish()?);
//! assert!(matches!(&tokens[0], Token::StartTag(tag) if tag.name() == "b"));
//! assert_eq!(tokens[1], Token::Characters("Hello".to_owned()));
//! assert_eq!(tokens.last(), Some(&Token::Eof));
//! # Ok::<(), rustic_html::HtmlError>(())
//! ```
//!
//! Build a bounded local document with implied HTML/head/body elements:
//!
//! ```
//! use rustic_html::{DocumentMode, HtmlDocumentParser};
//! let mut parser = HtmlDocumentParser::default();
//! parser.feed(b"<!doctype html><title>Rustic &amp; trees</title><p>Hello")?;
//! let result = parser.finish()?;
//! assert_eq!(result.mode(), DocumentMode::NoQuirks);
//! assert!(result.tree_diagnostics().is_empty());
//! assert!(result.document().dump_tree(result.document().root(), 4096)?.contains("Hello"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The pull driver permits tree-builder feedback before later input is processed:
//!
//! ```
//! use rustic_html::{HtmlTokenizer, Token, TokenizerMode};
//! let mut tokenizer = HtmlTokenizer::default();
//! tokenizer.write(b"<title>Rustic &amp; <b></title>")?;
//! assert!(matches!(tokenizer.next_token()?, Some(Token::StartTag(tag)) if tag.name() == "title"));
//! tokenizer.set_text_mode(TokenizerMode::Rcdata)?;
//! tokenizer.end()?;
//! assert_eq!(tokenizer.next_token()?, Some(Token::Characters("Rustic & <b>".to_owned())));
//! assert_eq!(tokenizer.next_token()?, Some(Token::EndTag("title".to_owned())));
//! assert_eq!(tokenizer.next_token()?, Some(Token::Eof));
//! assert_eq!(tokenizer.next_token()?, None);
//! # Ok::<(), rustic_html::HtmlError>(())
//! ```

#![warn(missing_docs)]

mod entities;
mod error;
mod input;
mod local_encoding;
mod parser;
mod preload;
mod token;
mod tokenizer;

pub use error::{Diagnostic, DiagnosticKind, HtmlError};
pub use input::HtmlInput as Utf8Input;
pub use local_encoding::{
    LOCAL_ENCODING_PREFIX_BYTES, locale_fallback_encoding, meta_charset, select_local_encoding,
    sniff_declared_encoding,
};
pub use parser::{
    ContextNamespace, DocumentMode, FragmentContext, HtmlDocumentParser, HtmlFragmentParser,
    ParseError, ParsedDocument, ParsedFragment, ParserLimits, ScriptBoundary, Scripting,
    TreeDiagnostic, TreeDiagnosticKind,
};
pub use preload::{
    MAX_PRELOAD_CANDIDATES, MAX_SPECULATION_RULE_SETS, MAX_SPECULATION_RULES_BYTES, PictureSource,
    PreloadCandidate, PreloadKind, PreloadScanner, ScanStop,
};
pub use rustic_encoding::Encoding;
pub use token::{Attribute, Doctype, ProcessingInstruction, Tag, Token};
pub use tokenizer::{HtmlTokenizer, TokenizerLimits, TokenizerMode};

const FIELD_NORMALIZED_OFFSET: rustic_base::DiagnosticName =
    rustic_base::DiagnosticName::from_static("normalized_offset");
const FIELD_TOKEN_INDEX: rustic_base::DiagnosticName =
    rustic_base::DiagnosticName::from_static("token_index");

impl DiagnosticKind {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this tokenizer recovery.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::UnexpectedNull => DiagnosticName::from_static("html.unexpected-null"),
            Self::DuplicateAttribute => DiagnosticName::from_static("html.duplicate-attribute"),
            Self::EndTagAttributes => DiagnosticName::from_static("html.end-tag-attributes"),
            Self::EndTagSolidus => DiagnosticName::from_static("html.end-tag-solidus"),
            Self::InvalidTagStart => DiagnosticName::from_static("html.invalid-tag-start"),
            Self::MissingEndTagName => DiagnosticName::from_static("html.missing-end-tag-name"),
            Self::UnexpectedEquals => DiagnosticName::from_static("html.unexpected-equals"),
            Self::UnexpectedAttributeCharacter => {
                DiagnosticName::from_static("html.unexpected-attribute-character")
            }
            Self::MissingAttributeWhitespace => {
                DiagnosticName::from_static("html.missing-attribute-whitespace")
            }
            Self::MissingAttributeValue => {
                DiagnosticName::from_static("html.missing-attribute-value")
            }
            Self::UnexpectedSolidus => DiagnosticName::from_static("html.unexpected-solidus"),
            Self::EofBeforeTagName => DiagnosticName::from_static("html.eof-before-tag-name"),
            Self::EofInTag => DiagnosticName::from_static("html.eof-in-tag"),
            Self::IncorrectlyOpenedComment => {
                DiagnosticName::from_static("html.incorrectly-opened-comment")
            }
            Self::AbruptClosingOfEmptyComment => {
                DiagnosticName::from_static("html.abrupt-closing-of-empty-comment")
            }
            Self::NestedComment => DiagnosticName::from_static("html.nested-comment"),
            Self::IncorrectlyClosedComment => {
                DiagnosticName::from_static("html.incorrectly-closed-comment")
            }
            Self::EofInComment => DiagnosticName::from_static("html.eof-in-comment"),
            Self::CdataInHtmlContent => DiagnosticName::from_static("html.cdata-in-html-content"),
            Self::EofInCdata => DiagnosticName::from_static("html.eof-in-cdata"),
            Self::MissingWhitespaceBeforeDoctypeName => {
                DiagnosticName::from_static("html.missing-whitespace-before-doctype-name")
            }
            Self::MissingDoctypeName => DiagnosticName::from_static("html.missing-doctype-name"),
            Self::EofInDoctype => DiagnosticName::from_static("html.eof-in-doctype"),
            Self::InvalidSequenceAfterDoctypeName => {
                DiagnosticName::from_static("html.invalid-sequence-after-doctype-name")
            }
            Self::MissingWhitespaceAfterDoctypePublicKeyword => {
                DiagnosticName::from_static("html.missing-whitespace-after-doctype-public-keyword")
            }
            Self::MissingDoctypePublicIdentifier => {
                DiagnosticName::from_static("html.missing-doctype-public-identifier")
            }
            Self::MissingQuoteBeforeDoctypePublicIdentifier => {
                DiagnosticName::from_static("html.missing-quote-before-doctype-public-identifier")
            }
            Self::AbruptDoctypePublicIdentifier => {
                DiagnosticName::from_static("html.abrupt-doctype-public-identifier")
            }
            Self::MissingWhitespaceBetweenDoctypeIdentifiers => {
                DiagnosticName::from_static("html.missing-whitespace-between-doctype-identifiers")
            }
            Self::MissingQuoteBeforeDoctypeSystemIdentifier => {
                DiagnosticName::from_static("html.missing-quote-before-doctype-system-identifier")
            }
            Self::MissingWhitespaceAfterDoctypeSystemKeyword => {
                DiagnosticName::from_static("html.missing-whitespace-after-doctype-system-keyword")
            }
            Self::MissingDoctypeSystemIdentifier => {
                DiagnosticName::from_static("html.missing-doctype-system-identifier")
            }
            Self::AbruptDoctypeSystemIdentifier => {
                DiagnosticName::from_static("html.abrupt-doctype-system-identifier")
            }
            Self::UnexpectedCharacterAfterDoctypeSystemIdentifier => DiagnosticName::from_static(
                "html.unexpected-character-after-doctype-system-identifier",
            ),
            Self::InvalidFirstInstructionTarget => {
                DiagnosticName::from_static("html.invalid-first-instruction-target")
            }
            Self::InvalidInstructionTarget => {
                DiagnosticName::from_static("html.invalid-instruction-target")
            }
            Self::DisallowedInstructionTarget => {
                DiagnosticName::from_static("html.disallowed-instruction-target")
            }
            Self::EofInProcessingInstruction => {
                DiagnosticName::from_static("html.eof-in-processing-instruction")
            }
            Self::EofInScriptHtmlCommentLikeText => {
                DiagnosticName::from_static("html.eof-in-script-html-comment-like-text")
            }
            Self::MissingSemicolonAfterCharacterReference => {
                DiagnosticName::from_static("html.missing-semicolon-after-character-reference")
            }
            Self::UnknownNamedCharacterReference => {
                DiagnosticName::from_static("html.unknown-named-character-reference")
            }
            Self::AbsenceOfDigitsInNumericReference => {
                DiagnosticName::from_static("html.absence-of-digits-in-numeric-reference")
            }
            Self::NullCharacterReference => {
                DiagnosticName::from_static("html.null-character-reference")
            }
            Self::CharacterReferenceOutsideUnicodeRange => {
                DiagnosticName::from_static("html.character-reference-outside-unicode-range")
            }
            Self::SurrogateCharacterReference => {
                DiagnosticName::from_static("html.surrogate-character-reference")
            }
            Self::NoncharacterCharacterReference => {
                DiagnosticName::from_static("html.noncharacter-character-reference")
            }
            Self::ControlCharacterReference => {
                DiagnosticName::from_static("html.control-character-reference")
            }
        }
    }

    /// Fixed engine summary string for this tokenizer recovery.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::UnexpectedNull => "unexpected NUL character in HTML input",
            Self::DuplicateAttribute => "duplicate attribute on HTML tag",
            Self::EndTagAttributes => "attributes on HTML end tag ignored",
            Self::EndTagSolidus => "self-closing solidus on HTML end tag ignored",
            Self::InvalidTagStart => "invalid first character of HTML tag name",
            Self::MissingEndTagName => "missing HTML end tag name",
            Self::UnexpectedEquals => "unexpected '=' before HTML attribute name",
            Self::UnexpectedAttributeCharacter => "unexpected character in HTML attribute",
            Self::MissingAttributeWhitespace => "missing whitespace between HTML attributes",
            Self::MissingAttributeValue => "missing HTML attribute value",
            Self::UnexpectedSolidus => "unexpected '/' in HTML tag",
            Self::EofBeforeTagName => "end of input before HTML tag name",
            Self::EofInTag => "end of input inside HTML tag",
            Self::IncorrectlyOpenedComment => "incorrectly opened HTML comment",
            Self::AbruptClosingOfEmptyComment => "abrupt closing of empty HTML comment",
            Self::NestedComment => "nested HTML comment",
            Self::IncorrectlyClosedComment => "incorrectly closed HTML comment",
            Self::EofInComment => "end of input inside HTML comment",
            Self::CdataInHtmlContent => "CDATA section in HTML content",
            Self::EofInCdata => "end of input inside CDATA section",
            Self::MissingWhitespaceBeforeDoctypeName => "missing whitespace before DOCTYPE name",
            Self::MissingDoctypeName => "missing DOCTYPE name",
            Self::EofInDoctype => "end of input inside DOCTYPE",
            Self::InvalidSequenceAfterDoctypeName => {
                "invalid character sequence after DOCTYPE name"
            }
            Self::MissingWhitespaceAfterDoctypePublicKeyword => {
                "missing whitespace after DOCTYPE PUBLIC keyword"
            }
            Self::MissingDoctypePublicIdentifier => "missing DOCTYPE public identifier",
            Self::MissingQuoteBeforeDoctypePublicIdentifier => {
                "missing quote before DOCTYPE public identifier"
            }
            Self::AbruptDoctypePublicIdentifier => "abrupt closing of DOCTYPE public identifier",
            Self::MissingWhitespaceBetweenDoctypeIdentifiers => {
                "missing whitespace between DOCTYPE public and system identifiers"
            }
            Self::MissingQuoteBeforeDoctypeSystemIdentifier => {
                "missing quote before DOCTYPE system identifier"
            }
            Self::MissingWhitespaceAfterDoctypeSystemKeyword => {
                "missing whitespace after DOCTYPE SYSTEM keyword"
            }
            Self::MissingDoctypeSystemIdentifier => "missing DOCTYPE system identifier",
            Self::AbruptDoctypeSystemIdentifier => "abrupt closing of DOCTYPE system identifier",
            Self::UnexpectedCharacterAfterDoctypeSystemIdentifier => {
                "unexpected character after DOCTYPE system identifier"
            }
            Self::InvalidFirstInstructionTarget => "invalid first character of PI target",
            Self::InvalidInstructionTarget => "invalid character in PI target",
            Self::DisallowedInstructionTarget => "disallowed XML processing instruction target",
            Self::EofInProcessingInstruction => "end of input inside processing instruction",
            Self::EofInScriptHtmlCommentLikeText => "end of input inside script HTML comment",
            Self::MissingSemicolonAfterCharacterReference => {
                "missing semicolon after HTML character reference"
            }
            Self::UnknownNamedCharacterReference => "unknown named HTML character reference",
            Self::AbsenceOfDigitsInNumericReference => {
                "absence of digits in numeric HTML character reference"
            }
            Self::NullCharacterReference => "NUL HTML character reference",
            Self::CharacterReferenceOutsideUnicodeRange => {
                "HTML character reference outside Unicode range"
            }
            Self::SurrogateCharacterReference => "surrogate HTML character reference",
            Self::NoncharacterCharacterReference => "noncharacter HTML character reference",
            Self::ControlCharacterReference => "control HTML character reference",
        }
    }
}

impl Diagnostic {
    /// Convert this tokenizer recovery into a structured [`rustic_base::Diagnostic`].
    pub fn to_base_diagnostic(
        self,
        revision: Option<rustic_base::SourceRevision>,
    ) -> rustic_base::Diagnostic {
        let mut diag = rustic_base::Diagnostic::new(
            rustic_base::Severity::Warning,
            self.kind.diagnostic_name(),
            self.kind.summary(),
        )
        .with_field(
            FIELD_NORMALIZED_OFFSET,
            rustic_base::DiagnosticValue::public(self.normalized_offset.to_string()),
        );
        if let Some(rev) = revision {
            if let Ok(span) =
                rustic_base::SourceSpan::new(self.normalized_offset, self.normalized_offset)
            {
                diag = diag.at(rustic_base::SourceLocation::new(rev, span));
            }
        }
        diag
    }
}

impl TreeDiagnosticKind {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this tree-builder recovery.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::MissingDoctype => DiagnosticName::from_static("html.tree.missing-doctype"),
            Self::NonconformingDoctype => {
                DiagnosticName::from_static("html.tree.nonconforming-doctype")
            }
            Self::UnexpectedToken => DiagnosticName::from_static("html.tree.unexpected-token"),
            Self::UnacknowledgedSelfClosing => {
                DiagnosticName::from_static("html.tree.unacknowledged-self-closing")
            }
            Self::UnexpectedNull => DiagnosticName::from_static("html.tree.unexpected-null"),
            Self::EofInText => DiagnosticName::from_static("html.tree.eof-in-text"),
            Self::UnclosedElements => DiagnosticName::from_static("html.tree.unclosed-elements"),
            Self::NestingTooDeep => DiagnosticName::from_static("html.tree.nesting-too-deep"),
            Self::Truncated => DiagnosticName::from_static("html.tree.truncated"),
        }
    }

    /// Fixed engine summary string for this tree-builder recovery.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::MissingDoctype => "missing DOCTYPE before HTML content",
            Self::NonconformingDoctype => "nonconforming HTML DOCTYPE",
            Self::UnexpectedToken => "unexpected token during HTML tree construction",
            Self::UnacknowledgedSelfClosing => "unacknowledged self-closing flag on HTML element",
            Self::UnexpectedNull => "unexpected NUL character ignored in HTML body",
            Self::EofInText => "end of input inside HTML text-only element",
            Self::UnclosedElements => "unclosed HTML elements at closing tag or EOF",
            Self::NestingTooDeep => "HTML element nesting exceeded depth limit",
            Self::Truncated => "HTML document truncated at node or payload budget",
        }
    }
}

impl TreeDiagnostic {
    /// Convert this tree-builder recovery into a structured [`rustic_base::Diagnostic`].
    pub fn to_base_diagnostic(
        self,
        revision: Option<rustic_base::SourceRevision>,
    ) -> rustic_base::Diagnostic {
        let severity = match self.kind {
            TreeDiagnosticKind::Truncated => rustic_base::Severity::Error,
            _ => rustic_base::Severity::Warning,
        };
        let mut diag = rustic_base::Diagnostic::new(
            severity,
            self.kind.diagnostic_name(),
            self.kind.summary(),
        )
        .with_field(
            FIELD_TOKEN_INDEX,
            rustic_base::DiagnosticValue::public(self.token_index.to_string()),
        );
        if let Some(rev) = revision {
            if let Ok(span) = rustic_base::SourceSpan::new(0, 0) {
                diag = diag.at(rustic_base::SourceLocation::new(rev, span));
            }
        }
        diag
    }
}

impl HtmlError {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this tokenizer error.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::InputLimit => DiagnosticName::from_static("html.parse.input-limit"),
            Self::TokenLimit => DiagnosticName::from_static("html.parse.token-limit"),
            Self::TokenBytesLimit => DiagnosticName::from_static("html.parse.token-bytes-limit"),
            Self::AttributeLimit => DiagnosticName::from_static("html.parse.attribute-limit"),
            Self::InvalidLimits => DiagnosticName::from_static("html.parse.invalid-limits"),
            Self::Cancelled => DiagnosticName::from_static("html.parse.cancelled"),
            Self::AlreadyFinished => DiagnosticName::from_static("html.parse.already-finished"),
            Self::Poisoned => DiagnosticName::from_static("html.parse.poisoned"),
            Self::InvalidModeChange => {
                DiagnosticName::from_static("html.parse.invalid-mode-change")
            }
        }
    }

    /// Fixed engine summary string for this tokenizer error.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::InputLimit => "HTML input byte limit exceeded",
            Self::TokenLimit => "HTML token count limit exceeded",
            Self::TokenBytesLimit => "HTML token data limit exceeded",
            Self::AttributeLimit => "HTML attribute count limit exceeded",
            Self::InvalidLimits => "invalid HTML tokenizer limits",
            Self::Cancelled => "HTML processing cancelled",
            Self::AlreadyFinished => "HTML input is already closed",
            Self::Poisoned => "HTML stream previously failed",
            Self::InvalidModeChange => "HTML mode change requires a start-tag boundary",
        }
    }
}

impl ParseError {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this fatal parse error.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::Tokenizer(error) => error.diagnostic_name(),
            Self::Document(_) => DiagnosticName::from_static("html.parse.document-error"),
            Self::InputClosed => DiagnosticName::from_static("html.parse.input-closed"),
            Self::EncodingLocked => DiagnosticName::from_static("html.parse.encoding-locked"),
            Self::AlreadyFinished => DiagnosticName::from_static("html.parse.already-finished"),
            Self::Poisoned => DiagnosticName::from_static("html.parse.poisoned"),
        }
    }

    /// Fixed engine summary string for this fatal parse error.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Tokenizer(error) => error.summary(),
            Self::Document(_) => "HTML document operation or budget failed",
            Self::InputClosed => "HTML document parser input is closed",
            Self::EncodingLocked => "HTML document parser encoding is locked",
            Self::AlreadyFinished => "HTML document parser already finished",
            Self::Poisoned => "HTML document parser previously failed",
        }
    }

    /// Convert this fatal HTML parse error into a [`rustic_base::Diagnostic`].
    pub fn to_base_diagnostic(
        self,
        revision: Option<rustic_base::SourceRevision>,
    ) -> rustic_base::Diagnostic {
        let mut diag = rustic_base::Diagnostic::new(
            rustic_base::Severity::Error,
            self.diagnostic_name(),
            self.summary(),
        );
        if let Some(rev) = revision {
            if let Ok(span) = rustic_base::SourceSpan::new(0, 0) {
                diag = diag.at(rustic_base::SourceLocation::new(rev, span));
            }
        }
        diag
    }
}

impl ParsedDocument {
    /// Route retained tokenizer and tree diagnostics into a bounded
    /// [`rustic_base::DiagnosticLog`].
    ///
    /// Performs no allocations when the document has no diagnostics. Returns
    /// the number of entries that could not fit in `log` plus any diagnostics
    /// already dropped during parsing.
    pub fn collect_diagnostics(
        &self,
        revision: Option<rustic_base::SourceRevision>,
        log: &mut rustic_base::DiagnosticLog,
    ) -> usize {
        if self.tokenizer_diagnostics().is_empty() && self.tree_diagnostics().is_empty() {
            return self.dropped_diagnostics();
        }
        let mut dropped = self.dropped_diagnostics();
        for diagnostic in self.tokenizer_diagnostics() {
            if log.push(diagnostic.to_base_diagnostic(revision)).is_err() {
                dropped = dropped.saturating_add(1);
            }
        }
        for diagnostic in self.tree_diagnostics() {
            if log.push(diagnostic.to_base_diagnostic(revision)).is_err() {
                dropped = dropped.saturating_add(1);
            }
        }
        dropped
    }
}

impl ParsedFragment {
    /// Route retained tokenizer and tree diagnostics for a parsed fragment into
    /// a bounded [`rustic_base::DiagnosticLog`].
    pub fn collect_diagnostics(
        &self,
        revision: Option<rustic_base::SourceRevision>,
        log: &mut rustic_base::DiagnosticLog,
    ) -> usize {
        if self.tokenizer_diagnostics().is_empty() && self.tree_diagnostics().is_empty() {
            return self.dropped_diagnostics();
        }
        let mut dropped = self.dropped_diagnostics();
        for diagnostic in self.tokenizer_diagnostics() {
            if log.push(diagnostic.to_base_diagnostic(revision)).is_err() {
                dropped = dropped.saturating_add(1);
            }
        }
        for diagnostic in self.tree_diagnostics() {
            if log.push(diagnostic.to_base_diagnostic(revision)).is_err() {
                dropped = dropped.saturating_add(1);
            }
        }
        dropped
    }
}

#[cfg(test)]
mod base_diagnostic_tests {
    use super::*;
    use rustic_base::{DiagnosticLog, RedactionPolicy, Severity, SourceId, SourceRevision};

    #[test]
    fn clean_html_emits_no_base_diagnostics() {
        let mut parser = HtmlDocumentParser::default();
        parser
            .feed(b"<!doctype html><title>Clean</title><p>Hello</p>")
            .unwrap();
        let parsed = parser.finish().unwrap();
        let mut log = DiagnosticLog::new(32, 4096);
        assert_eq!(parsed.collect_diagnostics(None, &mut log), 0);
        assert!(log.is_empty());
    }

    #[test]
    fn html_tokenizer_and_tree_recoveries_route_to_base_diagnostics() {
        let source = SourceId::allocate().unwrap();
        let revision = SourceRevision::initial(source);
        let mut parser = HtmlDocumentParser::default();
        // Missing doctype (tree warning) + duplicate attribute (tokenizer warning).
        parser.feed(b"<p id='a' id='b'>Hi").unwrap();
        let parsed = parser.finish().unwrap();

        let mut log = DiagnosticLog::new(32, 8192);
        assert_eq!(parsed.collect_diagnostics(Some(revision), &mut log), 0);
        assert!(
            log.entries()
                .iter()
                .any(|d| d.code().as_str() == "html.duplicate-attribute"
                    && d.severity() == Severity::Warning)
        );
        assert!(
            log.entries()
                .iter()
                .any(|d| d.code().as_str() == "html.tree.missing-doctype"
                    && d.severity() == Severity::Warning)
        );
        let rendered = log.render(RedactionPolicy::Redact, 4096).unwrap();
        assert!(rendered.contains("warning[html.duplicate-attribute]"));
        assert!(rendered.contains("normalized_offset="));
        assert!(rendered.contains("warning[html.tree.missing-doctype]"));
        assert!(rendered.contains("token_index="));
    }

    #[test]
    fn fatal_html_parse_error_maps_to_error_diagnostic_and_respects_log_budget() {
        let diag = ParseError::Tokenizer(HtmlError::Cancelled).to_base_diagnostic(None);
        assert_eq!(diag.severity(), Severity::Error);
        assert_eq!(diag.code().as_str(), "html.parse.cancelled");

        let mut parser = HtmlDocumentParser::default();
        parser.feed(b"<p id='a' id='b'>Hi").unwrap();
        let parsed = parser.finish().unwrap();
        let mut zero_log = DiagnosticLog::new(0, 0);
        let dropped = parsed.collect_diagnostics(None, &mut zero_log);
        assert!(dropped >= 2);
        assert!(zero_log.is_empty());
    }
}
