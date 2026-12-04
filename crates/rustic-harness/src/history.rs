//! Browsing history (HAR-06): visits per URL, frecency ranking, address
//! field suggestions with inline completion, clearing, and the text form
//! the profile keeps.
//!
//! **Frecency** is how often and how recently a URL was used: each visit
//! counts once and each typed visit twice more, multiplied by a weight for
//! the age of the last visit (100 within 4 days, 70 within 14, 50 within
//! 31, 30 within 90, 10 after). It decides the order of suggestions.
//!
//! **Suggestions** match every word of the input against the URL (without
//! its scheme and `www.`) and the title, ignoring case. An entry whose
//! host starts with the input is preferred, and the best such entry
//! supplies the **inline completion**: the rest of its host, appended to
//! what was typed and selected so typing replaces it.

use std::collections::HashMap;

/// The history file's header line.
pub const HEADER: &str = "rustic-history 1";

/// Most URLs kept; the least frecent go first.
pub const MAX_ENTRIES: usize = 50_000;

/// Longest URL kept, in bytes.
pub const MAX_URL: usize = 4096;

/// Longest title kept, in characters.
pub const MAX_TITLE: usize = 300;

/// Seconds in a day.
const DAY: u64 = 86_400;

/// A title as kept: control characters become spaces, at most
/// [`MAX_TITLE`] characters, trimmed.
fn clean_title(title: &str) -> String {
    let title: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TITLE)
        .collect();
    title.trim().to_owned()
}

/// One URL's history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// The URL, serialized.
    pub url: String,
    /// The last title seen.
    pub title: String,
    /// Visits.
    pub visits: u32,
    /// Visits the user typed in the address field.
    pub typed: u32,
    /// The last visit, in seconds since the Unix epoch.
    pub last: u64,
}

impl Entry {
    /// The entry's frecency at `now`.
    pub fn frecency(&self, now: u64) -> u64 {
        let age = now.saturating_sub(self.last) / DAY;
        let weight = match age {
            0..=4 => 100,
            5..=14 => 70,
            15..=31 => 50,
            32..=90 => 30,
            _ => 10,
        };
        (u64::from(self.visits) + 2 * u64::from(self.typed)) * weight
    }

    /// The URL without its scheme, `www.` and a lone trailing slash: what
    /// typing is matched against.
    pub fn short_url(&self) -> &str {
        short(&self.url)
    }
}

fn short(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.strip_suffix('/')
        .filter(|r| !r.contains('/'))
        .unwrap_or(rest)
}

/// One suggestion for the address field.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Suggestion {
    /// The URL to open.
    pub url: String,
    /// Its title.
    pub title: String,
    /// Its rank (higher first).
    pub score: u64,
}

/// What the address field shows while typing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Completion {
    /// The suggestions, best first.
    pub suggestions: Vec<Suggestion>,
    /// Text to append after what was typed (selected), if any.
    pub inline: Option<String>,
}

/// Which visits to forget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Range {
    /// Visits since this time (seconds since the Unix epoch).
    Since(u64),
    /// Everything.
    All,
}

/// The browsing history.
#[derive(Clone, Debug, Default)]
pub struct History {
    entries: Vec<Entry>,
    by_url: HashMap<String, usize>,
}

impl History {
    /// An empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// The entries, in no particular order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The number of URLs kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is kept.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A visit to `url` with `title` at `now`; `typed` when the user typed
    /// it. URLs over [`MAX_URL`] bytes and non-web URLs are not kept.
    pub fn record(&mut self, url: &str, title: &str, typed: bool, now: u64) {
        if url.len() > MAX_URL || !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let title = clean_title(title);
        if let Some(&index) = self.by_url.get(url) {
            let entry = &mut self.entries[index];
            entry.visits = entry.visits.saturating_add(1);
            entry.typed = entry.typed.saturating_add(u32::from(typed));
            entry.last = entry.last.max(now);
            if !title.is_empty() {
                entry.title = title;
            }
            return;
        }
        if self.entries.len() >= MAX_ENTRIES {
            self.evict(now);
        }
        self.by_url.insert(url.to_owned(), self.entries.len());
        self.entries.push(Entry {
            url: url.to_owned(),
            title,
            visits: 1,
            typed: u32::from(typed),
            last: now,
        });
    }

