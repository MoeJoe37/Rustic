//! Site permissions (HAR-05): decisions per origin, the one prompt on
//! screen, embargo after repeated dismissals, defaults from settings,
//! auto-revocation of grants a site stopped using, and the text form the
//! profile keeps.
//!
//! The rules a page cannot bend: only an eligible origin (a secure,
//! non-opaque one; the broker decides) may ask, only with transient user
//! activation, one prompt at a time, three dismissals embargo the origin
//! for that permission, a prompt dies with its document, and its buttons
//! ignore clicks for [`INPUT_PROTECTION`] after it appears.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a new prompt ignores clicks on its buttons.
pub const INPUT_PROTECTION: Duration = Duration::from_millis(500);

/// Dismissals of the same prompt before the origin stops asking for that
/// permission (for the session).
pub const EMBARGO_DISMISSALS: u8 = 3;

/// The permission file's header line.
pub const HEADER: &str = "rustic-permissions 1";

/// Most origins with stored decisions.
pub const MAX_SITES: usize = 10_000;

/// Seconds in a day.
const DAY: u64 = 86_400;

/// A capability a page must ask the user for.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Permission {
    /// Notifications.
    Notifications,
    /// The device's location.
    Geolocation,
    /// The camera.
    Camera,
    /// The microphone.
    Microphone,
    /// Reading the clipboard (writing needs no prompt).
    ClipboardRead,
}

impl Permission {
    /// Every permission, in the site panel's order.
    pub const ALL: [Self; 5] = [
        Self::Camera,
        Self::Microphone,
        Self::Geolocation,
        Self::Notifications,
        Self::ClipboardRead,
    ];

    /// What the prompt says the site wants to do.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Notifications => "show notifications",
            Self::Geolocation => "know your location",
            Self::Camera => "use your camera",
            Self::Microphone => "use your microphone",
            Self::ClipboardRead => "see text and images copied to the clipboard",
        }
    }

    /// The name the site panel shows.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Notifications => "Notifications",
            Self::Geolocation => "Location",
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::ClipboardRead => "Clipboard",
        }
    }

    /// The word in the permission file.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Notifications => "notifications",
            Self::Geolocation => "geolocation",
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::ClipboardRead => "clipboard-read",
        }
    }

    /// The settings key holding the default, if the permission has one.
    pub const fn setting(self) -> Option<&'static str> {
        match self {
            Self::Notifications => Some("permissions.notifications"),
            Self::Geolocation => Some("permissions.location"),
            Self::Camera => Some("permissions.camera"),
            Self::Microphone => Some("permissions.microphone"),
            Self::ClipboardRead => None,
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.key() == key)
    }
}

/// What a site gets for a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Allowed.
    Granted,
    /// Refused.
    Denied,
    /// A prompt is now on screen; the answer comes later.
    Prompt,
}

/// What the user did with a prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    /// Allow (kept for the site).
    Allow,
    /// Block (kept for the site).
    Block,
    /// Closed without answering (counts towards the embargo).
    Dismiss,
}

/// The default for a permission, from settings: ask, ask without a prompt
/// (the request is quietly refused until the user allows it in the site
/// panel), or block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rule {
    /// Ask with a prompt.
    Ask,
    /// Refuse quietly.
    Quiet,
    /// Refuse.
    Block,
}

impl Rule {
    /// The default a settings word names (`ask`, `quiet`, `block`).
    pub fn from_setting(word: &str) -> Self {
        match word {
            "block" => Self::Block,
            "quiet" => Self::Quiet,
            _ => Self::Ask,
        }
    }
}

/// A page's request for a permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request<'a> {
    /// The asking document's origin, serialized.
    pub origin: &'a str,
    /// What it asks for.
    pub permission: Permission,
    /// Whether the origin may ask at all (secure and not opaque).
    pub eligible: bool,
    /// Whether the page has transient user activation.
    pub activation: bool,
    /// The settings' rule for this permission.
    pub rule: Rule,
}

/// The prompt on screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pending {
    origin: String,
    permission: Permission,
    shown: Instant,
}

impl Pending {
    /// The origin that asked, serialized.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// What it asked for.
    pub fn permission(&self) -> Permission {
        self.permission
    }
}

/// A kept decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grant {
    /// Allowed or blocked.
    pub granted: bool,
    /// When the site last used (or was given) it, in seconds since the
    /// Unix epoch.
    pub used: u64,
}

/// The browser's permission decisions.
#[derive(Clone, Debug, Default)]
pub struct Permissions {
    decided: BTreeMap<(String, Permission), Grant>,
    dismissed: BTreeMap<(String, Permission), u8>,
    pending: Option<Pending>,
}

