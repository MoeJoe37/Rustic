//! Multiple user profiles with isolated data directories (`features.profiles`).
//!
//! Each profile owns an isolated subdirectory (`profiles/<dir_name>/`) holding
//! its own cookies, history, bookmarks, downloads, passwords, autofill,
//! settings, and site storage. Deleting the last profile is forbidden, and
//! directory names are strictly sanitized against path traversal.

/// Header line of the serialized profile registry file.
pub const PROFILES_HEADER: &str = "rustic-profiles 1";
/// Maximum number of profiles in one browser installation.
pub const MAX_PROFILES: usize = 64;

/// Metadata describing one user profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileMeta {
    /// Stable profile identifier (e.g. `"default"`, `"profile-2"`).
    pub id: String,
    /// User-visible display name (e.g. `"Personal"`, `"Work"`).
    pub name: String,
    /// Sanitized subdirectory name under the profile root.
    pub directory: String,
    /// Accent theme color hex string (e.g. `"#d96226"`).
    pub color: String,
    /// Avatar icon identifier.
    pub avatar: String,
    /// Unix creation timestamp.
    pub created_unix: u64,
    /// Unix last-used timestamp.
    pub last_used_unix: u64,
}

/// Isolated file paths belonging to a single user profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfilePaths {
    /// Root directory for this profile.
    pub root: String,
    /// Settings file path.
    pub settings: String,
    /// History file path.
    pub history: String,
    /// Bookmarks file path.
    pub bookmarks: String,
    /// Downloads file path.
    pub downloads: String,
    /// Encrypted password vault path.
    pub passwords: String,
    /// Autofill store path.
    pub autofill: String,
    /// Cookies database path.
    pub cookies: String,
    /// Origin storage directory.
    pub storage_dir: String,
}

impl ProfileMeta {
    /// Resolve all isolated storage paths under `base_dir` for this profile.
    pub fn paths(&self, base_dir: &str) -> ProfilePaths {
        let base = base_dir.trim_end_matches('/');
        let root = format!("{base}/profiles/{}", self.directory);
        ProfilePaths {
            settings: format!("{root}/settings.txt"),
            history: format!("{root}/history.txt"),
            bookmarks: format!("{root}/bookmarks.txt"),
            downloads: format!("{root}/downloads.txt"),
            passwords: format!("{root}/passwords.vault"),
            autofill: format!("{root}/autofill.txt"),
            cookies: format!("{root}/cookies.bin"),
            storage_dir: format!("{root}/storage"),
            root,
        }
    }
}

/// Multi-profile registry managing active selection, creation, renaming,
/// deletion, and serialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileRegistry {
    active_id: String,
    next_seq: u32,
    profiles: Vec<ProfileMeta>,
}

impl Default for ProfileRegistry {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ProfileRegistry {
    /// Initialize a registry with a single default profile.
    pub fn new(now: u64) -> Self {
        Self {
            active_id: "default".to_owned(),
            next_seq: 2,
            profiles: vec![ProfileMeta {
                id: "default".to_owned(),
                name: "Default".to_owned(),
                directory: "default".to_owned(),
                color: "#d96226".to_owned(),
                avatar: "compass".to_owned(),
                created_unix: now,
                last_used_unix: now,
            }],
        }
    }

    /// All registered profiles.
    pub fn list(&self) -> &[ProfileMeta] {
        &self.profiles
    }

    /// Currently active profile.
    pub fn active(&self) -> &ProfileMeta {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_id)
            .unwrap_or(&self.profiles[0])
    }

    /// Look up a profile by ID.
    pub fn get(&self, id: &str) -> Option<&ProfileMeta> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Create a new isolated profile, returning its metadata.
    pub fn create(
        &mut self,
        name: &str,
        color: &str,
        avatar: &str,
        now: u64,
    ) -> Result<ProfileMeta, &'static str> {
        if self.profiles.len() >= MAX_PROFILES {
            return Err("maximum number of user profiles reached");
        }
        let clean_name = sanitize_label(name);
        if clean_name.is_empty() {
            return Err("profile name cannot be empty");
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let id = format!("profile-{seq}");
        let directory = sanitize_dir_slug(&clean_name, seq);
        let meta = ProfileMeta {
            id,
            name: clean_name,
            directory,
            color: sanitize_color(color),
            avatar: sanitize_label(avatar),
            created_unix: now,
            last_used_unix: now,
        };
        self.profiles.push(meta.clone());
        Ok(meta)
    }

