//! The run's browser profile and the Web Storage it gives network
//! documents (NET-06).
//!
//! The profile is ephemeral unless `--profile DIR` names a persistent one
//! (locked while the run uses it, written after each scripted network
//! document) or `--private` asks for a private one, which never writes.
//! A network document's `localStorage` is keyed by its origin and its
//! top-level site (partitioned for cross-site iframes); `sessionStorage`
//! lasts for one document load. Local files have no Web Storage: their
//! origin is opaque, so the getters throw `SecurityError`.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rustic_base::EscapedText;
use rustic_engine::{QuotaExceeded, StorageHost, StorageKind};
use rustic_net::site::PublicSuffixList;
use rustic_storage::{Profile, ProfileError, Quotas, SessionStorage, StorageKey};

#[derive(Debug, Default)]
enum ProfileChoice {
    #[default]
    Ephemeral,
    Private,
    Persistent(PathBuf),
}

static CHOICE: OnceLock<ProfileChoice> = OnceLock::new();

/// The open profile, shared by every page of the run: the window's tabs
/// each keep a live page on their own thread (TD-196), and one profile
/// lock and one set of Web Storage areas serve them all.
static PROFILE: Mutex<Option<Arc<Mutex<Profile>>>> = Mutex::new(None);

/// Lock `mutex`, also after a thread panicked while holding it (the
/// profile stays consistent: each operation completes or fails whole).
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Remove `--profile DIR` and `--private` from `args`.
pub fn configure(args: Vec<OsString>) -> Result<Vec<OsString>, String> {
    let mut output = Vec::new();
    let mut choice = ProfileChoice::Ephemeral;
    let mut chosen = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            output.push(arg);
            output.extend(args);
            break;
        }
        let next = if arg == "--profile" {
            let dir = args.next().ok_or("--profile requires a directory")?;
            ProfileChoice::Persistent(PathBuf::from(dir))
        } else if arg == "--private" {
            ProfileChoice::Private
        } else {
            output.push(arg);
            continue;
        };
        if std::mem::replace(&mut chosen, true) {
            return Err("give at most one of --profile and --private".into());
        }
        choice = next;
    }
    CHOICE
        .set(choice)
        .map_err(|_| "profile options configured twice")?;
    Ok(output)
}

/// The profile's label for the browser shell: its directory's name, or
/// what kind it is.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub fn label() -> String {
    match CHOICE.get_or_init(ProfileChoice::default) {
        ProfileChoice::Ephemeral => "Temporary profile".to_owned(),
        ProfileChoice::Private => "Private".to_owned(),
        ProfileChoice::Persistent(dir) => dir.file_name().map_or_else(
            || dir.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        ),
    }
}

/// The run's profile, opened on first use.
fn profile() -> Result<Arc<Mutex<Profile>>, ProfileError> {
    {
        let mut cell = locked(&PROFILE);
        if let Some(profile) = cell.as_ref() {
            return Ok(Arc::clone(profile));
        }
        let quotas = Quotas::default();
        let profile = match CHOICE.get_or_init(ProfileChoice::default) {
            ProfileChoice::Ephemeral => Profile::ephemeral(quotas),
            ProfileChoice::Private => Profile::private(quotas),
            ProfileChoice::Persistent(dir) => {
                let (profile, recoveries) = Profile::open(dir, quotas)?;
                for recovery in recoveries {
                    eprintln!(
                        "rustic: profile: {} was unreadable ({}); moved to {}",
                        recovery.file,
                        recovery.reason,
                        EscapedText(&recovery.moved_to.to_string_lossy())
                    );
                }
                profile
            }
        };
        let profile = Arc::new(Mutex::new(profile));
        *cell = Some(Arc::clone(&profile));
        Ok(profile)
    }
}

/// The profile record holding the browser's settings (HAR-04).
const SETTINGS_RECORD: &str = "settings";

/// Where administrator policy is looked for, in order (HARNESS.md section
/// 5): `RUSTIC_POLICY_FILE` first, then the platform's machine-wide
/// location. The first file that exists is the policy.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
fn policy_locations() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(file) = std::env::var_os("RUSTIC_POLICY_FILE") {
        out.push(PathBuf::from(file));
        return out;
    }
    if cfg!(target_os = "windows") {
        if let Some(data) = std::env::var_os("ProgramData") {
            out.push(PathBuf::from(data).join("Rustic").join("policy"));
        }
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Library/Application Support/Rustic/policy"));
    } else {
        out.push(PathBuf::from("/etc/rustic/policy"));
    }
    out
}

