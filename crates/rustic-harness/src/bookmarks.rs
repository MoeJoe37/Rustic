//! Bookmarks (HAR-07): a tree of folders and bookmarks under two roots
//! (the bookmarks bar and other bookmarks), and the Netscape bookmark
//! file format every browser imports and exports (`NETSCAPE-Bookmark-
//! file-1`). The profile keeps the tree in that same format.
//!
//! The parser is lenient and total, as files from other browsers vary:
//! Chrome, Firefox and Safari write `<DT><H3>` folders with `<DL><p>`
//! lists and `<DT><A HREF>` bookmarks, with different attributes
//! (`PERSONAL_TOOLBAR_FOLDER`, `ICON`, `LAST_MODIFIED`, `FOLDED`), `<DD>`
//! descriptions, entities and unclosed `<p>` and `<DT>` tags. Unknown
//! tags are skipped; only `http(s):`, `file:` and `ftp:` links are kept,
//! never `javascript:` or `data:`.

use std::fmt::Write as _;

/// Most nodes a tree holds.
pub const MAX_NODES: usize = 100_000;

/// Deepest nesting kept: no node is under more than this many folders
/// (deeper folders in an imported file are flattened into their deepest
/// kept ancestor).
pub const MAX_DEPTH: usize = 32;

/// Longest title kept, in characters.
pub const MAX_TITLE: usize = 300;

/// Longest URL kept, in bytes.
pub const MAX_URL: usize = 4096;

/// A node's identity in its tree (never reused).
pub type Id = u64;

/// The bookmarks bar folder.
pub const BAR: Id = 1;
/// The "Other bookmarks" folder.
pub const OTHER: Id = 2;

/// A folder or a bookmark.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Kind {
    /// A folder and its children, in order.
    Folder(Vec<Id>),
    /// A bookmark's URL.
    Link(String),
}

/// One node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Node {
    /// Its identity.
    pub id: Id,
    /// Its title.
    pub title: String,
    /// When it was added, in seconds since the Unix epoch.
    pub added: u64,
    /// What it is.
    pub kind: Kind,
}

/// The bookmark tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bookmarks {
    nodes: Vec<Node>,
    next: Id,
}

impl Default for Bookmarks {
    fn default() -> Self {
        Self {
            nodes: vec![
                Node {
                    id: BAR,
                    title: "Bookmarks bar".to_owned(),
                    added: 0,
                    kind: Kind::Folder(Vec::new()),
                },
                Node {
                    id: OTHER,
                    title: "Other bookmarks".to_owned(),
                    added: 0,
                    kind: Kind::Folder(Vec::new()),
                },
            ],
            next: 3,
        }
    }
}

fn clean_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TITLE)
        .collect();
    cleaned.trim().to_owned()
}

/// Whether a URL may be kept as a bookmark.
pub fn acceptable(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    url.len() <= MAX_URL
        && !url.chars().any(|c| c.is_control() || c == ' ')
        && ["https://", "http://", "file:", "ftp://"]
            .iter()
            .any(|scheme| lower.starts_with(scheme))
}

impl Bookmarks {
    /// The two empty roots.
    pub fn new() -> Self {
        Self::default()
    }

    /// A node by id.
    pub fn get(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn get_mut(&mut self, id: Id) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// A folder's children, in order (empty for a bookmark or no node).
    pub fn children(&self, folder: Id) -> &[Id] {
        match self.get(folder).map(|n| &n.kind) {
            Some(Kind::Folder(children)) => children,
            _ => &[],
        }
    }

    /// How many nodes the tree has (the roots included).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the tree has nothing but its roots.
    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 2
    }

    fn parent_of(&self, id: Id) -> Option<Id> {
        self.nodes.iter().find_map(|n| match &n.kind {
            Kind::Folder(children) if children.contains(&id) => Some(n.id),
            _ => None,
        })
    }

    /// How many folders hold `id` (a root's children are at depth 1).
    fn depth(&self, id: Id) -> usize {
        let mut depth = 0;
        let mut up = self.parent_of(id);
        while let Some(parent) = up {
            depth += 1;
            if depth > MAX_DEPTH + 1 {
                break;
            }
            up = self.parent_of(parent);
        }
        depth
    }

    /// How many folder levels lie under `id` (0 for a bookmark or an
    /// empty folder).
    fn height(&self, id: Id) -> usize {
        self.walk(id)
            .into_iter()
            .map(|(depth, _)| depth + 1)
            .max()
            .unwrap_or(0)
    }

