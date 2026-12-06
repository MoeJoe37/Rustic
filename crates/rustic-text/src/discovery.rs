//! Explicit host-granted, bounded local font discovery. No implicit I/O.
use crate::fallback::FontPlatform;
use crate::{Face, FontDatabase, FontLimits};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
/// Limits for one atomic discovery operation.
#[derive(Clone, Copy, Debug)]
pub struct DiscoveryLimits {
    /// Files and directories visited.
    pub max_entries: usize,
    /// Directory nesting below each granted root.
    pub max_depth: usize,
    /// Faces added in one operation.
    pub max_faces: usize,
    /// Aggregate input and separately decoded font bytes.
    pub max_bytes: usize,
}
impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self {
            max_entries: 16_384,
            max_depth: 16,
            max_faces: 512,
            max_bytes: 128 * 1024 * 1024,
        }
    }
}
/// Discovery accounting. Invalid font files are rejected individually.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// Visited filesystem entries.
    pub entries: usize,
    /// Successfully loaded faces.
    pub loaded: usize,
    /// Invalid font files.
    pub rejected: usize,
    /// Bytes read from recognized font files.
    pub bytes: usize,
}
/// I/O failure or budget exhaustion. Neither publishes partial faces.
#[derive(Debug)]
pub enum DiscoveryError {
    /// Host filesystem error.
    Io(std::io::Error),
    /// Named budget was exhausted.
    Limit(&'static str),
}
impl From<std::io::Error> for DiscoveryError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "font discovery: {e}"),
            Self::Limit(n) => write!(f, "font discovery limit: {n}"),
        }
    }
}
impl std::error::Error for DiscoveryError {}
impl FontDatabase {
    /// Discover only these host-granted paths, deterministically and without
    /// following symlinks. Publish all accepted faces together on success.
    pub fn discover(
        &mut self,
        roots: &[PathBuf],
        limits: &DiscoveryLimits,
        font_limits: &FontLimits,
    ) -> Result<DiscoveryReport, DiscoveryError> {
        if roots.len() > limits.max_entries {
            return Err(DiscoveryError::Limit("entries"));
        }
        let mut roots = roots.to_vec();
        roots.sort();
        let mut todo: Vec<_> = roots.into_iter().rev().map(|p| (p, 0usize)).collect();
        let mut report = DiscoveryReport::default();
        let mut pending = Vec::new();
        let mut decoded = 0usize;
        while let Some((path, depth)) = todo.pop() {
            report.entries += 1;
            if report.entries > limits.max_entries {
                return Err(DiscoveryError::Limit("entries"));
            }
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth >= limits.max_depth {
                    return Err(DiscoveryError::Limit("depth"));
                }
                let mut children = Vec::new();
                for entry in fs::read_dir(&path)? {
                    if report.entries + todo.len() + children.len() >= limits.max_entries {
                        return Err(DiscoveryError::Limit("entries"));
                    }
                    children.push(entry?.path());
                }
                children.sort();
                todo.extend(children.into_iter().rev().map(|p| (p, depth + 1)));
                continue;
            }
            if !meta.is_file() || !is_font(&path) {
                continue;
            }
            let remaining = limits
                .max_bytes
                .saturating_sub(report.bytes)
                .min(font_limits.max_font_bytes);
            if meta.len() > remaining as u64 {
                return Err(DiscoveryError::Limit("bytes"));
            }
            let mut bytes = Vec::new();
            fs::File::open(&path)?
                .take(remaining as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > remaining {
                return Err(DiscoveryError::Limit("bytes"));
            }
            report.bytes += bytes.len();
            match Face::parse(bytes, font_limits) {
                Ok(face) => {
                    if pending.len() >= limits.max_faces {
                        return Err(DiscoveryError::Limit("faces"));
                    }
                    decoded = decoded
                        .checked_add(face.byte_len())
                        .filter(|&n| n <= limits.max_bytes)
                        .ok_or(DiscoveryError::Limit("decoded bytes"))?;
                    pending.push(face);
                }
                Err(_) => report.rejected += 1,
            }
        }
        report.loaded = pending.len();
        self.append_faces(pending);
        Ok(report)
    }