    /// Switch the active profile by ID, updating its `last_used_unix`.
    pub fn switch_to(&mut self, id: &str, now: u64) -> Result<&ProfileMeta, &'static str> {
        let idx = self
            .profiles
            .iter()
            .position(|p| p.id == id)
            .ok_or("unknown profile id")?;
        self.active_id = id.to_owned();
        self.profiles[idx].last_used_unix = now;
        Ok(&self.profiles[idx])
    }

    /// Rename an existing profile.
    pub fn rename(&mut self, id: &str, new_name: &str) -> Result<(), &'static str> {
        let clean_name = sanitize_label(new_name);
        if clean_name.is_empty() {
            return Err("profile name cannot be empty");
        }
        let profile = self
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or("unknown profile id")?;
        profile.name = clean_name;
        Ok(())
    }

    /// Delete a profile. Refuses to delete the last remaining profile. If the
    /// active profile is deleted, switches to the first remaining profile.
    pub fn delete(&mut self, id: &str) -> Result<ProfileMeta, &'static str> {
        if self.profiles.len() <= 1 {
            return Err("cannot delete the last remaining user profile");
        }
        let idx = self
            .profiles
            .iter()
            .position(|p| p.id == id)
            .ok_or("unknown profile id")?;
        let removed = self.profiles.remove(idx);
        if self.active_id == removed.id {
            self.active_id = self.profiles[0].id.clone();
        }
        Ok(removed)
    }

    /// Serialize the profile registry to a versioned text format.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "{PROFILES_HEADER}\nactive\t{}\nnext\t{}\n",
            self.active_id, self.next_seq
        );
        for p in &self.profiles {
            out.push_str(&format!(
                "profile\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                p.id, p.name, p.directory, p.color, p.avatar, p.created_unix, p.last_used_unix
            ));
        }
        out
    }

    /// Parse a serialized profile registry. Falls back to a fresh default
    /// registry if empty or corrupt.
    pub fn from_text(text: &str) -> Self {
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(PROFILES_HEADER) {
            return Self::new(0);
        }
        let mut active_id = String::new();
        let mut next_seq = 2u32;
        let mut profiles = Vec::new();
        for line in lines {
            let cols: Vec<&str> = line.split('\t').collect();
            match cols.as_slice() {
                ["active", id] => active_id = (*id).to_owned(),
                ["next", n] => {
                    if let Ok(parsed) = n.parse::<u32>() {
                        next_seq = parsed.max(2);
                    }
                }
                ["profile", id, name, dir, color, avatar, created, used]
                    if profiles.len() < MAX_PROFILES =>
                {
                    if let (Ok(c), Ok(u)) = (created.parse::<u64>(), used.parse::<u64>()) {
                        let safe_dir = sanitize_dir_slug(dir, 0);
                        if !safe_dir.is_empty() {
                            profiles.push(ProfileMeta {
                                id: sanitize_label(id),
                                name: sanitize_label(name),
                                directory: safe_dir,
                                color: sanitize_color(color),
                                avatar: sanitize_label(avatar),
                                created_unix: c,
                                last_used_unix: u,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        if profiles.is_empty() {
            return Self::new(0);
        }
        if !profiles.iter().any(|p| p.id == active_id) {
            active_id = profiles[0].id.clone();
        }
        Self {
            active_id,
            next_seq,
            profiles,
        }
    }
}

fn sanitize_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '\t')
        .take(128)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sanitize_color(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        trimmed.to_ascii_lowercase()
    } else {
        "#d96226".to_owned()
    }
}

fn sanitize_dir_slug(raw: &str, seq: u32) -> String {
    let slug: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect::<String>()
        .to_ascii_lowercase();
    if slug.is_empty() {
        format!("profile-{seq}")
    } else if seq == 0 {
        slug
    } else {
        format!("{slug}-{seq}")
    }
}