    fn insert(&mut self, parent: Id, title: &str, kind: Kind, added: u64) -> Option<Id> {
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        // No node is deeper than MAX_DEPTH folders, so every one is walked
        // and exported.
        // A folder leaves room for its own bookmarks.
        let room = if matches!(kind, Kind::Folder(_)) {
            2
        } else {
            1
        };
        if self.depth(parent) + room > MAX_DEPTH {
            return None;
        }
        let id = self.next;
        let Some(Node {
            kind: Kind::Folder(children),
            ..
        }) = self.get_mut(parent)
        else {
            return None;
        };
        children.push(id);
        self.next += 1;
        self.nodes.push(Node {
            id,
            title: clean_title(title),
            added,
            kind,
        });
        Some(id)
    }

    /// Add a bookmark at the end of `parent`; `None` for a URL that may not
    /// be kept, a parent that is not a folder, or a full tree.
    pub fn add(&mut self, parent: Id, title: &str, url: &str, added: u64) -> Option<Id> {
        if !acceptable(url) {
            return None;
        }
        self.insert(parent, title, Kind::Link(url.trim().to_owned()), added)
    }

    /// Add a folder at the end of `parent`.
    pub fn add_folder(&mut self, parent: Id, title: &str, added: u64) -> Option<Id> {
        self.insert(parent, title, Kind::Folder(Vec::new()), added)
    }

    /// Remove a node and everything under it; the roots stay.
    pub fn remove(&mut self, id: Id) -> bool {
        if id == BAR || id == OTHER || self.get(id).is_none() {
            return false;
        }
        let mut doomed = vec![id];
        let mut at = 0;
        while at < doomed.len() {
            doomed.extend_from_slice(self.children(doomed[at]));
            at += 1;
        }
        for node in &mut self.nodes {
            if let Kind::Folder(children) = &mut node.kind {
                children.retain(|c| *c != id);
            }
        }
        self.nodes.retain(|n| !doomed.contains(&n.id));
        true
    }

    /// Move a node to position `index` of folder `parent` (clamped). A
    /// folder cannot move into itself or its descendants.
    pub fn move_to(&mut self, id: Id, parent: Id, index: usize) -> bool {
        if id == BAR
            || id == OTHER
            || !matches!(self.get(parent).map(|n| &n.kind), Some(Kind::Folder(_)))
        {
            return false;
        }
        // Refuse a cycle.
        let mut up = Some(parent);
        while let Some(p) = up {
            if p == id {
                return false;
            }
            up = self.parent_of(p);
        }
        let Some(old) = self.parent_of(id) else {
            return false;
        };
        if self.depth(parent) + 1 + self.height(id) > MAX_DEPTH {
            return false;
        }
        if let Some(Node {
            kind: Kind::Folder(children),
            ..
        }) = self.get_mut(old)
        {
            children.retain(|c| *c != id);
        }
        if let Some(Node {
            kind: Kind::Folder(children),
            ..
        }) = self.get_mut(parent)
        {
            let index = index.min(children.len());
            children.insert(index, id);
        }
        true
    }

    /// Rename a node.
    pub fn rename(&mut self, id: Id, title: &str) -> bool {
        match self.get_mut(id) {
            Some(node) if id != BAR && id != OTHER => {
                node.title = clean_title(title);
                true
            }
            _ => false,
        }
    }

    /// The first bookmark of `url`.
    pub fn find(&self, url: &str) -> Option<Id> {
        self.nodes.iter().find_map(|n| match &n.kind {
            Kind::Link(u) if u == url => Some(n.id),
            _ => None,
        })
    }

    /// Bookmark `url` on the bar, or remove its bookmark if it has one
    /// (the star button). Returns whether it is bookmarked now.
    pub fn toggle(&mut self, url: &str, title: &str, added: u64) -> bool {
        match self.find(url) {
            Some(id) => {
                self.remove(id);
                false
            }
            None => self.add(BAR, title, url, added).is_some(),
        }
    }

    /// Every bookmark under `folder` with its depth, depth first (the
    /// manager page).
    pub fn walk(&self, folder: Id) -> Vec<(usize, &Node)> {
        let mut out = Vec::new();
        let mut stack: Vec<(usize, Id)> = self
            .children(folder)
            .iter()
            .rev()
            .map(|&c| (0, c))
            .collect();
        while let Some((depth, id)) = stack.pop() {
            let Some(node) = self.get(id) else { continue };
            out.push((depth, node));
            stack.extend(self.children(id).iter().rev().map(|&c| (depth + 1, c)));
        }
        out
    }