/// Most bytes of a policy file read.
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// The settings saved in the profile with administrator policy applied,
/// and a one-line notice naming what was not applied, if anything.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_settings() -> (rustic_harness::settings::Settings, Option<String>) {
    use rustic_harness::settings::{Recovery, Settings};
    use std::io::Read as _;
    let saved = profile()
        .ok()
        .and_then(|profile| locked(&profile).record(SETTINGS_RECORD).map(<[u8]>::to_vec));
    let (mut settings, mut recovered) = match saved {
        Some(bytes) => Settings::from_text(&String::from_utf8_lossy(&bytes)),
        None => (Settings::new(), Vec::new()),
    };
    for path in policy_locations() {
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut text = String::new();
        if file
            .take(MAX_POLICY_BYTES)
            .read_to_string(&mut text)
            .is_ok()
        {
            recovered.extend(settings.apply_policy(&text));
        }
        break;
    }
    let reasons: Vec<String> = recovered
        .iter()
        .map(|recovery| match recovery {
            Recovery::Header(_) => "a damaged settings file".to_owned(),
            Recovery::Malformed(line) => format!("line {line}"),
            Recovery::UnknownKey(_, key) => key.clone(),
            Recovery::InvalidValue(_, key, why) => format!("{key} ({why})"),
            Recovery::Duplicate(_, key) => format!("{key} (repeated)"),
        })
        .collect();
    let notice =
        (!reasons.is_empty()).then(|| format!("Some settings were reset: {}", reasons.join(", ")));
    (settings, notice)
}

/// Keep the user's settings in the profile, then flush it (an ephemeral
/// or private profile keeps them for this run only).
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_settings(
    settings: &rustic_harness::settings::Settings,
) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(SETTINGS_RECORD, settings.to_text().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the settings are over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding per-site zoom (HAR-10).
const ZOOM_RECORD: &str = "zoom";

/// The saved per-site zoom.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_zoom() -> rustic_harness::session::SiteZoom {
    let saved = profile()
        .ok()
        .and_then(|profile| locked(&profile).record(ZOOM_RECORD).map(<[u8]>::to_vec));
    saved.map_or_else(rustic_harness::session::SiteZoom::default, |bytes| {
        rustic_harness::session::SiteZoom::from_text(&String::from_utf8_lossy(&bytes))
    })
}

/// Keep the per-site zoom in the profile, then flush it.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_zoom(zoom: &rustic_harness::session::SiteZoom) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(ZOOM_RECORD, zoom.to_text().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the site zoom is over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding the window's session (HAR-09).
const SESSION_RECORD: &str = "session";

/// Whether this run's profile is private (it never writes).
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn is_private() -> bool {
    matches!(
        CHOICE.get_or_init(ProfileChoice::default),
        ProfileChoice::Private
    )
}

/// The saved session's text, if there is one.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_session() -> Option<String> {
    let profile = profile().ok()?;
    let bytes = locked(&profile)
        .record(SESSION_RECORD)
        .map(<[u8]>::to_vec)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Keep the session in the profile and flush it at once, so a crash or a