    /// Drop the least frecent tenth.
    fn evict(&mut self, now: u64) {
        let mut ranked: Vec<(u64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.frecency(now), i))
            .collect();
        ranked.sort_unstable();
        let drop: std::collections::HashSet<usize> = ranked
            .iter()
            .take(MAX_ENTRIES / 10)
            .map(|&(_, i)| i)
            .collect();
        let mut index = 0;
        self.entries.retain(|_| {
            let keep = !drop.contains(&index);
            index += 1;
            keep
        });
        self.reindex();
    }

    fn reindex(&mut self) {
        self.by_url = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.url.clone(), i))
            .collect();
    }

    /// Suggestions for `input` (at most `limit`) and the inline
    /// completion, at `now`.
    pub fn complete(&self, input: &str, now: u64, limit: usize) -> Completion {
        let typed = input.trim().to_lowercase();
        if typed.is_empty() || limit == 0 {
            return Completion::default();
        }
        let words: Vec<&str> = typed.split_whitespace().collect();
        let single = words.len() == 1;
        // Keep the best `limit` in a small sorted list: linear in the
        // history, no full sort.
        let mut best: Vec<(u64, bool, usize)> = Vec::with_capacity(limit + 1);
        for (index, entry) in self.entries.iter().enumerate() {
            let url = entry.short_url().to_lowercase();
            let prefix = single && url.starts_with(&typed);
            if !prefix {
                let title = entry.title.to_lowercase();
                if !words.iter().all(|w| url.contains(w) || title.contains(w)) {
                    continue;
                }
            }
            // A host prefix match is worth a lot more than a match inside.
            let score = entry.frecency(now) * if prefix { 8 } else { 1 } + 1;
            if best.len() == limit && best.last().is_some_and(|&(s, _, _)| s >= score) {
                continue;
            }
            let at = best.partition_point(|&(s, _, _)| s >= score);
            best.insert(at, (score, prefix, index));
            best.truncate(limit);
        }
        let inline = best
            .iter()
            .find(|&&(_, prefix, _)| prefix)
            .and_then(|&(_, _, index)| {
                let short = self.entries[index].short_url();
                // Complete to the end of the host, or of the whole short URL
                // when the input already reached past the host.
                let end = short[typed.len().min(short.len())..]
                    .find('/')
                    .map_or(short.len(), |at| at + typed.len());
                let rest = short.get(typed.len()..end)?;
                (!rest.is_empty()).then(|| rest.to_owned())
            });
        Completion {
            suggestions: best
                .into_iter()
                .map(|(score, _, index)| Suggestion {
                    url: self.entries[index].url.clone(),
                    title: self.entries[index].title.clone(),
                    score,
                })
                .collect(),
            inline,
        }
    }

    /// The most recent entries first (the history page).
    pub fn recent(&self, limit: usize) -> Vec<&Entry> {
        let mut all: Vec<&Entry> = self.entries.iter().collect();
        all.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.url.cmp(&b.url)));
        all.truncate(limit);
        all
    }

    /// Forget visits in `range`; returns how many URLs were dropped.
    pub fn clear(&mut self, range: Range) -> usize {
        let before = self.entries.len();
        match range {
            Range::All => self.entries.clear(),
            Range::Since(since) => self.entries.retain(|e| e.last < since),
        }
        self.reindex();
        before - self.entries.len()
    }

    /// Forget one URL.
    pub fn remove(&mut self, url: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.url != url);
        self.reindex();
        before != self.entries.len()
    }

    /// The history as text: the header, then one line per URL:
    /// `last visits typed url` and the title after a tab.
    pub fn to_text(&self) -> String {
        let mut out = String::from(HEADER);
        out.push('\n');
        for e in &self.entries {
            out.push_str(&format!(
                "{} {} {} {}\t{}\n",
                e.last, e.visits, e.typed, e.url, e.title
            ));
        }
        out
    }

    /// Reads the history. Loading is total: a wrong header gives an empty
    /// history; a damaged line is skipped. Returns how many lines were
    /// skipped.
    pub fn from_text(text: &str) -> (Self, usize) {
        let mut history = Self::new();
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(HEADER) {
            return (history, usize::from(!text.is_empty()));
        }
        let mut skipped = 0;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (head, title) = line.split_once('\t').unwrap_or((line, ""));
            let fields: Vec<&str> = head.splitn(4, ' ').collect();
            let parsed = match fields.as_slice() {
                [last, visits, typed, url] => last
                    .parse::<u64>()
                    .ok()
                    .zip(visits.parse::<u32>().ok())
                    .zip(typed.parse::<u32>().ok())
                    .filter(|_| {
                        url.len() <= MAX_URL
                            && (url.starts_with("https://") || url.starts_with("http://"))
                            && !url.contains(' ')
                    })
                    .map(|((last, visits), typed)| (last, visits, typed, *url)),
                _ => None,
            };
            match parsed {
                Some((last, visits, typed, url))
                    if history.entries.len() < MAX_ENTRIES && !history.by_url.contains_key(url) =>
                {
                    history.by_url.insert(url.to_owned(), history.entries.len());
                    history.entries.push(Entry {
                        url: url.to_owned(),
                        title: clean_title(title),
                        visits: visits.max(1),
                        typed: typed.min(visits.max(1)),
                        last,
                    });
                }
                _ => skipped += 1,
            }
        }
        (history, skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000 * DAY;

    fn fixture() -> History {
        let mut h = History::new();
        // A site typed often this week.
        for _ in 0..3 {
            h.record(
                "https://docs.rustic.example/harness",
                "Harness - Rustic docs",
                true,
                NOW - DAY,
            );
        }
        // Visited a lot, but months ago.
        for _ in 0..20 {
            h.record(
                "https://docs.example.org/old",
                "Old docs",
                false,
                NOW - 200 * DAY,
            );
        }
        h.record("https://news.example.com/", "News", false, NOW - 2 * DAY);
        h.record(
            "https://www.rust-lang.example/learn",
            "Learn Rust",
            false,
            NOW - 10 * DAY,
        );
        h.record("file:///etc/passwd", "local", true, NOW);
        h
    }

    #[test]
    fn suggestions_rank_by_frecency_and_host_prefix() {
        let h = fixture();
        assert_eq!(h.len(), 4, "non-web URLs are not kept");
        let urls = |c: &Completion| {
            c.suggestions
                .iter()
                .map(|s| s.url.clone())
                .collect::<Vec<_>>()
        };
        // "docs": both docs hosts match as prefixes; the recent, typed one
        // wins over the old, often visited one.
        let c = h.complete("docs", NOW, 6);
        assert_eq!(
            urls(&c),
            [
                "https://docs.rustic.example/harness",
                "https://docs.example.org/old"
            ]
        );
        assert_eq!(c.inline.as_deref(), Some(".rustic.example"));
        // `www.` is ignored for prefixes.
        let c = h.complete("rust-l", NOW, 6);
        assert_eq!(c.inline.as_deref(), Some("ang.example"));
        // Words match titles too, in any order.
        let c = h.complete("rust learn", NOW, 6);
        assert_eq!(urls(&c), ["https://www.rust-lang.example/learn"]);
        assert_eq!(c.inline, None);
        // Past the host, completion runs to the end of the URL.
        let c = h.complete("docs.rustic.example/h", NOW, 6);
        assert_eq!(c.inline.as_deref(), Some("arness"));
        assert_eq!(h.complete("", NOW, 6), Completion::default());
        assert_eq!(h.complete("zzz", NOW, 6).suggestions.len(), 0);
        assert_eq!(h.complete("e", NOW, 2).suggestions.len(), 2);
    }

    #[test]
    fn clearing_forgets_visits_in_range() {
        let mut h = fixture();
        assert_eq!(h.clear(Range::Since(NOW - 3 * DAY)), 2);
        assert!(h.complete("news", NOW, 6).suggestions.is_empty());
        assert!(h.remove("https://docs.example.org/old"));
        assert_eq!(h.len(), 1);
        assert_eq!(h.clear(Range::All), 1);
        assert!(h.is_empty());
    }

    #[test]
    fn history_round_trips_and_damage_is_skipped() {
        let h = fixture();
        let text = h.to_text();
        let (back, skipped) = History::from_text(&text);
        assert_eq!(skipped, 0);
        assert_eq!(back.len(), h.len());
        assert_eq!(back.complete("docs", NOW, 6), h.complete("docs", NOW, 6));
        let damaged = format!("{text}x y z\n1 2 3 javascript:alert(1)\tbad\n");
        assert_eq!(History::from_text(&damaged).1, 2);
        assert_eq!(History::from_text("nope").0.len(), 0);
    }

    /// HARNESS.md section 12: local suggestions over 10,000 entries in
    /// under 2 ms (checked in release builds; debug builds get room).
    #[test]
    fn suggestions_over_ten_thousand_entries_meet_the_budget() {
        let mut h = History::new();
        for i in 0..10_000u64 {
            h.record(
                &format!("https://site{}.example/page/{i}", i % 997),
                &format!("Page {i} of site {}", i % 997),
                i % 7 == 0,
                NOW - (i % 400) * DAY,
            );
        }
        assert_eq!(h.len(), 10_000);
        let budget = if cfg!(debug_assertions) { 250.0 } else { 2.0 };
        let mut worst = 0.0_f64;
        for input in ["site4", "page 12", "example", "s"] {
            let start = std::time::Instant::now();
            let c = h.complete(input, NOW, 6);
            worst = worst.max(start.elapsed().as_secs_f64() * 1e3);
            assert!(!c.suggestions.is_empty(), "{input}");
        }
        assert!(worst < budget, "{worst:.3} ms");
    }
}