    /// Scan `roots` for available fonts (including `.ttc`/`.otc` OpenType
    /// collections) within `limits`, skipping missing or unreadable paths,
    /// symlinks, directories deeper than [`DiscoveryLimits::max_depth`], and
    /// individual oversized or malformed font files.
    ///
    /// Unlike [`Self::discover`], hitting a budget stops scanning cleanly and
    /// publishes the faces already collected rather than discarding them.
    pub fn discover_available(
        &mut self,
        roots: &[PathBuf],
        limits: &DiscoveryLimits,
        font_limits: &FontLimits,
    ) -> DiscoveryReport {
        if limits.max_entries == 0 || limits.max_faces == 0 || limits.max_bytes == 0 {
            return DiscoveryReport::default();
        }
        let mut roots = roots.to_vec();
        roots.sort();
        roots.dedup();
        let mut todo: Vec<_> = roots.into_iter().rev().map(|p| (p, 0usize)).collect();
        let mut report = DiscoveryReport::default();
        let mut pending = Vec::new();
        let mut decoded = 0usize;

        while let Some((path, depth)) = todo.pop() {
            if report.entries >= limits.max_entries
                || pending.len() >= limits.max_faces
                || decoded >= limits.max_bytes
            {
                break;
            }
            report.entries += 1;
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth >= limits.max_depth {
                    continue;
                }
                let Ok(read_dir) = fs::read_dir(&path) else {
                    continue;
                };
                let mut children = Vec::new();
                for entry in read_dir {
                    if children.len() >= limits.max_entries {
                        break;
                    }
                    if let Ok(entry) = entry {
                        children.push(entry.path());
                    }
                }
                children.sort();
                todo.extend(children.into_iter().rev().map(|p| (p, depth + 1)));
                continue;
            }
            if !meta.is_file() || !is_font_or_collection(&path) {
                continue;
            }
            let remaining = limits
                .max_bytes
                .saturating_sub(report.bytes)
                .min(font_limits.max_font_bytes);
            if remaining == 0 || meta.len() > remaining as u64 {
                continue;
            }
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let mut bytes = Vec::new();
            if file
                .take(remaining as u64 + 1)
                .read_to_end(&mut bytes)
                .is_err()
            {
                continue;
            }
            if bytes.len() > remaining {
                continue;
            }
            report.bytes += bytes.len();
            if let Some(count) = crate::collection_len(&bytes) {
                if count == 0 {
                    report.rejected += 1;
                    continue;
                }
                for index in 0..count {
                    if pending.len() >= limits.max_faces || decoded >= limits.max_bytes {
                        break;
                    }
                    let member = match crate::collection_face(&bytes, index, font_limits) {
                        Ok(member) => member,
                        Err(_) => {
                            report.rejected += 1;
                            continue;
                        }
                    };
                    match Face::parse(member, font_limits) {
                        Ok(face) => {
                            let Some(next_decoded) = decoded.checked_add(face.byte_len()) else {
                                break;
                            };
                            if next_decoded > limits.max_bytes {
                                break;
                            }
                            decoded = next_decoded;
                            pending.push(face);
                        }
                        Err(_) => report.rejected += 1,
                    }
                }
            } else {
                match Face::parse(bytes, font_limits) {
                    Ok(face) => {
                        if let Some(next_decoded) = decoded.checked_add(face.byte_len()) {
                            if next_decoded <= limits.max_bytes {
                                decoded = next_decoded;
                                pending.push(face);
                            }
                        }
                    }
                    Err(_) => report.rejected += 1,
                }
            }
        }

        report.loaded = pending.len();
        self.append_faces(pending);
        report
    }

    /// Scan the current OS's standard system font directories
    /// ([`system_font_roots`]) within `limits`, skipping missing directories
    /// and malformed files cleanly.
    pub fn discover_system_fonts(
        &mut self,
        limits: &DiscoveryLimits,
        font_limits: &FontLimits,
    ) -> DiscoveryReport {
        self.discover_available(&system_font_roots(), limits, font_limits)
    }
}

fn is_font(p: &Path) -> bool {
    p.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["ttf", "otf", "woff", "woff2"]
            .iter()
            .any(|e| s.eq_ignore_ascii_case(e))
    })
}