    /// The tree as a Netscape bookmark file.
    pub fn export(&self) -> String {
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
             <!-- This is an automatically generated file.\n     \
             It will be read and overwritten.\n     DO NOT EDIT! -->\n\
             <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
             <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
        );
        for root in [BAR, OTHER] {
            self.export_node(root, 1, &mut out);
        }
        out.push_str("</DL><p>\n");
        out
    }

    fn export_node(&self, id: Id, depth: usize, out: &mut String) {
        let Some(node) = self.get(id) else { return };
        let indent = "    ".repeat(depth);
        match &node.kind {
            Kind::Folder(children) => {
                let toolbar = if id == BAR {
                    " PERSONAL_TOOLBAR_FOLDER=\"true\""
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "{indent}<DT><H3 ADD_DATE=\"{}\"{toolbar}>{}</H3>",
                    node.added,
                    escape(&node.title)
                );
                let _ = writeln!(out, "{indent}<DL><p>");
                for &child in children {
                    self.export_node(child, depth + 1, out);
                }
                let _ = writeln!(out, "{indent}</DL><p>");
            }
            Kind::Link(url) => {
                let _ = writeln!(
                    out,
                    "{indent}<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>",
                    escape(url),
                    node.added,
                    escape(&node.title)
                );
            }
        }
    }

    /// Read a Netscape bookmark file into a new tree. A folder marked as
    /// the personal toolbar (or named like one) fills the bar; everything
    /// else goes under other bookmarks. Returns the tree and how many
    /// bookmarks were skipped (unacceptable URLs, or past the limits).
    pub fn import(html: &str) -> (Self, usize) {
        let mut tree = Self::new();
        let skipped = tree.import_into(html, OTHER);
        (tree, skipped)
    }

    /// Merge a Netscape bookmark file into this tree: the toolbar folder's
    /// contents join the bar, the rest go into folder `parent`. Returns
    /// how many bookmarks were skipped.
    pub fn import_into(&mut self, html: &str, parent: Id) -> usize {
        let mut skipped = 0;
        // The folder each open <DL> adds to; the outermost list is the
        // file's top level.
        let mut stack: Vec<Id> = Vec::new();
        let mut pending_folder: Option<Id> = None;
        let mut top_seen = false;
        let mut rest = html;
        while let Some(open) = rest.find('<') {
            rest = &rest[open..];
            let Some(close) = rest.find('>') else { break };
            let tag = &rest[1..close];
            rest = &rest[close + 1..];
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_uppercase();
            let closing = tag.starts_with('/');
            match (name.as_str(), closing) {
                ("DL", false) => {
                    let folder = match (pending_folder.take(), top_seen) {
                        (Some(folder), _) => folder,
                        (None, false) => parent,
                        // A list without a heading: keep adding where we are.
                        (None, true) => stack.last().copied().unwrap_or(parent),
                    };
                    top_seen = true;
                    stack.push(folder);
                }
                ("DL", true) => {
                    stack.pop();
                }
                ("H3", false) => {
                    let (text, after) = element_text(rest, "H3");
                    rest = after;
                    let current = stack.last().copied().unwrap_or(parent);
                    let lower = text.trim().to_lowercase();
                    let top = stack.len() <= 1;
                    let flag = |name: &str| {
                        attribute(tag, name).is_some_and(|v| v.eq_ignore_ascii_case("true"))
                    };
                    let toolbar = flag("PERSONAL_TOOLBAR_FOLDER")
                        || (top
                            && [
                                "bookmarks bar",
                                "bookmarks toolbar",
                                "favorites bar",
                                "favourites bar",
                                "favorites",
                            ]
                            .contains(&lower.as_str()));
                    let unfiled = flag("UNFILED_BOOKMARKS_FOLDER")
                        || (top
                            && ["other bookmarks", "unsorted bookmarks"].contains(&lower.as_str()));
                    pending_folder = if toolbar && top {
                        // The other browser's bar becomes ours.
                        Some(BAR)
                    } else if unfiled && top {
                        Some(parent)
                    } else {
                        let added = attribute(tag, "ADD_DATE")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        self.add_folder(current, &text, added).or(Some(current))
                    };
                }
                ("A", false) => {
                    let (text, after) = element_text(rest, "A");
                    rest = after;
                    let current = stack.last().copied().unwrap_or(parent);
                    let url = attribute(tag, "HREF").unwrap_or_default();
                    let added = attribute(tag, "ADD_DATE")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let title = if text.trim().is_empty() {
                        url.clone()
                    } else {
                        text
                    };
                    if self.add(current, &title, &url, added).is_none() {
                        skipped += 1;
                    }
                }
                _ => {}
            }
        }
        skipped
    }
}

