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
                        "saved" => Outcome::Saved((*detail).to_owned()),
                        "failed" => Outcome::Failed((*detail).to_owned()),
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