fn is_font_or_collection(p: &Path) -> bool {
    p.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["ttf", "otf", "ttc", "otc", "woff", "woff2"]
            .iter()
            .any(|e| s.eq_ignore_ascii_case(e))
    })
}

/// Unexpanded standard system font directory templates for `platform`.
pub const fn system_font_root_templates(platform: FontPlatform) -> &'static [&'static str] {
    match platform {
        FontPlatform::Linux => &[
            "/usr/share/fonts",
            "/usr/local/share/fonts",
            "~/.local/share/fonts",
            "~/.fonts",
        ],
        FontPlatform::Windows => &[
            "%WINDIR%\\Fonts",
            "%LOCALAPPDATA%\\Microsoft\\Windows\\Fonts",
        ],
        FontPlatform::MacOs => &["/System/Library/Fonts", "/Library/Fonts", "~/Library/Fonts"],
    }
}

/// Expand the standard system font directories for `platform` using explicit
/// environment variable values (`HOME`, `WINDIR`, `LOCALAPPDATA`,
/// `USERPROFILE`). Returning paths grants no filesystem access.
pub fn system_font_roots_with_env(
    platform: FontPlatform,
    home: Option<&str>,
    windir: Option<&str>,
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
) -> Vec<PathBuf> {
    fn non_empty(v: Option<&str>) -> Option<&str> {
        v.filter(|s| !s.is_empty())
    }
    match platform {
        FontPlatform::Linux => {
            let mut roots = vec![
                PathBuf::from("/usr/share/fonts"),
                PathBuf::from("/usr/local/share/fonts"),
            ];
            if let Some(home) = non_empty(home) {
                let base = Path::new(home);
                roots.push(base.join(".local/share/fonts"));
                roots.push(base.join(".fonts"));
            }
            roots
        }
        FontPlatform::Windows => {
            let win_base = non_empty(windir)
                .unwrap_or("C:\\Windows")
                .trim_end_matches(['\\', '/']);
            let mut roots = vec![PathBuf::from(format!("{win_base}\\Fonts"))];
            if let Some(local) = non_empty(local_app_data) {
                let base = local.trim_end_matches(['\\', '/']);
                roots.push(PathBuf::from(format!("{base}\\Microsoft\\Windows\\Fonts")));
            } else if let Some(profile) = non_empty(user_profile) {
                let base = profile.trim_end_matches(['\\', '/']);
                roots.push(PathBuf::from(format!(
                    "{base}\\AppData\\Local\\Microsoft\\Windows\\Fonts"
                )));
            }
            roots
        }
        FontPlatform::MacOs => {
            let mut roots = vec![
                PathBuf::from("/System/Library/Fonts"),
                PathBuf::from("/Library/Fonts"),
            ];
            if let Some(home) = non_empty(home) {
                roots.push(Path::new(home).join("Library/Fonts"));
            }
            roots
        }
    }
}

/// Candidate native font directories for `platform`, expanding standard
/// environment variables when present. Returning paths grants no filesystem
/// access.
pub fn system_font_roots_for(platform: FontPlatform) -> Vec<PathBuf> {
    let home = std::env::var("HOME").ok();
    let windir = std::env::var("WINDIR").ok();
    let local_app_data = std::env::var("LOCALAPPDATA").ok();
    let user_profile = std::env::var("USERPROFILE").ok();
    system_font_roots_with_env(
        platform,
        home.as_deref(),
        windir.as_deref(),
        local_app_data.as_deref(),
        user_profile.as_deref(),
    )
}

/// Candidate native font directories for the current OS. Returning paths
/// grants no filesystem access; the host chooses which to pass to
/// [`FontDatabase::discover`] or [`FontDatabase::discover_available`].
pub fn system_font_roots() -> Vec<PathBuf> {
    if cfg!(target_os = "windows") {
        system_font_roots_for(FontPlatform::Windows)
    } else if cfg!(target_os = "macos") {
        system_font_roots_for(FontPlatform::MacOs)
    } else if cfg!(target_os = "android") {
        vec![PathBuf::from("/system/fonts")]
    } else if cfg!(target_os = "ios") {
        vec![PathBuf::from("/System/Library/Fonts")]
    } else {
        system_font_roots_for(FontPlatform::Linux)
    }
}
