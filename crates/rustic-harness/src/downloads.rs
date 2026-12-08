//! Downloads (HAR-08): the list the downloads panel and page show, which
//! file types are dangerous, and the text form the profile keeps.
//!
//! A **dangerous** file is one the operating system runs or installs when
//! opened (programs, installers, scripts, shortcuts, disk images). Such a
//! file is still saved, never opened by the browser, carries the
//! platform's quarantine mark like every download, and the panel and page
//! show it with a warning in the danger colour.

/// The downloads file's header line.
pub const HEADER: &str = "rustic-downloads 1";

/// Most downloads listed (the oldest leave the list, not the disk).
pub const MAX_LISTED: usize = 1000;

/// Extensions (lower case, without the dot) that run or install code.
pub const DANGEROUS: &[&str] = &[
    "exe",
    "msi",
    "msix",
    "msp",
    "com",
    "scr",
    "pif",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "cpl",
    "msc",
    "lnk",
    "url",
    "reg",
    "dll",
    "jar",
    "app",
    "dmg",
    "pkg",
    "mpkg",
    "command",
    "workflow",
    "sh",
    "bash",
    "zsh",
    "run",
    "bin",
    "deb",
    "rpm",
    "apk",
    "appimage",
    "flatpakref",
    "snap",
    "desktop",
    "iso",
    "img",
    "vhd",
    "vhdx",
    "xll",
    "docm",
    "xlsm",
    "pptm",
];

/// How risky a file is to open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Danger {
    /// An ordinary document or media file.
    Safe,
    /// It runs or installs code when opened.
    Dangerous,
}

/// The danger of a file by its name.
pub fn classify(name: &str) -> Danger {
    let lower = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    match lower.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && DANGEROUS.contains(&extension) => {
            Danger::Dangerous
        }
        _ => Danger::Safe,
    }
}

/// How a download ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Saved at this path.
    Saved(String),
    /// Not saved, with why.
    Failed(String),
}

/// One download.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Download {
    /// The file name.
    pub name: String,
    /// Where it came from.
    pub url: String,
    /// How it ended.
    pub outcome: Outcome,
    /// When, in seconds since the Unix epoch.
    pub when: u64,
}

impl Download {
    /// The file's danger.
    pub fn danger(&self) -> Danger {
        classify(&self.name)
    }
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() || c == '\t' { ' ' } else { c })
        .take(4096)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The download list, newest first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Downloads {
    list: Vec<Download>,
}

