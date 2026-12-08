//! User-reviewable crash report capture, PII redaction, persistence and
//! opt-in submission store (`stability.crash_reports`).
//!
//! Crash reports are stored locally in [`CrashReportStatus::PendingReview`]
//! and NEVER transmitted automatically; the user inspects the redacted report
//! in `rustic://crashes` and explicitly chooses to send, dismiss, or delete it.

use std::fmt::Write as _;

/// Maximum crash reports kept on disk.
pub const MAX_CRASH_REPORTS: usize = 64;
/// Maximum stack frames stored per crash report.
pub const MAX_CRASH_FRAMES: usize = 32;

/// Which isolated Rustic process crashed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashProcessKind {
    /// Main browser/broker process.
    Browser,
    /// Sandboxed renderer process.
    Renderer,
    /// Sandboxed network process.
    Network,
    /// Sandboxed GPU process.
    Gpu,
    /// Isolated extension process.
    Extension,
}

impl CrashProcessKind {
    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Renderer => "renderer",
            Self::Network => "network",
            Self::Gpu => "gpu",
            Self::Extension => "extension",
        }
    }

    /// Parse a canonical process kind string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "browser" => Some(Self::Browser),
            "renderer" => Some(Self::Renderer),
            "network" => Some(Self::Network),
            "gpu" => Some(Self::Gpu),
            "extension" => Some(Self::Extension),
            _ => None,
        }
    }
}

/// Review and submission lifecycle of a single crash report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashReportStatus {
    /// Stored locally, awaiting user review.
    PendingReview,
    /// Explicitly submitted by the user.
    Sent,
    /// Dismissed locally without sending.
    Dismissed,
}

impl CrashReportStatus {
    /// Canonical lowercase status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingReview => "pending",
            Self::Sent => "sent",
            Self::Dismissed => "dismissed",
        }
    }

    /// Parse a canonical status string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "pending" => Some(Self::PendingReview),
            "sent" => Some(Self::Sent),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// A sanitized, user-reviewable crash report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashReport {
    /// Local report identifier (for example, `"crash-1"`).
    pub id: String,
    /// Crash capture time (Unix seconds).
    pub timestamp_unix: u64,
    /// Rustic build version.
    pub version: String,
    /// Target OS/architecture label.
    pub platform: String,
    /// Which process crashed.
    pub process: CrashProcessKind,
    /// Signal name or panic summary (for example, `"SIGSEGV"`, `"panic: index out of bounds"`).
    pub summary: String,
    /// Optional active URL stripped of userinfo, query parameters and fragment.
    pub redacted_url: Option<String>,
    /// Sanitized backtrace frames with local user home directories scrubbed.
    pub frames: Vec<String>,
    /// Current user review state.
    pub status: CrashReportStatus,
    /// Remote incident identifier returned after explicit submission.
    pub submission_id: Option<String>,
}

/// Strip credentials, query strings and fragments from a URL before placing it
/// in a crash report.
#[must_use]
pub fn redact_crash_url(url: &str) -> String {
    let trimmed = url.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return "<redacted>".to_owned();
    };
    let scheme = &trimmed[..scheme_end];
    if !matches!(scheme, "http" | "https" | "rustic" | "about") {
        return format!("{scheme}://<redacted>");
    }
    let after_scheme = &trimmed[scheme_end + 3..];
    // Drop query and fragment first.
    let no_qf = after_scheme.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match no_qf.find('/') {
        Some(slash) => (&no_qf[..slash], &no_qf[slash..]),
        None => (no_qf, ""),
    };
    let host_only = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    format!("{scheme}://{host_only}{path}")
}

/// Scrub local usernames and home-directory paths from backtrace lines.
#[must_use]
pub fn sanitize_backtrace(frames: &[&str]) -> Vec<String> {
    frames
        .iter()
        .take(MAX_CRASH_FRAMES)
        .map(|frame| scrub_home_paths(frame))
        .collect()
}

fn scrub_home_paths(input: &str) -> String {
    let mut s = input.replace(['\r', '\n'], " ");
    for prefix in ["/home/", "/Users/", "C:\\Users\\"] {
        while let Some(pos) = s.find(prefix) {
            let after = pos + prefix.len();
            let rest = &s[after..];
            let sep = if prefix.contains('\\') { '\\' } else { '/' };
            let end = rest.find(sep).map(|i| after + i).unwrap_or(s.len());
            if &s[after..end] == "<user>" {
                break;
            }
            s.replace_range(after..end, "<user>");
        }
    }
    if s.len() > 256 {
        s.truncate(256);
    }
    s
}

/// Bounded local store of crash reports awaiting user review.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CrashReportStore {
    reports: Vec<CrashReport>,
    next_seq: u64,
}

/// Input fields supplied when capturing a new crash report.
#[derive(Clone, Copy, Debug)]
pub struct NewCrashReport<'a> {
    /// Crash capture time (Unix seconds).
    pub timestamp_unix: u64,
    /// Rustic build version.
    pub version: &'a str,
    /// Target OS/architecture label.
    pub platform: &'a str,
    /// Which isolated process crashed.
    pub process: CrashProcessKind,
    /// Signal or panic summary (scrubbed before storage).
    pub summary: &'a str,
    /// Optional active URL (redacted before storage).
    pub raw_url: Option<&'a str>,
    /// Raw backtrace frames (scrubbed before storage).
    pub raw_frames: &'a [&'a str],
}