/// killed process restores the tabs as they were.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_session(text: &str) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(SESSION_RECORD, text.as_bytes().to_vec())
        .is_err()
    {
        eprintln!("rustic: profile: the session is over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding the download list (HAR-08).
const DOWNLOADS_RECORD: &str = "downloads";

/// The saved download list.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_downloads() -> rustic_harness::downloads::Downloads {
    let saved = profile().ok().and_then(|profile| {
        locked(&profile)
            .record(DOWNLOADS_RECORD)
            .map(<[u8]>::to_vec)
    });
    saved.map_or_else(rustic_harness::downloads::Downloads::new, |bytes| {
        rustic_harness::downloads::Downloads::from_text(&String::from_utf8_lossy(&bytes)).0
    })
}

/// Keep the download list in the profile, then flush it.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_downloads(
    downloads: &rustic_harness::downloads::Downloads,
) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(DOWNLOADS_RECORD, downloads.to_text().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the download list is over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding the bookmarks, as a Netscape bookmark
/// file (HAR-07).
const BOOKMARKS_RECORD: &str = "bookmarks";

/// The saved bookmarks (the two empty roots for a new profile).
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_bookmarks() -> rustic_harness::bookmarks::Bookmarks {
    let saved = profile().ok().and_then(|profile| {
        locked(&profile)
            .record(BOOKMARKS_RECORD)
            .map(<[u8]>::to_vec)
    });
    saved.map_or_else(rustic_harness::bookmarks::Bookmarks::new, |bytes| {
        rustic_harness::bookmarks::Bookmarks::import(&String::from_utf8_lossy(&bytes)).0
    })
}

/// Keep the bookmarks in the profile, then flush it.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_bookmarks(
    bookmarks: &rustic_harness::bookmarks::Bookmarks,
) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(BOOKMARKS_RECORD, bookmarks.export().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the bookmarks are over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding the browsing history (HAR-06).
const HISTORY_RECORD: &str = "history";

/// The saved browsing history (empty for a new or private profile).
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_history() -> rustic_harness::history::History {
    let saved = profile()
        .ok()
        .and_then(|profile| locked(&profile).record(HISTORY_RECORD).map(<[u8]>::to_vec));
    saved.map_or_else(rustic_harness::history::History::new, |bytes| {
        let (history, skipped) =
            rustic_harness::history::History::from_text(&String::from_utf8_lossy(&bytes));
        if skipped > 0 {
            eprintln!("rustic: profile: {skipped} damaged history lines were dropped");
        }
        history
    })
}

/// Keep the browsing history in the profile, then flush it. A private
/// profile never writes.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_history(history: &rustic_harness::history::History) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(HISTORY_RECORD, history.to_text().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the history is over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding site permission decisions (HAR-05).
const PERMISSIONS_RECORD: &str = "permissions";

/// The saved site permission decisions (none for a new profile).
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn load_permissions() -> rustic_harness::permissions::Permissions {
    let saved = profile().ok().and_then(|profile| {
        locked(&profile)
            .record(PERMISSIONS_RECORD)
            .map(<[u8]>::to_vec)
    });
    saved.map_or_else(rustic_harness::permissions::Permissions::default, |bytes| {
        let (store, skipped) =
            rustic_harness::permissions::Permissions::from_text(&String::from_utf8_lossy(&bytes));
        if skipped > 0 {
            eprintln!("rustic: profile: {skipped} damaged site permission lines were dropped");
        }
        store
    })
}

/// Keep the site permission decisions in the profile, then flush it.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn save_permissions(
    store: &rustic_harness::permissions::Permissions,
) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile)
        .set_record(PERMISSIONS_RECORD, store.to_text().into_bytes())
        .is_err()
    {
        eprintln!("rustic: profile: the site permissions are over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding the cookie jar's persistent cookies.
const COOKIE_RECORD: &str = "cookies";

/// The saved persistent cookies, if any.
pub(crate) fn saved_cookies() -> Result<Option<Vec<u8>>, ProfileError> {
    let profile = profile()?;
    let saved = locked(&profile).record(COOKIE_RECORD).map(<[u8]>::to_vec);
    Ok(saved)
}

/// Keep the jar's persistent cookies in the profile, then flush it.
pub(crate) fn save_cookies(bytes: Vec<u8>) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile).set_record(COOKIE_RECORD, bytes).is_err() {
        eprintln!("rustic: profile: the cookie jar is over the profile quota; not saved");
    }
    flush()
}

/// The profile record holding cached HTTP/3 `Alt-Svc` alternatives (TD-262).
const ALT_SVC_RECORD: &str = "alt_svc";

/// The saved `Alt-Svc` persistence snapshot, if any.
pub(crate) fn saved_alt_svc() -> Result<Option<Vec<u8>>, ProfileError> {
    let profile = profile()?;
    let saved = locked(&profile).record(ALT_SVC_RECORD).map(<[u8]>::to_vec);
    Ok(saved)
}

/// Keep the `Alt-Svc` cache snapshot in the profile, then flush it (TD-262).
pub(crate) fn save_alt_svc(bytes: Vec<u8>) -> Result<(), ProfileError> {
    let profile = profile()?;
    if locked(&profile).set_record(ALT_SVC_RECORD, bytes).is_err() {
        eprintln!("rustic: profile: the Alt-Svc cache is over the profile quota; not saved");
    }
    flush()
}

