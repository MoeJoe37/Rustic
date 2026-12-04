//! Platform quarantine marks on downloaded files (HAR-08), so the
//! operating system treats a file from the web as such when it is opened:
//!
//! - **Windows**: the Mark of the Web, a `Zone.Identifier` alternate data
//!   stream with `ZoneId=3` (Internet) and the source URL, which
//!   SmartScreen and Office read. Written with ordinary file APIs.
//! - **macOS**: the `com.apple.quarantine` extended attribute that
//!   Gatekeeper reads, set with the system `xattr` tool.
//! - **Linux and the BSDs**: the freedesktop `user.xdg.origin.url`
//!   extended attribute, set with `setfattr` where it is installed.
//!
//! No `unsafe` code: each platform's mark goes through a file API or a
//! system tool, like the macOS memory-pressure probe (TD-295). A mark that
//! cannot be written is reported, never fatal: the file stays saved.

use std::path::Path;

/// What marking did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Marked {
    /// The mark is on the file.
    Yes,
    /// This platform's tool is missing or the file system refused.
    No(String),
}

/// Put the platform's quarantine mark on `file`, downloaded from `url`.
pub fn mark(file: &Path, url: &str) -> Marked {
    let url: String = url.chars().filter(|c| !c.is_control()).take(2048).collect();
    if cfg!(windows) {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let body = format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={url}\r\n");
        return match std::fs::write(&stream, body) {
            Ok(()) => Marked::Yes,
            Err(error) => Marked::No(error.to_string()),
        };
    }
    let seconds = crate::chrome::epoch_seconds();
    let (tool, args): (&str, Vec<std::ffi::OsString>) = if cfg!(target_os = "macos") {
        // 0081: downloaded, not yet approved by the user.
        let value = format!("0081;{seconds:x};Rustic;");
        (
            "/usr/bin/xattr",
            vec![
                "-w".into(),
                "com.apple.quarantine".into(),
                value.into(),
                file.into(),
            ],
        )
    } else {
        (
            "setfattr",
            vec![
                "-n".into(),
                "user.xdg.origin.url".into(),
                "-v".into(),
                url.into(),
                file.into(),
            ],
        )
    };
    match std::process::Command::new(tool)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Marked::Yes,
        Ok(status) => Marked::No(format!("{tool} exited with {status}")),
        Err(error) => Marked::No(format!("{tool}: {error}")),
    }
}

/// The platform's mark on `file`, if it has one.
#[cfg(test)]
pub fn read(file: &Path) -> Option<String> {
    if cfg!(windows) {
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        return std::fs::read_to_string(&stream).ok();
    }
    let (tool, args): (&str, Vec<std::ffi::OsString>) = if cfg!(target_os = "macos") {
        (
            "/usr/bin/xattr",
            vec!["-p".into(), "com.apple.quarantine".into(), file.into()],
        )
    } else {
        (
            "getfattr",
            vec![
                "--only-values".into(),
                "-n".into(),
                "user.xdg.origin.url".into(),
                file.into(),
            ],
        )
    };
    let output = std::process::Command::new(tool)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mark is on a downloaded file on every platform that has its
    /// tool (Linux needs `setfattr` and `getfattr` from `attr`).
    #[test]
    fn downloaded_files_carry_the_platform_mark() {
        let dir = std::env::temp_dir().join(format!("rustic-quarantine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("setup.exe");
        std::fs::write(&file, b"MZ").unwrap();
        let marked = mark(&file, "https://a.example/setup.exe");
        let linux_without_tools = !cfg!(any(windows, target_os = "macos"))
            && std::process::Command::new("setfattr")
                .arg("--version")
                .output()
                .is_err();
        if linux_without_tools {
            assert!(matches!(marked, Marked::No(_)));
        } else if marked == Marked::Yes {
            let mark = read(&file).expect("readable mark");
            if cfg!(windows) {
                assert!(mark.contains("ZoneId=3") && mark.contains("https://a.example/setup.exe"));
            } else if cfg!(target_os = "macos") {
                assert!(mark.starts_with("0081;"), "{mark}");
            } else {
                assert_eq!(mark, "https://a.example/setup.exe");
            }
        } else {
            // A file system without extended attributes (some tmpfs);
            // Windows and macOS always take the mark.
            if cfg!(any(windows, target_os = "macos")) {
                panic!("no mark: {marked:?}");
            }
        }
        // The file itself is untouched.
        assert_eq!(std::fs::read(&file).unwrap(), b"MZ");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