impl Permissions {
    /// The prompt on screen.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// A page asks (see [`Request`]); `now` is the monotonic clock and
    /// `epoch` the wall clock in seconds.
    pub fn request(&mut self, request: Request<'_>, now: Instant, epoch: u64) -> Decision {
        let Request {
            origin,
            permission,
            eligible,
            activation,
            rule: default,
        } = request;
        if !eligible {
            return Decision::Denied;
        }
        let key = (origin.to_owned(), permission);
        if let Some(grant) = self.decided.get_mut(&key) {
            grant.used = grant.used.max(epoch);
            return if grant.granted {
                Decision::Granted
            } else {
                Decision::Denied
            };
        }
        if default != Rule::Ask
            || self.dismissed.get(&key).copied().unwrap_or(0) >= EMBARGO_DISMISSALS
            || !activation
            || self.pending.is_some()
        {
            return Decision::Denied;
        }
        self.pending = Some(Pending {
            origin: origin.to_owned(),
            permission,
            shown: now,
        });
        Decision::Prompt
    }

    /// The user answered the prompt. Allow and Block are ignored while
    /// the prompt is younger than [`INPUT_PROTECTION`]. Returns what was
    /// decided, or `None` when nothing changed.
    pub fn answer(
        &mut self,
        answer: Answer,
        now: Instant,
        epoch: u64,
    ) -> Option<(String, Permission, Decision)> {
        let pending = self.pending.as_ref()?;
        if answer != Answer::Dismiss
            && now.saturating_duration_since(pending.shown) < INPUT_PROTECTION
        {
            return None;
        }
        let pending = self.pending.take()?;
        let key = (pending.origin.clone(), pending.permission);
        let decision = match answer {
            Answer::Allow | Answer::Block => {
                let granted = answer == Answer::Allow;
                if self.decided.len() < MAX_SITES * Permission::ALL.len() {
                    self.decided.insert(
                        key,
                        Grant {
                            granted,
                            used: epoch,
                        },
                    );
                }
                if granted {
                    Decision::Granted
                } else {
                    Decision::Denied
                }
            }
            Answer::Dismiss => {
                let count = self.dismissed.entry(key).or_insert(0);
                *count = count.saturating_add(1);
                Decision::Denied
            }
        };
        Some((pending.origin, pending.permission, decision))
    }

    /// The document changed: a prompt on screen is dismissed.
    pub fn navigated(&mut self, now: Instant) {
        if self.pending.is_some() {
            let _ = self.answer(Answer::Dismiss, now, 0);
        }
    }

    /// What the site panel lists for `origin`: every decision kept.
    pub fn site(&self, origin: &str) -> Vec<(Permission, bool)> {
        Permission::ALL
            .into_iter()
            .filter_map(|p| {
                self.decided
                    .get(&(origin.to_owned(), p))
                    .map(|grant| (p, grant.granted))
            })
            .collect()
    }

    /// Forget a decision (and its embargo): the site asks again. Returns
    /// whether there was one.
    pub fn reset(&mut self, origin: &str, permission: Permission) -> bool {
        let key = (origin.to_owned(), permission);
        self.dismissed.remove(&key);
        self.decided.remove(&key).is_some()
    }

    /// Revoke grants not used for `days` days (0 never revokes); blocks
    /// stay. Returns what was revoked.
    pub fn auto_revoke(&mut self, epoch: u64, days: u64) -> Vec<(String, Permission)> {
        if days == 0 {
            return Vec::new();
        }
        let limit = days.saturating_mul(DAY);
        let stale: Vec<(String, Permission)> = self
            .decided
            .iter()
            .filter(|(_, grant)| grant.granted && epoch.saturating_sub(grant.used) > limit)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &stale {
            self.decided.remove(key);
        }
        stale
    }

    /// The kept decisions as text (embargoes and the prompt are not kept).
    pub fn to_text(&self) -> String {
        let mut out = String::from(HEADER);
        out.push('\n');
        for ((origin, permission), grant) in &self.decided {
            out.push_str(&format!(
                "{origin} {} {} {}\n",
                permission.key(),
                if grant.granted { "allow" } else { "block" },
                grant.used
            ));
        }
        out
    }

