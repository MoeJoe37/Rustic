//! The blob URL store (FileAPI §8): `URL.createObjectURL()`,
//! `URL.revokeObjectURL()` and the `blob:` scheme fetch.
//!
//! Entries belong to the page and live until revoked or until the page
//! goes away. A URL is `blob:` + the page origin + `/` + a random UUID.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;

use rustic_js::runtime::{Agent, JsResult, Value};
use rustic_url::Url;

use super::blob::{self, Data};
use super::fetch::{ScriptResponse, page_origin};
use super::media;
use super::{required_arg, with_page};
use crate::webidl::to_usv_string;

/// Entries one page may hold; `createObjectURL` past it is a `TypeError`.
const MAX_ENTRIES: usize = 65_536;

/// An object registered in the page's blob URL store.
#[derive(Clone, Debug)]
enum BlobEntry {
    Blob(Rc<Data>),
    MediaSource,
}

/// The page's blob URL store, keyed by the URL serialized without its
/// fragment.
#[derive(Debug, Default)]
pub(super) struct BlobUrls {
    entries: RefCell<HashMap<String, BlobEntry>>,
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blob")
            .field("size", &self.bytes.len())
            .field("type", &self.media_type)
            .finish()
    }
}

/// A random version 4 UUID from the process's hash keys (seeded by the
/// OS) and a counter.
fn uuid() -> String {
    let state = std::collections::hash_map::RandomState::new();
    let mut words = [0u64; 2];
    for (index, word) in words.iter_mut().enumerate() {
        let mut hasher = state.build_hasher();
        hasher.write_usize(index);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos()),
        );
        *word = hasher.finish();
    }
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&words[0].to_le_bytes());
    bytes[8..].copy_from_slice(&words[1].to_le_bytes());
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// `URL.createObjectURL(obj)`.
pub(super) fn create(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let object = required_arg(agent, args, 0)?;
    let entry = if let Some(data) = blob::find(agent, object) {
        BlobEntry::Blob(data)
    } else if media::is_media_source(agent, object) {
        BlobEntry::MediaSource
    } else {
        return agent.type_error("createObjectURL needs a Blob or MediaSource");
    };
    let origin = page_origin(agent)?;
    let url = format!("blob:{origin}/{}", uuid());
    let stored = with_page(agent, |_, page| {
        let mut entries = page.blob_urls.entries.borrow_mut();
        if entries.len() >= MAX_ENTRIES {
            return Ok(false);
        }
        entries.insert(url.clone(), entry);
        Ok(true)
    })?;
    if !stored {
        return agent.type_error("too many blob URLs");
    }
    agent.string(&url)
}

/// `URL.revokeObjectURL(url)`: removes an entry of this origin.
pub(super) fn revoke(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let input = required_arg(agent, args, 0)?;
    let text = to_usv_string(agent, input)?;
    let Ok(url) = Url::parse(&text, None) else {
        return Ok(Value::UNDEFINED);
    };
    if url.scheme() != "blob" {
        return Ok(Value::UNDEFINED);
    }
    let origin = page_origin(agent)?;
    if url.origin().serialize() != origin {
        return Ok(Value::UNDEFINED);
    }
    // Only the exact URL revokes: one with a fragment names no entry.
    let key = url.serialize();
    with_page(agent, |_, page| {
        page.blob_urls.entries.borrow_mut().remove(&key);
        Ok(Value::UNDEFINED)
    })
}

fn key(url: &Url) -> String {
    let serialized = url.serialize();
    match serialized.split_once('#') {
        Some((before, _)) => before.to_owned(),
        None => serialized,
    }
}

/// The Fetch "scheme fetch" steps for `blob:` (GET only, no ranges): the
/// response, or `None` for a network error. The entry is resolved when the
/// fetch starts, not when a `Request` is made (TD-260).
pub(super) fn fetch(
    agent: &mut Agent,
    url: &Url,
    method: &str,
) -> JsResult<Option<ScriptResponse>> {
    if method != "GET" {
        return Ok(None);
    }
    let key = key(url);
    let Some(BlobEntry::Blob(data)) = with_page(agent, |_, page| {
        Ok(page.blob_urls.entries.borrow().get(&key).cloned())
    })?
    else {
        return Ok(None);
    };
    let mut headers = vec![(
        "content-length".to_owned(),
        data.bytes.len().to_string().into_bytes(),
    )];
    headers.push((
        "content-type".to_owned(),
        data.media_type.clone().into_bytes(),
    ));
    Ok(Some(ScriptResponse {
        kind: "basic",
        url: Some(url.clone()),
        redirected: false,
        status: 200,
        status_text: b"OK".to_vec(),
        headers,
        body: data.bytes.clone(),
        reader: None,
    }))
}