impl Downloads {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// The downloads, newest first.
    pub fn list(&self) -> &[Download] {
        &self.list
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// A download finished.
    pub fn add(&mut self, name: &str, url: &str, outcome: Outcome, when: u64) {
        let outcome = match outcome {
            Outcome::Saved(path) => Outcome::Saved(clean(&path)),
            Outcome::Failed(why) => Outcome::Failed(clean(&why)),
        };
        self.list.insert(
            0,
            Download {
                name: clean(name),
                url: clean(url),
                outcome,
                when,
            },
        );
        self.list.truncate(MAX_LISTED);
    }

    /// Take one download off the list (the file stays).
    pub fn remove(&mut self, index: usize) -> bool {
        if index < self.list.len() {
            self.list.remove(index);
            true
        } else {
            false
        }
    }

    /// Empty the list (the files stay).
    pub fn clear(&mut self) {
        self.list.clear();
    }

    /// The list as text: one tab-separated line per download, newest
    /// first.
    pub fn to_text(&self) -> String {
        let mut out = String::from(HEADER);
        out.push('\n');
        for d in &self.list {
            let (state, detail) = match &d.outcome {
                Outcome::Saved(path) => ("saved", path.as_str()),
                Outcome::Failed(why) => ("failed", why.as_str()),
            };
            out.push_str(&format!(
                "{}\t{state}\t{}\t{}\t{detail}\n",
                d.when, d.name, d.url
            ));
        }
        out
    }

    /// Reads the list. Loading is total: a damaged line is skipped;
    /// returns how many were.
    pub fn from_text(text: &str) -> (Self, usize) {
        let mut out = Self::new();
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(HEADER) {
            return (out, usize::from(!text.is_empty()));
        }
        let mut skipped = 0;
        for line in lines.filter(|l| !l.is_empty()) {
            let fields: Vec<&str> = line.split('\t').collect();
            let parsed = match fields.as_slice() {
                [when, state, name, url, detail] => when.parse::<u64>().ok().and_then(|when| {
                    let outcome = match *state {
                        "saved" => Outcome::Saved(clean(detail)),
                        "failed" => Outcome::Failed(clean(detail)),
                        _ => return None,
                    };
                    Some(Download {
                        name: clean(name),
                        url: clean(url),
                        outcome,
                        when,
                    })
                }),
                _ => None,
            };
            match parsed {
                Some(d) if out.list.len() < MAX_LISTED => out.list.push(d),
                _ => skipped += 1,
            }
        }
        (out, skipped)
    }
}

/// Lifecycle state of an active or held download (`features.downloads`,
/// pays TD-301).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DownloadState {
    /// Actively receiving chunks into a `.rusticpart` temporary file.
    InProgress {
        /// Bytes received so far.
        received_bytes: u64,
        /// Expected total size from `Content-Length`, if known.
        total_bytes: Option<u64>,
        /// Optional validator (`ETag` or `Last-Modified`) for `If-Range`.
        validator: Option<String>,
        /// Temporary partial path on disk.
        partial_path: String,
    },
    /// Paused by the user; ready to resume via HTTP `Range` request.
    Paused {
        /// Bytes already written to `partial_path`.
        received_bytes: u64,
        /// Expected total size, if known.
        total_bytes: Option<u64>,
        /// Optional validator (`ETag` or `Last-Modified`) for `If-Range`.
        validator: Option<String>,
        /// Temporary partial path on disk.
        partial_path: String,
    },
    /// Dangerous file fully downloaded into a quarantine holding path; awaits
    /// explicit user confirmation (`confirm_keep`) or deletion (`discard`).
    AwaitingDangerConfirmation {
        /// Temporary unconfirmed holding path (never has the final executable name).
        staged_path: String,
        /// Target destination path if the user confirms Keep.
        target_path: String,
        /// Total bytes downloaded.
        bytes: u64,
    },
    /// Saved at its final destination path.
    Completed {
        /// Final path on disk.
        path: String,
        /// Total bytes saved.
        bytes: u64,
    },
    /// Cancelled or discarded by the user.
    Cancelled,
    /// Failed with a diagnostic reason.
    Failed(String),
}

/// HTTP resume headers computed when resuming a [`DownloadState::Paused`] item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadResumeHeaders {
    /// `Range: bytes=<offset>-` header value.
    pub range: String,
    /// Optional `If-Range: <etag-or-date>` header value.
    pub if_range: Option<String>,
}

/// Download directory and prompt settings mirroring `downloads.directory` and
/// `downloads.ask_where` in [`crate::settings`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadFolderConfig {
    /// Configured default download directory.
    pub directory: String,
    /// Whether to prompt with Save As before choosing the destination.
    pub ask_where: bool,
}

impl Default for DownloadFolderConfig {
    fn default() -> Self {
        Self {
            directory: "Downloads".to_owned(),
            ask_where: false,
        }
    }
}

/// A tracked download with full progress, pause/resume, and danger-hold state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveDownload {
    /// Unique download ID within the [`DownloadManager`].
    pub id: u64,
    /// Sanitized file name.
    pub name: String,
    /// Origin URL.
    pub url: String,
    /// Danger classification.
    pub danger: Danger,
    /// Current lifecycle state.
    pub state: DownloadState,
    /// Unix timestamp when started.
    pub started_at: u64,
}

impl ActiveDownload {
    /// Completion fraction in `0.0..=1.0`, or `None` when total size is unknown.
    pub fn progress_fraction(&self) -> Option<f64> {
        match &self.state {
            DownloadState::InProgress {
                received_bytes,
                total_bytes: Some(total),
                ..
            }
            | DownloadState::Paused {
                received_bytes,
                total_bytes: Some(total),
                ..
            } if *total > 0 => Some((*received_bytes as f64 / *total as f64).clamp(0.0, 1.0)),
            DownloadState::Completed { .. } | DownloadState::AwaitingDangerConfirmation { .. } => {
                Some(1.0)
            }
            _ => None,
        }
    }
}

/// Manages active downloads: progress, pause/resume, configured download
/// directory, and holding dangerous files until confirmed (`features.downloads`).
#[derive(Clone, Debug, Default)]
pub struct DownloadManager {
    config: DownloadFolderConfig,
    next_id: u64,
    active: Vec<ActiveDownload>,
    history: Downloads,
}