/// The text up to `</name>` (entities decoded), and what follows it.
fn element_text<'a>(rest: &'a str, name: &str) -> (String, &'a str) {
    let upper = rest.to_ascii_uppercase();
    let end = format!("</{name}>");
    match upper.find(&end) {
        Some(at) => (decode(&strip_tags(&rest[..at])), &rest[at + end.len()..]),
        None => (String::new(), rest),
    }
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in text.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

/// An attribute's value in a start tag, quoted or not, entities decoded.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let upper = tag.to_ascii_uppercase();
    let mut from = 0;
    while let Some(found) = upper[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let before_ok = at == 0 || upper.as_bytes()[at - 1].is_ascii_whitespace();
        let after = upper[from..].trim_start();
        if !before_ok || !after.starts_with('=') {
            continue;
        }
        let value_start = tag.len() - after.len() + 1;
        let value = tag[value_start..].trim_start();
        let raw = if let Some(quoted) = value.strip_prefix('"') {
            quoted.split('"').next().unwrap_or_default()
        } else if let Some(quoted) = value.strip_prefix('\'') {
            quoted.split('\'').next().unwrap_or_default()
        } else {
            value.split_whitespace().next().unwrap_or_default()
        };
        return Some(decode(raw));
    }
    None
}

/// Decode the entities bookmark files use.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/bookmarks")
            .join(name);
        std::fs::read_to_string(path).expect("fixture")
    }

    fn links(tree: &Bookmarks, folder: Id) -> Vec<(String, String)> {
        tree.walk(folder)
            .into_iter()
            .filter_map(|(_, n)| match &n.kind {
                Kind::Link(url) => Some((n.title.clone(), url.clone())),
                Kind::Folder(_) => None,
            })
            .collect()
    }

    #[test]
    fn files_from_other_browsers_import_and_round_trip() {
        for (name, bar_links, other_links, skipped) in [
            ("chrome.html", 2, 3, 0),
            ("firefox.html", 2, 3, 1),
            ("safari.html", 2, 2, 0),
        ] {
            let (tree, lost) = Bookmarks::import(&fixture(name));
            assert_eq!(links(&tree, BAR).len(), bar_links, "{name} bar");
            assert_eq!(links(&tree, OTHER).len(), other_links, "{name} other");
            assert_eq!(lost, skipped, "{name}");
            // Our export reads back to the same tree.
            let (again, lost) = Bookmarks::import(&tree.export());
            assert_eq!(lost, 0, "{name}");
            assert_eq!(links(&again, BAR), links(&tree, BAR), "{name}");
            assert_eq!(links(&again, OTHER), links(&tree, OTHER), "{name}");
        }
        // Entities and nesting survive.
        let (tree, _) = Bookmarks::import(&fixture("chrome.html"));
        let all = links(&tree, OTHER);
        assert!(
            all.iter().any(|(t, _)| t == "Rust & Friends <docs>"),
            "{all:?}"
        );
        let nested = tree
            .walk(OTHER)
            .into_iter()
            .find(|(_, n)| n.title == "Deep link")
            .map(|(depth, _)| depth);
        assert_eq!(nested, Some(2));
    }

    #[test]
    fn edits_keep_the_tree_consistent() {
        let mut tree = Bookmarks::new();
        let folder = tree.add_folder(OTHER, "Reading", 1).unwrap();
        let inner = tree.add_folder(folder, "Later", 1).unwrap();
        let a = tree.add(folder, "A", "https://a.example/", 1).unwrap();
        assert_eq!(tree.add(folder, "bad", "javascript:alert(1)", 1), None);
        assert!(!tree.move_to(folder, inner, 0), "no cycles");
        assert!(tree.move_to(a, BAR, 0));
        assert_eq!(tree.children(BAR), &[a]);
        assert!(tree.rename(a, "  Renamed\n"));
        assert_eq!(tree.get(a).unwrap().title, "Renamed");
        assert!(!tree.toggle("https://a.example/", "A", 2));
        assert_eq!(tree.find("https://a.example/"), None);
        assert!(tree.toggle("https://b.example/", "B", 2));
        assert_eq!(tree.children(BAR).len(), 1);
        assert!(tree.remove(folder));
        assert!(tree.get(inner).is_none());
        assert!(!tree.remove(BAR));
    }

    #[test]
    fn deep_nesting_is_flattened_and_survives_export() {
        // Found by the harness-parsers fuzz target: folders past the depth
        // limit vanished from the next export.
        let mut html = String::from("<DL><p>");
        for n in 0..(MAX_DEPTH + 10) {
            html.push_str(&format!(
                "<DT><H3>F{n}</H3><DL><p><DT><A HREF=\"https://{n}.example/\">L{n}</A>"
            ));
        }
        let (tree, lost) = Bookmarks::import(&html);
        assert_eq!(lost, 0);
        let all = tree.walk(OTHER).len();
        // Links past the limit join their deepest kept folder.
        let links = tree
            .walk(OTHER)
            .iter()
            .filter(|(_, n)| matches!(n.kind, Kind::Link(_)))
            .count();
        assert!(links >= MAX_DEPTH - 1, "{links}");
        let (again, lost) = Bookmarks::import(&tree.export());
        assert_eq!(lost, 0);
        assert_eq!(again.walk(OTHER).len(), all);
        assert!(tree.walk(OTHER).iter().all(|(depth, _)| *depth < MAX_DEPTH));
    }
}
