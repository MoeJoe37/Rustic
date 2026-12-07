//! Operating-system file upload picker and Save As dialog abstraction
//! (`features.file_dialogs`).
//!
//! Parses HTML `<input type="file" accept="...">` tokens into structured
//! [`FileFilter`]s, sanitizes suggested Save As filenames, provides a
//! platform-neutral [`FileDialogHost`] trait, and builds native command
//! invocations for Linux (`zenity` / `kdialog`), macOS (`osascript`), and
//! Windows (`System.Windows.Forms` dialogs) without unsafe code or extra crates.

use crate::Platform;

/// Maximum number of files accepted from a single multi-file upload dialog.
pub const MAX_SELECTED_FILES: usize = 256;

/// A single file type filter parsed from HTML `accept` or Save As metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileFilter {
    /// Any image file (`image/*`).
    Image,
    /// Any audio file (`audio/*`).
    Audio,
    /// Any video file (`video/*`).
    Video,
    /// Specific file extension without leading dot (lowercase, e.g. `"pdf"`).
    Extension(String),
    /// Exact MIME type (lowercase, e.g. `"application/pdf"`).
    Mime(String),
}

impl FileFilter {
    /// Parse an HTML `<input accept="...">` comma-separated attribute value.
    pub fn parse_accept(accept: &str) -> Vec<Self> {
        let mut out = Vec::new();
        for token in accept.split(',') {
            let t = token.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            if t == "image/*" {
                out.push(Self::Image);
            } else if t == "audio/*" {
                out.push(Self::Audio);
            } else if t == "video/*" {
                out.push(Self::Video);
            } else if let Some(ext) = t.strip_prefix('.') {
                if !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
                    out.push(Self::Extension(ext.to_owned()));
                }
            } else if t.contains('/') {
                out.push(Self::Mime(t));
            }
        }
        out
    }

    /// Whether a file path / name matches this filter.
    pub fn matches_filename(&self, filename: &str) -> bool {
        let ext = filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match self {
            Self::Image => matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif"
            ),
            Self::Audio => matches!(
                ext.as_str(),
                "mp3" | "wav" | "ogg" | "flac" | "m4a" | "opus"
            ),
            Self::Video => matches!(ext.as_str(), "mp4" | "webm" | "ogv" | "mov" | "mkv"),
            Self::Extension(want) => ext == *want,
            Self::Mime(mime) => match mime.as_str() {
                "application/pdf" => ext == "pdf",
                "text/plain" => ext == "txt",
                "text/html" => matches!(ext.as_str(), "html" | "htm"),
                "application/json" => ext == "json",
                "text/csv" => ext == "csv",
                _ => true,
            },
        }
    }
}

/// Request to open an OS file picker for `<input type="file">`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OpenFileRequest {
    /// Dialog window title.
    pub title: String,
    /// Allow selecting multiple files (`multiple` attribute).
    pub multiple: bool,
    /// Pick a directory instead of files (`webkitdirectory` / File System Access).
    pub directory: bool,
    /// Parsed `accept` filters (empty means all files).
    pub filters: Vec<FileFilter>,
    /// Optional starting directory.
    pub initial_directory: Option<String>,
}

/// Request to open an OS Save As dialog (downloads, Save Page As, Save Image As).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SaveFileRequest {
    /// Dialog window title.
    pub title: String,
    /// Sanitized default file name.
    pub suggested_name: String,
    /// Optional filters.
    pub filters: Vec<FileFilter>,
    /// Optional starting directory.
    pub initial_directory: Option<String>,
}

impl SaveFileRequest {
    /// Build a Save As request with a path-traversal-safe suggested filename.
    pub fn new(title: &str, suggested_name: &str, initial_directory: Option<String>) -> Self {
        let safe_name = crate::downloads::DownloadManager::sanitize_filename(suggested_name);
        Self {
            title: title.to_owned(),
            suggested_name: safe_name,
            filters: Vec::new(),
            initial_directory,
        }
    }
}

/// Host abstraction for OS file open & Save As dialogs.
pub trait FileDialogHost {
    /// Open the OS file picker; returns `None` if cancelled or a bounded list
    /// of chosen file paths.
    fn open_files(&self, request: &OpenFileRequest) -> Option<Vec<String>>;

    /// Open the OS Save As dialog; returns `None` if cancelled or the chosen
    /// destination path.
    fn save_file(&self, request: &SaveFileRequest) -> Option<String>;
}

