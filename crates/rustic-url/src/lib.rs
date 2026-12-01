//! Original URL parsing and origin records for Rustic.
//!
//! Supports special network schemes with ASCII and Unicode (UTS #46 IDNA)
//! domains, IPv4/IPv6, `file:` URLs with Windows drive-letter rules, generic
//! hierarchical URLs and opaque paths. [`UrlParser::parse_with_diagnostics`]
//! also reports standard validation errors with byte offsets. Component setters
//! use [`UrlParser::with_component`]. Blob URL registries remain future work.
//! Parsing does not touch the file system,
//! load resources, authorize navigation, or assign a document's inherited origin.
//!
//! ```
//! use rustic_url::Url;
//! let base = Url::parse("https://example.test/docs/index.html", None)?;
//! let target = Url::parse("../assets/logo.svg", Some(&base))?;
//! assert_eq!(target.serialize(), "https://example.test/assets/logo.svg");
//! assert_eq!(target.origin(), base.origin());
//! # Ok::<(), rustic_url::ParseError>(())
//! ```

#![warn(missing_docs)]

mod diagnostics;
mod encoding;
mod error;
mod form;
mod host;
pub mod idna;
mod ipv4;
mod ipv6;
mod origin;
mod parser;
mod record;

pub use diagnostics::{Diagnostic, MAX_DIAGNOSTICS, ParseReport, ValidationError};
pub use error::ParseError;
pub use form::{parse_form, serialize_form};
pub use host::Host;
pub use origin::Origin;
pub use parser::{UrlComponent, UrlLimits, UrlParser};
pub use record::{Url, UrlPath};

const FIELD_BYTE_OFFSET: rustic_base::DiagnosticName =
    rustic_base::DiagnosticName::from_static("byte_offset");

impl ValidationError {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this validation error.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::InvalidUrlUnit => DiagnosticName::from_static("url.invalid-url-unit"),
            Self::SpecialSchemeMissingFollowingSolidus => {
                DiagnosticName::from_static("url.special-scheme-missing-following-solidus")
            }
            Self::MissingSchemeNonRelativeUrl => {
                DiagnosticName::from_static("url.missing-scheme-non-relative-url")
            }
            Self::InvalidReverseSolidus => {
                DiagnosticName::from_static("url.invalid-reverse-solidus")
            }
            Self::InvalidCredentials => DiagnosticName::from_static("url.invalid-credentials"),
            Self::HostMissing => DiagnosticName::from_static("url.host-missing"),
            Self::PortOutOfRange => DiagnosticName::from_static("url.port-out-of-range"),
            Self::PortInvalid => DiagnosticName::from_static("url.port-invalid"),
            Self::FileInvalidWindowsDriveLetter => {
                DiagnosticName::from_static("url.file-invalid-windows-drive-letter")
            }
            Self::FileInvalidWindowsDriveLetterHost => {
                DiagnosticName::from_static("url.file-invalid-windows-drive-letter-host")
            }
            Self::HostInvalidCodePoint => {
                DiagnosticName::from_static("url.host-invalid-code-point")
            }
            Self::DomainInvalidCodePoint => {
                DiagnosticName::from_static("url.domain-invalid-code-point")
            }
            Self::DomainToAscii => DiagnosticName::from_static("url.domain-to-ascii"),
            Self::Ipv4EmptyPart => DiagnosticName::from_static("url.ipv4-empty-part"),
            Self::Ipv4TooManyParts => DiagnosticName::from_static("url.ipv4-too-many-parts"),
            Self::Ipv4NonNumericPart => DiagnosticName::from_static("url.ipv4-non-numeric-part"),
            Self::Ipv4NonDecimalPart => DiagnosticName::from_static("url.ipv4-non-decimal-part"),
            Self::Ipv4OutOfRangePart => DiagnosticName::from_static("url.ipv4-out-of-range-part"),
            Self::Ipv6Unclosed => DiagnosticName::from_static("url.ipv6-unclosed"),
            Self::Ipv6InvalidCompression => {
                DiagnosticName::from_static("url.ipv6-invalid-compression")
            }
            Self::Ipv6TooManyPieces => DiagnosticName::from_static("url.ipv6-too-many-pieces"),
            Self::Ipv6MultipleCompression => {
                DiagnosticName::from_static("url.ipv6-multiple-compression")
            }
            Self::Ipv6InvalidCodePoint => {
                DiagnosticName::from_static("url.ipv6-invalid-code-point")
            }
            Self::Ipv6TooFewPieces => DiagnosticName::from_static("url.ipv6-too-few-pieces"),
            Self::Ipv4InIpv6TooManyPieces => {
                DiagnosticName::from_static("url.ipv4-in-ipv6-too-many-pieces")
            }
            Self::Ipv4InIpv6InvalidCodePoint => {
                DiagnosticName::from_static("url.ipv4-in-ipv6-invalid-code-point")
            }
            Self::Ipv4InIpv6OutOfRangePart => {
                DiagnosticName::from_static("url.ipv4-in-ipv6-out-of-range-part")
            }
            Self::Ipv4InIpv6TooFewParts => {
                DiagnosticName::from_static("url.ipv4-in-ipv6-too-few-parts")
            }
        }
    }
}