impl DownloadManager {
    /// Create a download manager with the configured download folder policy.
    pub fn new(config: DownloadFolderConfig) -> Self {
        Self {
            config,
            next_id: 0,
            active: Vec::new(),
            history: Downloads::new(),
        }
    }

    /// Current download folder configuration.
    pub fn config(&self) -> &DownloadFolderConfig {
        &self.config
    }

    /// Update the configured download directory and ask-where prompt setting.
    pub fn set_config(&mut self, config: DownloadFolderConfig) {
        self.config = config;
    }

    /// Active and held downloads.
    pub fn active(&self) -> &[ActiveDownload] {
        &self.active
    }

    /// Persisted download history.
    pub fn history(&self) -> &Downloads {
        &self.history
    }

    /// Sanitize a file name against path traversal and control characters.
    pub fn sanitize_filename(raw: &str) -> String {
        let leaf = raw.rsplit(['/', '\\']).next().unwrap_or("download");
        let cleaned: String = leaf
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
            .take(200)
            .collect();
        let trimmed = cleaned.trim().trim_matches('.');
        if trimmed.is_empty() {
            "download".to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    /// Start tracking a new download in the configured (or user-chosen) folder.
    pub fn start(
        &mut self,
        name: &str,
        url: &str,
        total_bytes: Option<u64>,
        validator: Option<String>,
        override_dir: Option<&str>,
        now: u64,
    ) -> u64 {
        self.next_id = self.next_id.saturating_add(1);
        let id = self.next_id;
        let safe_name = Self::sanitize_filename(name);
        let dir = override_dir
            .filter(|d| !d.is_empty())
            .unwrap_or(&self.config.directory);
        let partial_path = format!("{}/{safe_name}.{id}.rusticpart", dir.trim_end_matches('/'));
        let danger = classify(&safe_name);
        self.active.push(ActiveDownload {
            id,
            name: safe_name,
            url: clean(url),
            danger,
            state: DownloadState::InProgress {
                received_bytes: 0,
                total_bytes,
                validator,
                partial_path,
            },
            started_at: now,
        });
        id
    }

    /// Look up an active download by ID.
    pub fn get(&self, id: u64) -> Option<&ActiveDownload> {
        self.active.iter().find(|d| d.id == id)
    }

    /// Record additional bytes received for an in-progress download.
    pub fn advance_progress(&mut self, id: u64, added_bytes: u64) -> bool {
        let Some(item) = self.active.iter_mut().find(|d| d.id == id) else {
            return false;
        };
        if let DownloadState::InProgress { received_bytes, .. } = &mut item.state {
            *received_bytes = received_bytes.saturating_add(added_bytes);
            true
        } else {
            false
        }
    }

    /// Pause an in-progress download, preserving its partial file and offset.
    pub fn pause(&mut self, id: u64) -> bool {
        let Some(item) = self.active.iter_mut().find(|d| d.id == id) else {
            return false;
        };
        let next = match &item.state {
            DownloadState::InProgress {
                received_bytes,
                total_bytes,
                validator,
                partial_path,
            } => DownloadState::Paused {
                received_bytes: *received_bytes,
                total_bytes: *total_bytes,
                validator: validator.clone(),
                partial_path: partial_path.clone(),
            },
            _ => return false,
        };
        item.state = next;
        true
    }

    /// Resume a paused download and return the HTTP `Range` / `If-Range`
    /// headers needed to continue from `received_bytes`.
    pub fn resume(&mut self, id: u64) -> Option<DownloadResumeHeaders> {
        let item = self.active.iter_mut().find(|d| d.id == id)?;
        let (received_bytes, total_bytes, validator, partial_path) = match &item.state {
            DownloadState::Paused {
                received_bytes,
                total_bytes,
                validator,
                partial_path,
            } => (
                *received_bytes,
                *total_bytes,
                validator.clone(),
                partial_path.clone(),
            ),
            _ => return None,
        };
        let headers = DownloadResumeHeaders {
            range: format!("bytes={received_bytes}-"),
            if_range: validator.clone(),
        };
        item.state = DownloadState::InProgress {
            received_bytes,
            total_bytes,
            validator,
            partial_path,
        };
        Some(headers)
    }

    /// Mark transfer complete. Safe files transition immediately to
    /// [`DownloadState::Completed`]; dangerous files are held in
    /// [`DownloadState::AwaitingDangerConfirmation`] until the user explicitly
    /// calls [`Self::confirm_keep`] or [`Self::discard`].
    pub fn finish_transfer(&mut self, id: u64, now: u64) -> Option<DownloadState> {
        let item = self.active.iter_mut().find(|d| d.id == id)?;
        let (received_bytes, partial_path) = match &item.state {
            DownloadState::InProgress {
                received_bytes,
                partial_path,
                ..
            } => (*received_bytes, partial_path.clone()),
            _ => return None,
        };
        let dir = self.config.directory.trim_end_matches('/');
        let target_path = format!("{dir}/{}", item.name);
        if item.danger == Danger::Dangerous {
            let staged_path = format!("{dir}/Unconfirmed-{id}.rusticquarantine");
            item.state = DownloadState::AwaitingDangerConfirmation {
                staged_path,
                target_path,
                bytes: received_bytes,
            };
        } else {
            let _ = partial_path;
            item.state = DownloadState::Completed {
                path: target_path.clone(),
                bytes: received_bytes,
            };
            self.history
                .add(&item.name, &item.url, Outcome::Saved(target_path), now);
        }
        Some(item.state.clone())
    }

    /// User explicitly confirms keeping a held dangerous download.
    pub fn confirm_keep(&mut self, id: u64, now: u64) -> Option<String> {
        let item = self.active.iter_mut().find(|d| d.id == id)?;
        let (target_path, bytes) = match &item.state {
            DownloadState::AwaitingDangerConfirmation {
                target_path, bytes, ..
            } => (target_path.clone(), *bytes),
            _ => return None,
        };
        item.state = DownloadState::Completed {
            path: target_path.clone(),
            bytes,
        };
        self.history.add(
            &item.name,
            &item.url,
            Outcome::Saved(target_path.clone()),
            now,
        );
        Some(target_path)
    }

    /// User cancels an in-progress/paused download or discards a held dangerous
    /// file.
    pub fn discard(&mut self, id: u64, now: u64) -> bool {
        let Some(item) = self.active.iter_mut().find(|d| d.id == id) else {
            return false;
        };
        match item.state {
            DownloadState::InProgress { .. }
            | DownloadState::Paused { .. }
            | DownloadState::AwaitingDangerConfirmation { .. } => {
                item.state = DownloadState::Cancelled;
                self.history.add(
                    &item.name,
                    &item.url,
                    Outcome::Failed("discarded by user".to_owned()),
                    now,
                );
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_and_scripts_are_dangerous_documents_are_not() {
        for name in [
            "setup.exe",
            "Install.MSI",
            "run.sh",
            "x.tar.appimage",
            "evil.pdf.exe",
            "a.jar. ",
            "Book.xlsm",
        ] {
            assert_eq!(classify(name), Danger::Dangerous, "{name}");
        }
        for name in [
            "report.pdf",
            "photo.jpeg",
            "notes.txt",
            "exe",
            ".bashrc",
            "song.mp3",
            "archive.zip",
        ] {
            assert_eq!(classify(name), Danger::Safe, "{name}");
        }
    }

    #[test]
    fn the_list_is_newest_first_bounded_and_round_trips() {
        let mut list = Downloads::new();
        list.add(
            "a.pdf",
            "https://a.example/a.pdf",
            Outcome::Saved("/tmp/a.pdf".into()),
            1,
        );
        list.add(
            "b.exe",
            "https://b.example/b",
            Outcome::Failed("refused\tnow".into()),
            2,
        );
        assert_eq!(list.list()[0].name, "b.exe");
        assert_eq!(list.list()[0].danger(), Danger::Dangerous);
        let (back, skipped) = Downloads::from_text(&list.to_text());
        assert_eq!(skipped, 0);
        assert_eq!(back, list);
        let damaged = format!("{}junk\n9\tmaybe\tx\ty\tz\n", list.to_text());
        assert_eq!(Downloads::from_text(&damaged).1, 2);
        assert!(list.remove(1));
        assert!(!list.remove(5));
        for i in 0..(MAX_LISTED + 5) {
            list.add(
                "f.txt",
                "https://f.example/",
                Outcome::Saved(format!("/d/{i}")),
                3,
            );
        }
        assert_eq!(list.list().len(), MAX_LISTED);
        list.clear();
        assert!(list.is_empty());
    }
}