impl CrashReportStore {
    /// Create an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a newly captured crash in [`CrashReportStatus::PendingReview`].
    pub fn record(&mut self, input: NewCrashReport<'_>) -> String {
        self.next_seq += 1;
        let id = format!("crash-{}", self.next_seq);
        if self.reports.len() >= MAX_CRASH_REPORTS {
            self.reports.remove(0);
        }
        self.reports.push(CrashReport {
            id: id.clone(),
            timestamp_unix: input.timestamp_unix,
            version: input.version.trim().to_owned(),
            platform: input.platform.trim().to_owned(),
            process: input.process,
            summary: scrub_home_paths(input.summary),
            redacted_url: input.raw_url.map(redact_crash_url),
            frames: sanitize_backtrace(input.raw_frames),
            status: CrashReportStatus::PendingReview,
            submission_id: None,
        });
        id
    }

    /// All retained reports (oldest to newest).
    #[must_use]
    pub fn all(&self) -> &[CrashReport] {
        &self.reports
    }

    /// Reports still waiting for user review.
    #[must_use]
    pub fn pending(&self) -> Vec<&CrashReport> {
        self.reports
            .iter()
            .filter(|r| r.status == CrashReportStatus::PendingReview)
            .collect()
    }

    /// Look up a report by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&CrashReport> {
        self.reports.iter().find(|r| r.id == id)
    }

    /// Format a reviewable plain-text submission payload for `id`.
    /// Returns `None` if `id` does not exist or has been dismissed.
    #[must_use]
    pub fn build_upload_payload(&self, id: &str) -> Option<String> {
        let r = self.get(id)?;
        if r.status == CrashReportStatus::Dismissed {
            return None;
        }
        let mut out = String::new();
        let _ = writeln!(out, "id={}", r.id);
        let _ = writeln!(out, "timestamp_unix={}", r.timestamp_unix);
        let _ = writeln!(out, "version={}", r.version);
        let _ = writeln!(out, "platform={}", r.platform);
        let _ = writeln!(out, "process={}", r.process.as_str());
        let _ = writeln!(out, "summary={}", r.summary);
        if let Some(url) = &r.redacted_url {
            let _ = writeln!(out, "url={url}");
        }
        for (i, frame) in r.frames.iter().enumerate() {
            let _ = writeln!(out, "frame.{i}={frame}");
        }
        Some(out)
    }

    /// Mark report `id` as explicitly sent by the user with `submission_id`.
    pub fn mark_sent(&mut self, id: &str, submission_id: &str) -> bool {
        if let Some(r) = self.reports.iter_mut().find(|r| r.id == id) {
            r.status = CrashReportStatus::Sent;
            r.submission_id = Some(submission_id.trim().to_owned());
            return true;
        }
        false
    }

    /// Mark report `id` as dismissed (kept locally as dismissed, never sent).
    pub fn dismiss(&mut self, id: &str) -> bool {
        if let Some(r) = self.reports.iter_mut().find(|r| r.id == id) {
            r.status = CrashReportStatus::Dismissed;
            return true;
        }
        false
    }

    /// Permanently delete report `id`.
    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.reports.len();
        self.reports.retain(|r| r.id != id);
        self.reports.len() < before
    }

    /// Serialize the store to a line-oriented text representation.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = format!("rustic-crashes-v1\nnext_seq={}\n", self.next_seq);
        for r in &self.reports {
            let _ = writeln!(
                out,
                "report\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                r.id,
                r.timestamp_unix,
                r.version.replace('\t', " "),
                r.platform.replace('\t', " "),
                r.process.as_str(),
                r.status.as_str(),
                r.redacted_url.as_deref().unwrap_or(""),
                r.submission_id.as_deref().unwrap_or(""),
                r.summary.replace('\t', " "),
            );
            for frame in &r.frames {
                let _ = writeln!(out, "frame\t{}\t{}", r.id, frame.replace('\t', " "));
            }
        }
        out
    }

    /// Deserialize from [`Self::to_text`], skipping damaged lines safely.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut store = Self::new();
        for line in text.lines() {
            if let Some(seq) = line.strip_prefix("next_seq=") {
                if let Ok(n) = seq.trim().parse::<u64>() {
                    store.next_seq = n;
                }
            } else if let Some(rest) = line.strip_prefix("report\t") {
                let parts: Vec<&str> = rest.split('\t').collect();
                if parts.len() >= 9 && store.reports.len() < MAX_CRASH_REPORTS {
                    let Ok(ts) = parts[1].parse::<u64>() else {
                        continue;
                    };
                    let Some(process) = CrashProcessKind::parse(parts[4]) else {
                        continue;
                    };
                    let Some(status) = CrashReportStatus::parse(parts[5]) else {
                        continue;
                    };
                    store.reports.push(CrashReport {
                        id: parts[0].to_owned(),
                        timestamp_unix: ts,
                        version: parts[2].to_owned(),
                        platform: parts[3].to_owned(),
                        process,
                        status,
                        redacted_url: (!parts[6].is_empty()).then(|| parts[6].to_owned()),
                        submission_id: (!parts[7].is_empty()).then(|| parts[7].to_owned()),
                        summary: parts[8].to_owned(),
                        frames: Vec::new(),
                    });
                }
            } else if let Some(rest) = line.strip_prefix("frame\t") {
                if let Some((id, frame)) = rest.split_once('\t') {
                    if let Some(report) = store.reports.iter_mut().find(|r| r.id == id) {
                        if report.frames.len() < MAX_CRASH_FRAMES {
                            report.frames.push(frame.to_owned());
                        }
                    }
                }
            }
        }
        store
    }
}