impl Diagnostic {
    /// Convert this URL validation error into a structured [`rustic_base::Diagnostic`].
    ///
    /// Never echoes URL content. When `revision` is supplied, attaches a point
    /// [`rustic_base::SourceLocation`] at [`Self::offset`].
    pub fn to_base_diagnostic(
        self,
        revision: Option<rustic_base::SourceRevision>,
        severity: rustic_base::Severity,
    ) -> rustic_base::Diagnostic {
        let mut diag = rustic_base::Diagnostic::new(
            severity,
            self.kind().diagnostic_name(),
            self.kind().name(),
        )
        .with_field(
            FIELD_BYTE_OFFSET,
            rustic_base::DiagnosticValue::public(self.offset().to_string()),
        );
        if let Some(rev) = revision {
            if let Ok(span) = rustic_base::SourceSpan::new(self.offset(), self.offset()) {
                diag = diag.at(rustic_base::SourceLocation::new(rev, span));
            }
        }
        diag
    }
}

impl ParseError {
    /// Stable lower-case [`rustic_base::DiagnosticName`] for this parse failure.
    pub const fn diagnostic_name(self) -> rustic_base::DiagnosticName {
        use rustic_base::DiagnosticName;
        match self {
            Self::MissingScheme => DiagnosticName::from_static("url.parse.missing-scheme"),
            Self::OpaqueBase => DiagnosticName::from_static("url.parse.opaque-base"),
            Self::InvalidHost => DiagnosticName::from_static("url.parse.invalid-host"),
            Self::InvalidIpv4 => DiagnosticName::from_static("url.parse.invalid-ipv4"),
            Self::InvalidIpv6 => DiagnosticName::from_static("url.parse.invalid-ipv6"),
            Self::InvalidPort => DiagnosticName::from_static("url.parse.invalid-port"),
            Self::LimitExceeded => DiagnosticName::from_static("url.parse.limit-exceeded"),
            Self::Cancelled => DiagnosticName::from_static("url.parse.cancelled"),
        }
    }

    /// Fixed engine summary string for this parse failure.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::MissingScheme => "URL requires an absolute scheme or a usable base",
            Self::OpaqueBase => "opaque URL bases only accept fragment references",
            Self::InvalidHost => "invalid URL host",
            Self::InvalidIpv4 => "invalid URL IPv4 address",
            Self::InvalidIpv6 => "invalid URL IPv6 address",
            Self::InvalidPort => "invalid URL port",
            Self::LimitExceeded => "URL resource limit exceeded",
            Self::Cancelled => "URL parsing cancelled",
        }
    }

    /// Convert this fatal URL parse error into a [`rustic_base::Diagnostic`].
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

impl ParseReport {
    /// Route all retained validation diagnostics (and any fatal [`ParseError`])
    /// into a bounded [`rustic_base::DiagnosticLog`].
    ///
    /// Performs no allocations when the parse succeeded with no diagnostics.
    /// Returns the number of entries that could not fit in `log`.
    pub fn collect_diagnostics(
        &self,
        revision: Option<rustic_base::SourceRevision>,
        log: &mut rustic_base::DiagnosticLog,
    ) -> usize {
        if self.diagnostics().is_empty() && self.result().is_ok() {
            return 0;
        }
        let mut dropped = 0usize;
        for diagnostic in self.diagnostics() {
            let entry = diagnostic.to_base_diagnostic(revision, rustic_base::Severity::Warning);
            if log.push(entry).is_err() {
                dropped = dropped.saturating_add(1);
            }
        }
        if let Err(error) = self.result() {
            if log.push(error.to_base_diagnostic(revision)).is_err() {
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
    fn valid_url_emits_no_base_diagnostics() {
        let report = UrlParser::default().parse_with_diagnostics("https://example.test/ok", None);
        assert!(report.result().is_ok());
        let mut log = DiagnosticLog::new(16, 4096);
        assert_eq!(report.collect_diagnostics(None, &mut log), 0);
        assert!(log.is_empty());
    }

    #[test]
    fn recoverable_url_validation_error_routes_to_base_diagnostic_with_span() {
        let source = SourceId::allocate().unwrap();
        let revision = SourceRevision::initial(source);
        let report =
            UrlParser::default().parse_with_diagnostics("https://example.test\\path", None);
        assert!(report.result().is_ok());

        let mut log = DiagnosticLog::new(16, 4096);
        assert_eq!(report.collect_diagnostics(Some(revision), &mut log), 0);
        assert_eq!(log.len(), 1);
        let entry = &log.entries()[0];
        assert_eq!(entry.severity(), Severity::Warning);
        assert_eq!(entry.code().as_str(), "url.invalid-reverse-solidus");
        let loc = entry.location().expect("location attached");
        assert_eq!(loc.revision(), revision);
        assert_eq!(loc.span().range(), 20..20);
        let rendered = entry.render(RedactionPolicy::Redact, 512).unwrap();
        assert!(rendered.contains("warning[url.invalid-reverse-solidus]"));
        assert!(rendered.contains("byte_offset=\"20\""));
    }

    #[test]
    fn fatal_url_parse_error_emits_error_severity_and_respects_log_budget() {
        let report =
            UrlParser::default().parse_with_diagnostics("https://example.test:99999/", None);
        assert_eq!(report.result(), Err(ParseError::InvalidPort));

        let mut log = DiagnosticLog::new(16, 4096);
        assert_eq!(report.collect_diagnostics(None, &mut log), 0);
        assert_eq!(log.max_severity(), Some(Severity::Error));
        assert!(
            log.entries()
                .iter()
                .any(|d| d.code().as_str() == "url.parse.invalid-port"
                    && d.severity() == Severity::Error)
        );

        // Zero-entry log drops all diagnostics without panicking.
        let mut tiny = DiagnosticLog::new(0, 0);
        let dropped = report.collect_diagnostics(None, &mut tiny);
        assert!(dropped >= 1);
        assert!(tiny.is_empty());
    }
}