/// Close the run's profile: once no page holds it, its lock is released.
/// A later use opens it again.
pub fn close() {
    let profile = locked(&PROFILE).take();
    drop(profile);
}

/// Write the profile's changes, if it is persistent.
pub fn flush() -> Result<(), ProfileError> {
    let profile = locked(&PROFILE).clone();
    match profile {
        Some(profile) => locked(&profile).flush(),
        None => Ok(()),
    }
}

/// Partitioned storage key for `origin` under `top_level_site`, or `None` when opaque.
pub(crate) fn storage_key_for_origin(
    origin: &rustic_url::Origin,
    top_level_site: Option<&rustic_net::site::Site>,
) -> Option<StorageKey> {
    let site = match top_level_site {
        Some(site) => site.serialize(),
        None => PublicSuffixList::bundled().site(origin).serialize(),
    };
    StorageKey::new(&origin.serialize(), &site).ok()
}

/// The Web Storage host for a document with `origin` embedded under
/// `top_level_site` (or its own site when `top_level_site` is `None`), or
/// `None` when the origin or top-level site is opaque.
pub(crate) fn host_for_partition(
    origin: &rustic_url::Origin,
    top_level_site: Option<&rustic_net::site::Site>,
) -> Result<Option<Rc<dyn StorageHost>>, ProfileError> {
    let Some(key) = storage_key_for_origin(origin, top_level_site) else {
        return Ok(None);
    };
    let profile = profile()?;
    let quotas = locked(&profile).quotas();
    Ok(Some(Rc::new(DocumentStorage {
        profile,
        session: RefCell::new(SessionStorage::new(quotas)),
        key,
    })))
}

/// One document's view of its local and session storage.
#[derive(Debug)]
struct DocumentStorage {
    profile: Arc<Mutex<Profile>>,
    session: RefCell<SessionStorage>,
    key: StorageKey,
}

impl DocumentStorage {
    fn read<T>(
        &self,
        kind: StorageKind,
        f: impl FnOnce(&rustic_storage::StorageArea) -> T,
    ) -> Option<T> {
        match kind {
            StorageKind::Local => locked(&self.profile).local_storage(&self.key).map(f),
            StorageKind::Session => self.session.borrow().area(&self.key).map(f),
        }
    }
}

impl StorageHost for DocumentStorage {
    fn length(&self, kind: StorageKind) -> u32 {
        self.read(kind, |area| u32::try_from(area.len()).unwrap_or(u32::MAX))
            .unwrap_or(0)
    }

    fn key(&self, kind: StorageKind, index: u32) -> Option<Vec<u16>> {
        self.read(kind, |area| area.key(index as usize).map(<[u16]>::to_vec))
            .flatten()
    }

    fn get(&self, kind: StorageKind, key: &[u16]) -> Option<Vec<u16>> {
        self.read(kind, |area| area.get(key).map(<[u16]>::to_vec))
            .flatten()
    }

    fn set(&self, kind: StorageKind, key: &[u16], value: &[u16]) -> Result<(), QuotaExceeded> {
        let result = match kind {
            StorageKind::Local => locked(&self.profile).set_local(&self.key, key, value),
            StorageKind::Session => self.session.borrow_mut().set(&self.key, key, value),
        };
        result.map(|_| ()).map_err(|_| QuotaExceeded)
    }

    fn remove(&self, kind: StorageKind, key: &[u16]) {
        match kind {
            StorageKind::Local => {
                locked(&self.profile).remove_local(&self.key, key);
            }
            StorageKind::Session => {
                self.session.borrow_mut().remove(&self.key, key);
            }
        }
    }

    fn clear(&self, kind: StorageKind) {
        match kind {
            StorageKind::Local => {
                locked(&self.profile).clear_local(&self.key);
            }
            StorageKind::Session => {
                self.session.borrow_mut().clear(&self.key);
            }
        }
    }

    fn keys(&self, kind: StorageKind) -> Vec<Vec<u16>> {
        self.read(kind, |area| area.keys().map(<[u16]>::to_vec).collect())
            .unwrap_or_default()
    }
}