/// Validate a file list returned by a [`FileDialogHost`] against `request`
/// (enforcing single/multiple count, `MAX_SELECTED_FILES`, NUL-byte rejection,
/// and `accept` filters).
pub fn validate_open_selection(request: &OpenFileRequest, paths: &[String]) -> Vec<String> {
    let limit = if request.multiple {
        MAX_SELECTED_FILES
    } else {
        1
    };
    paths
        .iter()
        .filter(|p| !p.is_empty() && !p.contains('\0'))
        .filter(|p| {
            request.filters.is_empty() || request.filters.iter().any(|f| f.matches_filename(p))
        })
        .take(limit)
        .cloned()
        .collect()
}

/// Platform command specification `(program, args)` used by the desktop broker
/// to invoke native OS file dialogs cleanly without unsafe FFI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OsDialogCommand {
    /// Executable name.
    pub program: String,
    /// Arguments passed directly via `Command::args` (never shell-interpolated).
    pub args: Vec<String>,
}

/// Build the native OS command for an open-file dialog on `platform`.
pub fn os_open_dialog_command(platform: Platform, request: &OpenFileRequest) -> OsDialogCommand {
    let title = if request.title.is_empty() {
        "Open File"
    } else {
        request.title.as_str()
    };
    match platform {
        Platform::Linux => {
            let mut args = vec!["--file-selection".to_owned(), format!("--title={title}")];
            if request.multiple {
                args.push("--multiple".to_owned());
                args.push("--separator=\n".to_owned());
            }
            if request.directory {
                args.push("--directory".to_owned());
            }
            OsDialogCommand {
                program: "zenity".to_owned(),
                args,
            }
        }
        Platform::MacOs => {
            let prompt = title.replace('"', "");
            let script = if request.directory {
                format!("POSIX path of (choose folder with prompt \"{prompt}\")")
            } else if request.multiple {
                format!(
                    "set fs to (choose file with prompt \"{prompt}\" with multiple selections allowed)\n\
                     set out to \"\"\n\
                     repeat with f in fs\n\
                     set out to out & POSIX path of f & linefeed\n\
                     end repeat\n\
                     return out"
                )
            } else {
                format!("POSIX path of (choose file with prompt \"{prompt}\")")
            };
            OsDialogCommand {
                program: "osascript".to_owned(),
                args: vec!["-e".to_owned(), script],
            }
        }
        Platform::Windows => {
            let multi = if request.multiple { "$true" } else { "$false" };
            let ps = format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 $d = New-Object System.Windows.Forms.OpenFileDialog; \
                 $d.Multiselect = {multi}; \
                 if ($d.ShowDialog() -eq 'OK') {{ $d.FileNames -join \"`n\" }}"
            );
            OsDialogCommand {
                program: "powershell".to_owned(),
                args: vec!["-NoProfile".to_owned(), "-Command".to_owned(), ps],
            }
        }
    }
}

/// Build the native OS command for a Save As dialog on `platform`.
pub fn os_save_dialog_command(platform: Platform, request: &SaveFileRequest) -> OsDialogCommand {
    let title = if request.title.is_empty() {
        "Save As"
    } else {
        request.title.as_str()
    };
    match platform {
        Platform::Linux => OsDialogCommand {
            program: "zenity".to_owned(),
            args: vec![
                "--file-selection".to_owned(),
                "--save".to_owned(),
                "--confirm-overwrite".to_owned(),
                format!("--title={title}"),
                format!("--filename={}", request.suggested_name),
            ],
        },
        Platform::MacOs => {
            let name = request.suggested_name.replace('"', "");
            let prompt = title.replace('"', "");
            OsDialogCommand {
                program: "osascript".to_owned(),
                args: vec![
                    "-e".to_owned(),
                    format!(
                        "POSIX path of (choose file name with prompt \"{prompt}\" default name \"{name}\")"
                    ),
                ],
            }
        }
        Platform::Windows => {
            let name = request.suggested_name.replace('\'', "''");
            let ps = format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 $d = New-Object System.Windows.Forms.SaveFileDialog; \
                 $d.FileName = '{name}'; \
                 if ($d.ShowDialog() -eq 'OK') {{ $d.FileName }}"
            );
            OsDialogCommand {
                program: "powershell".to_owned(),
                args: vec!["-NoProfile".to_owned(), "-Command".to_owned(), ps],
            }
        }
    }
}