    /// Reads kept decisions. Loading is total: a wrong header gives none,
    /// and a damaged line is skipped; returns how many lines were skipped.
    pub fn from_text(text: &str) -> (Self, usize) {
        let mut store = Self::default();
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(HEADER) {
            return (store, usize::from(!text.is_empty()));
        }
        let mut skipped = 0;
        for line in lines {
            if line.trim().is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split(' ').collect();
            let parsed = match fields.as_slice() {
                [origin, permission, verdict, used]
                    if !origin.is_empty()
                        && origin.chars().all(|c| c.is_ascii_graphic())
                        && origin.len() <= 2048 =>
                {
                    let permission = Permission::from_key(permission);
                    let granted = match *verdict {
                        "allow" => Some(true),
                        "block" => Some(false),
                        _ => None,
                    };
                    let used = used.parse::<u64>().ok();
                    permission.zip(granted).zip(used).map(|((p, g), u)| {
                        (
                            (origin.to_string(), p),
                            Grant {
                                granted: g,
                                used: u,
                            },
                        )
                    })
                }
                _ => None,
            };
            match parsed {
                Some((key, grant)) if store.decided.len() < MAX_SITES * Permission::ALL.len() => {
                    store.decided.insert(key, grant);
                }
                _ => skipped += 1,
            }
        }
        (store, skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "https://maps.example";

    fn ask(store: &mut Permissions, now: Instant) -> Decision {
        store.request(
            Request {
                origin: SITE,
                permission: Permission::Geolocation,
                eligible: true,
                activation: true,
                rule: Rule::Ask,
            },
            now,
            1000,
        )
    }

    #[test]
    fn a_prompt_needs_eligibility_activation_and_no_other_prompt() {
        let now = Instant::now();
        let mut store = Permissions::default();
        assert_eq!(
            store.request(
                Request {
                    origin: SITE,
                    permission: Permission::Camera,
                    eligible: false,
                    activation: true,
                    rule: Rule::Ask
                },
                now,
                0
            ),
            Decision::Denied
        );
        assert_eq!(
            store.request(
                Request {
                    origin: SITE,
                    permission: Permission::Camera,
                    eligible: true,
                    activation: false,
                    rule: Rule::Ask
                },
                now,
                0
            ),
            Decision::Denied
        );
        assert_eq!(ask(&mut store, now), Decision::Prompt);
        assert_eq!(
            store.request(
                Request {
                    origin: SITE,
                    permission: Permission::Camera,
                    eligible: true,
                    activation: true,
                    rule: Rule::Ask
                },
                now,
                0
            ),
            Decision::Denied
        );
        // Input protection: an early Allow does nothing.
        assert_eq!(store.answer(Answer::Allow, now, 1000), None);
        let later = now + INPUT_PROTECTION;
        assert_eq!(
            store.answer(Answer::Allow, later, 1000),
            Some((SITE.to_owned(), Permission::Geolocation, Decision::Granted))
        );
        assert_eq!(ask(&mut store, later), Decision::Granted);
    }

    #[test]
    fn three_dismissals_embargo_and_defaults_refuse_without_a_prompt() {
        let now = Instant::now();
        let mut store = Permissions::default();
        for _ in 0..EMBARGO_DISMISSALS {
            assert_eq!(ask(&mut store, now), Decision::Prompt);
            store.navigated(now);
        }
        assert_eq!(ask(&mut store, now), Decision::Denied);
        assert!(store.pending().is_none());
        // Reset lifts the embargo.
        store.reset(SITE, Permission::Geolocation);
        assert_eq!(ask(&mut store, now), Decision::Prompt);
        let mut quiet = Permissions::default();
        for default in [Rule::Quiet, Rule::Block] {
            assert_eq!(
                quiet.request(
                    Request {
                        origin: SITE,
                        permission: Permission::Camera,
                        eligible: true,
                        activation: true,
                        rule: default
                    },
                    now,
                    0
                ),
                Decision::Denied
            );
            assert!(quiet.pending().is_none());
        }
    }

    #[test]
    fn unused_grants_are_revoked_and_blocks_stay() {
        let now = Instant::now();
        let later = now + INPUT_PROTECTION;
        let mut store = Permissions::default();
        let day = 86_400;
        assert_eq!(
            store.request(
                Request {
                    origin: SITE,
                    permission: Permission::Camera,
                    eligible: true,
                    activation: true,
                    rule: Rule::Ask
                },
                now,
                0
            ),
            Decision::Prompt
        );
        store.answer(Answer::Allow, later, 10 * day);
        assert_eq!(
            store.request(
                Request {
                    origin: "https://b.example",
                    permission: Permission::Camera,
                    eligible: true,
                    activation: true,
                    rule: Rule::Ask
                },
                now,
                0
            ),
            Decision::Prompt
        );
        store.answer(Answer::Block, later, 10 * day);
        // Used again on day 50: not stale at day 100 with 90 days.
        store.request(
            Request {
                origin: SITE,
                permission: Permission::Camera,
                eligible: true,
                activation: true,
                rule: Rule::Ask,
            },
            now,
            50 * day,
        );
        assert!(store.auto_revoke(100 * day, 90).is_empty());
        assert_eq!(
            store.auto_revoke(141 * day, 90),
            vec![(SITE.to_owned(), Permission::Camera)]
        );
        assert_eq!(store.site(SITE), Vec::new());
        assert_eq!(
            store.site("https://b.example"),
            vec![(Permission::Camera, false)]
        );
        assert!(store.auto_revoke(10_000 * day, 0).is_empty());
    }

    #[test]
    fn decisions_round_trip_and_damage_is_skipped() {
        let now = Instant::now();
        let mut store = Permissions::default();
        ask(&mut store, now);
        store.answer(Answer::Allow, now + INPUT_PROTECTION, 77);
        let text = store.to_text();
        let (back, skipped) = Permissions::from_text(&text);
        assert_eq!(skipped, 0);
        assert_eq!(back.site(SITE), vec![(Permission::Geolocation, true)]);
        let damaged =
            format!("{text}junk line\n{SITE} camera maybe 3\n{SITE} microphone block 9\n");
        let (back, skipped) = Permissions::from_text(&damaged);
        assert_eq!(skipped, 2);
        assert_eq!(back.site(SITE).len(), 2);
        assert_eq!(Permissions::from_text("not a header").1, 1);
    }
}
