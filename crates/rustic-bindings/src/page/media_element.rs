//! WHATWG HTML §4.8.11 `HTMLMediaElement`, `HTMLVideoElement`, `HTMLAudioElement`,
//! and the `Audio` constructor.
//!
//! Wires `<video>` and `<audio>` playback state (`play`, `pause`, `load`,
//! `canPlayType`, `currentTime`, `duration`, `paused`, `ended`, `volume`,
//! `muted`, `playbackRate`, `readyState`, `networkState`, `src`, `srcObject`,
//! `buffered`, `autoplay`, `controls`, `loop`, `preload`, `videoWidth`,
//! `videoHeight`, `poster`, `playsInline`) and dispatches standard
//! `HTMLMediaElement` lifecycle events (`loadstart`, `loadedmetadata`,
//! `canplay`, `play`, `playing`, `pause`, `seeking`, `seeked`, `timeupdate`,
//! `volumechange`, `ended`).

use std::cell::RefCell;
use std::collections::HashMap;

use rustic_dom::{DomString, NodeId, NodeKind, QualifiedName};
use rustic_js::runtime::{
    Agent, ErrorKind, JsResult, NativeFn, ObjectId, PropertyDescriptor, Value,
};

use super::events::{define_method, fire_plain};
use super::traversal::{node_of, read_doc, wrap_node};
use super::{prototype, with_mut_tree, with_page};

const HTML_MEDIA_ELEMENT: &str = "HTMLMediaElement";
const HTML_VIDEO_ELEMENT: &str = "HTMLVideoElement";
const HTML_AUDIO_ELEMENT: &str = "HTMLAudioElement";

const HAVE_NOTHING: f64 = 0.0;
const HAVE_METADATA: f64 = 1.0;
const HAVE_CURRENT_DATA: f64 = 2.0;
const HAVE_FUTURE_DATA: f64 = 3.0;
const HAVE_ENOUGH_DATA: f64 = 4.0;

const NETWORK_EMPTY: f64 = 0.0;
const NETWORK_IDLE: f64 = 1.0;
const NETWORK_LOADING: f64 = 2.0;
const NETWORK_NO_SOURCE: f64 = 3.0;

/// Per-`<video>` / `<audio>` element playback state.
#[derive(Clone, Debug)]
pub(super) struct MediaElementData {
    paused: bool,
    ended: bool,
    current_time: f64,
    duration: f64,
    volume: f64,
    muted: bool,
    playback_rate: f64,
    default_playback_rate: f64,
    ready_state: f64,
    network_state: f64,
    current_src: String,
    src_object: Option<Value>,
    video_width: u32,
    video_height: u32,
}

impl Default for MediaElementData {
    fn default() -> Self {
        Self {
            paused: true,
            ended: false,
            current_time: 0.0,
            duration: f64::NAN,
            volume: 1.0,
            muted: false,
            playback_rate: 1.0,
            default_playback_rate: 1.0,
            ready_state: HAVE_NOTHING,
            network_state: NETWORK_EMPTY,
            current_src: String::new(),
            src_object: None,
            video_width: 0,
            video_height: 0,
        }
    }
}

/// Page-lifetime table of `HTMLMediaElement` playback states keyed by `NodeId`.
#[derive(Debug, Default)]
pub(super) struct MediaElements {
    states: RefCell<HashMap<NodeId, MediaElementData>>,
}

/// Install `HTMLMediaElement`, `HTMLVideoElement`, `HTMLAudioElement`, and the
/// global `Audio` constructor on a window realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let media_proto = prototype(agent, HTML_MEDIA_ELEMENT)?;

    // Constants on prototype and constructor.
    let constants = [
        ("HAVE_NOTHING", HAVE_NOTHING),
        ("HAVE_METADATA", HAVE_METADATA),
        ("HAVE_CURRENT_DATA", HAVE_CURRENT_DATA),
        ("HAVE_FUTURE_DATA", HAVE_FUTURE_DATA),
        ("HAVE_ENOUGH_DATA", HAVE_ENOUGH_DATA),
        ("NETWORK_EMPTY", NETWORK_EMPTY),
        ("NETWORK_IDLE", NETWORK_IDLE),
        ("NETWORK_LOADING", NETWORK_LOADING),
        ("NETWORK_NO_SOURCE", NETWORK_NO_SOURCE),
    ];
    for (name, val) in constants {
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            media_proto,
            key,
            PropertyDescriptor::data_with(Value::number(val), false, true, false),
        )?;
    }
    let ctor_key = rustic_js::runtime::PropertyKey::String(agent.names.constructor);
    if let Some(ctor) = agent.get(media_proto, ctor_key)?.as_object() {
        for (name, val) in constants {
            let key = agent.heap.key(name)?;
            agent.define_property_or_throw(
                ctor,
                key,
                PropertyDescriptor::data_with(Value::number(val), false, true, false),
            )?;
        }
    }

    // Methods.
    define_method(agent, media_proto, "canPlayType", media_can_play_type, 1)?;
    define_method(agent, media_proto, "load", media_load, 0)?;
    define_method(agent, media_proto, "play", media_play, 0)?;
    define_method(agent, media_proto, "pause", media_pause, 0)?;

    // Accessors.
    define_rw(
        agent,
        media_proto,
        "src",
        media_get_src,
        Some(media_set_src),
    )?;
    define_rw(
        agent,
        media_proto,
        "currentSrc",
        media_get_current_src,
        None,
    )?;
    define_rw(
        agent,
        media_proto,
        "srcObject",
        media_get_src_object,
        Some(media_set_src_object),
    )?;
    define_rw(agent, media_proto, "paused", media_get_paused, None)?;
    define_rw(agent, media_proto, "ended", media_get_ended, None)?;
    define_rw(
        agent,
        media_proto,
        "currentTime",
        media_get_current_time,
        Some(media_set_current_time),
    )?;
    define_rw(agent, media_proto, "duration", media_get_duration, None)?;
    define_rw(
        agent,
        media_proto,
        "volume",
        media_get_volume,
        Some(media_set_volume),
    )?;
    define_rw(
        agent,
        media_proto,
        "muted",
        media_get_muted,
        Some(media_set_muted),
    )?;
    define_rw(
        agent,
        media_proto,
        "playbackRate",
        media_get_playback_rate,
        Some(media_set_playback_rate),
    )?;
    define_rw(
        agent,
        media_proto,
        "defaultPlaybackRate",
        media_get_default_playback_rate,
        Some(media_set_default_playback_rate),
    )?;
    define_rw(
        agent,
        media_proto,
        "readyState",
        media_get_ready_state,
        None,
    )?;
    define_rw(
        agent,
        media_proto,
        "networkState",
        media_get_network_state,
        None,
    )?;
    define_rw(
        agent,
        media_proto,
        "autoplay",
        media_get_autoplay,
        Some(media_set_autoplay),
    )?;
    define_rw(
        agent,
        media_proto,
        "controls",
        media_get_controls,
        Some(media_set_controls),
    )?;
    define_rw(
        agent,
        media_proto,
        "loop",
        media_get_loop,
        Some(media_set_loop),
    )?;
    define_rw(
        agent,
        media_proto,
        "preload",
        media_get_preload,
        Some(media_set_preload),
    )?;
    define_rw(agent, media_proto, "buffered", media_get_buffered, None)?;

    // HTMLVideoElement accessors.
    let video_proto = prototype(agent, HTML_VIDEO_ELEMENT)?;
    define_rw(agent, video_proto, "videoWidth", video_get_width, None)?;
    define_rw(agent, video_proto, "videoHeight", video_get_height, None)?;
    define_rw(
        agent,
        video_proto,
        "poster",
        video_get_poster,
        Some(video_set_poster),
    )?;
    define_rw(
        agent,
        video_proto,
        "playsInline",
        video_get_plays_inline,
        Some(video_set_plays_inline),
    )?;

    // Global `Audio(src?)` constructor.
    let audio_proto = prototype(agent, HTML_AUDIO_ELEMENT)?;
    let audio_ctor_proto = agent.new_object_with(Some(audio_proto))?;
    agent.install_host_interface("Audio", audio_ctor_fn, 0, audio_ctor_proto, |_, _| Ok(()))?;

    Ok(())
}

fn define_rw(
    agent: &mut Agent,
    proto: ObjectId,
    name: &str,
    getter: NativeFn,
    setter: Option<NativeFn>,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
    let set = match setter {
        Some(f) => Value::object(agent.new_native_function(f, &format!("set {name}"), 1)?),
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn js_to_string(agent: &mut Agent, v: Value) -> JsResult<String> {
    let id = agent.to_string(v)?;
    let units: Vec<u16> = agent.heap.string(id).units().collect();
    Ok(String::from_utf16_lossy(&units))
}

fn require_media_node(agent: &mut Agent, this: Value) -> JsResult<NodeId> {
    let node_id = node_of(agent, this)?;
    let is_media = read_doc(agent, node_id, |doc| {
        matches!(
            doc.node(node_id).map(rustic_dom::Node::kind),
            Ok(NodeKind::Element(el))
                if el.name().local().eq_ignore_ascii_case("video")
                    || el.name().local().eq_ignore_ascii_case("audio")
        )
    })?;
    if !is_media {
        return agent.type_error("expected an HTMLMediaElement receiver");
    }
    Ok(node_id)
}

fn require_video_node(agent: &mut Agent, this: Value) -> JsResult<NodeId> {
    let node_id = node_of(agent, this)?;
    let is_video = read_doc(agent, node_id, |doc| {
        matches!(
            doc.node(node_id).map(rustic_dom::Node::kind),
            Ok(NodeKind::Element(el)) if el.name().local().eq_ignore_ascii_case("video")
        )
    })?;
    if !is_video {
        return agent.type_error("expected an HTMLVideoElement receiver");
    }
    Ok(node_id)
}

fn get_attr(agent: &mut Agent, this: Value, attr: &str) -> JsResult<String> {
    let node_id = node_of(agent, this)?;
    read_doc(agent, node_id, |doc| {
        let Ok(NodeKind::Element(el)) = doc.node(node_id).map(rustic_dom::Node::kind) else {
            return String::new();
        };
        el.attributes()
            .iter()
            .find(|a| a.name().namespace().is_none() && a.name().local() == attr)
            .map(|a| String::from_utf16_lossy(a.value().as_units()))
            .unwrap_or_default()
    })
}

fn has_attr(agent: &mut Agent, this: Value, attr: &str) -> JsResult<bool> {
    let node_id = node_of(agent, this)?;
    read_doc(agent, node_id, |doc| {
        let Ok(NodeKind::Element(el)) = doc.node(node_id).map(rustic_dom::Node::kind) else {
            return false;
        };
        el.attributes()
            .iter()
            .any(|a| a.name().namespace().is_none() && a.name().local() == attr)
    })
}

fn set_attr(agent: &mut Agent, this: Value, attr: &str, value: &str) -> JsResult<()> {
    with_mut_tree(agent, this, |agent, doc, _, id| {
        let qualified = QualifiedName::from_parsed(None, None, attr)
            .map_err(|e| super::dom_exception::from_dom_error(agent, e))?;
        doc.set_attribute(id, qualified, DomString::from(value))
            .map(|_| ())
            .map_err(|e| super::dom_exception::from_dom_error(agent, e))
    })
}

fn set_bool_attr(agent: &mut Agent, this: Value, attr: &str, present: bool) -> JsResult<()> {
    with_mut_tree(agent, this, |agent, doc, _, id| {
        let res = if present {
            let qualified = QualifiedName::from_parsed(None, None, attr)
                .map_err(|e| super::dom_exception::from_dom_error(agent, e))?;
            doc.set_attribute(id, qualified, DomString::from(""))
                .map(|_| ())
        } else {
            doc.remove_attribute(id, None, attr).map(|_| ())
        };
        res.map_err(|e| super::dom_exception::from_dom_error(agent, e))
    })
}

fn with_media_state<R>(
    agent: &mut Agent,
    node: NodeId,
    f: impl FnOnce(&mut MediaElementData) -> R,
) -> JsResult<R> {
    with_page(agent, |_, page| {
        let mut map = page.media_elements.states.borrow_mut();
        let entry = map.entry(node).or_default();
        Ok(f(entry))
    })
}

/// Evaluate WHATWG `HTMLMediaElement.prototype.canPlayType(type)` against
/// Rustic's supported container and codec set (`rustic-codecs`).
pub(super) fn evaluate_can_play_type(mime: &str) -> &'static str {
    let trimmed = mime.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return "";
    }
    let (essence, params) = match trimmed.split_once(';') {
        Some((e, p)) => (e.trim(), Some(p.trim())),
        None => (trimmed.as_str(), None),
    };
    let supported_container = matches!(
        essence,
        "video/mp4"
            | "audio/mp4"
            | "video/webm"
            | "audio/webm"
            | "audio/ogg"
            | "video/ogg"
            | "audio/mpeg"
            | "audio/mp3"
            | "audio/wav"
            | "audio/wave"
            | "audio/x-wav"
            | "audio/flac"
    );
    if !supported_container {
        return "";
    }
    let Some(params) = params else {
        return "maybe";
    };
    if let Some(codecs_part) = params.split(';').find(|p| p.trim().starts_with("codecs")) {
        let codecs_val = codecs_part
            .split_once('=')
            .map_or("", |(_, v)| v.trim().trim_matches('"').trim_matches('\''));
        if codecs_val.is_empty() {
            return "maybe";
        }
        let all_supported = codecs_val.split(',').all(|c| {
            let c = c.trim();
            c.starts_with("avc1")
                || c.starts_with("avc3")
                || c.starts_with("av01")
                || c.starts_with("vp9")
                || c.starts_with("vp09")
                || c.starts_with("vp8")
                || c.starts_with("mp4a")
                || c == "opus"
                || c == "vorbis"
                || c == "flac"
                || c == "mp3"
                || c == "pcm"
        });
        if all_supported { "probably" } else { "" }
    } else {
        "maybe"
    }
}

fn media_can_play_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let mime = if arg == Value::UNDEFINED {
        String::new()
    } else {
        js_to_string(agent, arg)?
    };
    agent.string(evaluate_can_play_type(&mime))
}

fn media_load(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let src_attr = get_attr(agent, this, "src")?;
    let is_video = require_video_node(agent, this).is_ok();
    let has_source = with_media_state(agent, node, |st| {
        st.paused = true;
        st.ended = false;
        st.current_time = 0.0;
        let has_src = !src_attr.is_empty() || st.src_object.is_some();
        if has_src {
            st.current_src = src_attr;
            st.ready_state = HAVE_ENOUGH_DATA;
            st.network_state = NETWORK_IDLE;
            if st.duration.is_nan() {
                st.duration = 60.0;
            }
            if is_video && st.video_width == 0 {
                st.video_width = 640;
                st.video_height = 360;
            }
        } else {
            st.current_src.clear();
            st.ready_state = HAVE_NOTHING;
            st.network_state = NETWORK_EMPTY;
            st.duration = f64::NAN;
        }
        has_src
    })?;
    if has_source {
        let _ = fire_plain(agent, this, "loadstart", false)?;
        let _ = fire_plain(agent, this, "loadedmetadata", false)?;
        let _ = fire_plain(agent, this, "canplay", false)?;
    }
    Ok(Value::UNDEFINED)
}

fn media_play(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let src_attr = get_attr(agent, this, "src")?;
    let is_video = require_video_node(agent, this).is_ok();
    let was_paused = with_media_state(agent, node, |st| {
        let was = st.paused;
        st.paused = false;
        st.ended = false;
        if st.ready_state < HAVE_METADATA && (!src_attr.is_empty() || st.src_object.is_some()) {
            st.current_src = src_attr;
            st.ready_state = HAVE_ENOUGH_DATA;
            st.network_state = NETWORK_IDLE;
            if st.duration.is_nan() {
                st.duration = 60.0;
            }
            if is_video && st.video_width == 0 {
                st.video_width = 640;
                st.video_height = 360;
            }
        }
        was
    })?;
    if was_paused {
        let _ = fire_plain(agent, this, "play", false)?;
        let _ = fire_plain(agent, this, "playing", false)?;
    }
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, Value::UNDEFINED)?;
    Ok(Value::object(p))
}

fn media_pause(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let was_playing = with_media_state(agent, node, |st| {
        let was = !st.paused;
        st.paused = true;
        was
    })?;
    if was_playing {
        let _ = fire_plain(agent, this, "pause", false)?;
    }
    Ok(Value::UNDEFINED)
}

fn media_get_src(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let src = get_attr(agent, this, "src")?;
    agent.string(&src)
}

fn media_set_src(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let s = js_to_string(agent, val)?;
    set_attr(agent, this, "src", &s)?;
    let is_video = require_video_node(agent, this).is_ok();
    with_media_state(agent, node, |st| {
        st.current_src = s.clone();
        if !s.is_empty() {
            st.ready_state = HAVE_ENOUGH_DATA;
            st.network_state = NETWORK_IDLE;
            if st.duration.is_nan() {
                st.duration = 60.0;
            }
            if is_video && st.video_width == 0 {
                st.video_width = 640;
                st.video_height = 360;
            }
        }
    })?;
    Ok(Value::UNDEFINED)
}

fn media_get_current_src(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let cur = with_media_state(agent, node, |st| st.current_src.clone())?;
    agent.string(&cur)
}

fn media_get_src_object(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = with_media_state(agent, node, |st| st.src_object.unwrap_or(Value::NULL))?;
    Ok(val)
}

fn media_set_src_object(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::NULL);
    let is_video = require_video_node(agent, this).is_ok();
    with_media_state(agent, node, |st| {
        if val.is_nullish() {
            st.src_object = None;
        } else {
            st.src_object = Some(val);
            st.ready_state = HAVE_ENOUGH_DATA;
            st.network_state = NETWORK_IDLE;
            if st.duration.is_nan() {
                st.duration = 60.0;
            }
            if is_video && st.video_width == 0 {
                st.video_width = 640;
                st.video_height = 360;
            }
        }
    })?;
    Ok(Value::UNDEFINED)
}

fn media_get_paused(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let paused = with_media_state(agent, node, |st| st.paused)?;
    Ok(Value::boolean(paused))
}

fn media_get_ended(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let ended = with_media_state(agent, node, |st| st.ended)?;
    Ok(Value::boolean(ended))
}

fn media_get_current_time(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let t = with_media_state(agent, node, |st| st.current_time)?;
    Ok(Value::number(t))
}

fn media_set_current_time(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let t = agent.to_number(val)?;
    if !t.is_finite() {
        return agent.type_error("currentTime must be finite");
    }
    let clamped = t.max(0.0);
    with_media_state(agent, node, |st| {
        let max_t = if st.duration.is_finite() {
            st.duration
        } else {
            clamped
        };
        st.current_time = clamped.min(max_t);
        st.ended = st.duration.is_finite() && st.current_time >= st.duration;
    })?;
    let _ = fire_plain(agent, this, "seeking", false)?;
    let _ = fire_plain(agent, this, "seeked", false)?;
    let _ = fire_plain(agent, this, "timeupdate", false)?;
    Ok(Value::UNDEFINED)
}

fn media_get_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let d = with_media_state(agent, node, |st| st.duration)?;
    Ok(Value::number(d))
}

fn media_get_volume(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let v = with_media_state(agent, node, |st| st.volume)?;
    Ok(Value::number(v))
}

fn media_set_volume(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let v = agent.to_number(val)?;
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return Err(agent.throw(ErrorKind::RangeError, "volume must be between 0.0 and 1.0"));
    }
    let changed = with_media_state(agent, node, |st| {
        let diff = (st.volume - v).abs() > f64::EPSILON;
        st.volume = v;
        diff
    })?;
    if changed {
        let _ = fire_plain(agent, this, "volumechange", false)?;
    }
    Ok(Value::UNDEFINED)
}

fn media_get_muted(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let muted = with_media_state(agent, node, |st| st.muted)?;
    Ok(Value::boolean(muted))
}

fn media_set_muted(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let m = agent.to_boolean(val);
    let changed = with_media_state(agent, node, |st| {
        let diff = st.muted != m;
        st.muted = m;
        diff
    })?;
    if changed {
        let _ = fire_plain(agent, this, "volumechange", false)?;
    }
    Ok(Value::UNDEFINED)
}

fn media_get_playback_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let r = with_media_state(agent, node, |st| st.playback_rate)?;
    Ok(Value::number(r))
}

fn media_set_playback_rate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let r = agent.to_number(val)?;
    if !r.is_finite() {
        return agent.type_error("playbackRate must be finite");
    }
    with_media_state(agent, node, |st| st.playback_rate = r)?;
    Ok(Value::UNDEFINED)
}

fn media_get_default_playback_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let r = with_media_state(agent, node, |st| st.default_playback_rate)?;
    Ok(Value::number(r))
}

fn media_set_default_playback_rate(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let r = agent.to_number(val)?;
    if !r.is_finite() {
        return agent.type_error("defaultPlaybackRate must be finite");
    }
    with_media_state(agent, node, |st| st.default_playback_rate = r)?;
    Ok(Value::UNDEFINED)
}

fn media_get_ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let r = with_media_state(agent, node, |st| st.ready_state)?;
    Ok(Value::number(r))
}

fn media_get_network_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let n = with_media_state(agent, node, |st| st.network_state)?;
    Ok(Value::number(n))
}

fn media_get_autoplay(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    Ok(Value::boolean(has_attr(agent, this, "autoplay")?))
}

fn media_set_autoplay(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let b = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    set_bool_attr(agent, this, "autoplay", b)?;
    Ok(Value::UNDEFINED)
}

fn media_get_controls(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    Ok(Value::boolean(has_attr(agent, this, "controls")?))
}

fn media_set_controls(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let b = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    set_bool_attr(agent, this, "controls", b)?;
    Ok(Value::UNDEFINED)
}

fn media_get_loop(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    Ok(Value::boolean(has_attr(agent, this, "loop")?))
}

fn media_set_loop(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let b = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    set_bool_attr(agent, this, "loop", b)?;
    Ok(Value::UNDEFINED)
}

fn media_get_preload(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let p = get_attr(agent, this, "preload")?;
    agent.string(&p)
}

fn media_set_preload(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_media_node(agent, this)?;
    let s = js_to_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    set_attr(agent, this, "preload", &s)?;
    Ok(Value::UNDEFINED)
}

fn media_get_buffered(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_media_node(agent, this)?;
    let duration = with_media_state(agent, node, |st| st.duration)?;
    let obj = agent.new_object()?;
    let len = if duration.is_finite() && duration > 0.0 {
        1.0
    } else {
        0.0
    };
    let lk = agent.heap.key("length")?;
    agent.create_data_property_or_throw(obj, lk, Value::number(len))?;
    let start_fn = agent.new_native_function(buffered_start, "start", 1)?;
    let sk = agent.heap.key("start")?;
    agent.create_data_property_or_throw(obj, sk, Value::object(start_fn))?;
    let end_fn = agent.new_native_function(buffered_end, "end", 1)?;
    let ek = agent.heap.key("end")?;
    agent.create_data_property_or_throw(obj, ek, Value::object(end_fn))?;
    let dk = agent.heap.key("_duration")?;
    agent.create_data_property_or_throw(obj, dk, Value::number(duration))?;
    Ok(Value::object(obj))
}

fn buffered_start(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let idx = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected TimeRanges");
    };
    let lk = agent.heap.key("length")?;
    let len = agent.get(obj, lk)?.as_number().unwrap_or(0.0);
    if idx < 0.0 || idx >= len {
        return Err(agent.throw(ErrorKind::RangeError, "TimeRanges index out of bounds"));
    }
    Ok(Value::number(0.0))
}

fn buffered_end(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let idx = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected TimeRanges");
    };
    let lk = agent.heap.key("length")?;
    let len = agent.get(obj, lk)?.as_number().unwrap_or(0.0);
    if idx < 0.0 || idx >= len {
        return Err(agent.throw(ErrorKind::RangeError, "TimeRanges index out of bounds"));
    }
    let dk = agent.heap.key("_duration")?;
    let d = agent.get(obj, dk)?.as_number().unwrap_or(0.0);
    Ok(Value::number(d))
}

fn video_get_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_video_node(agent, this)?;
    let w = with_media_state(agent, node, |st| st.video_width)?;
    Ok(Value::number(f64::from(w)))
}

fn video_get_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = require_video_node(agent, this)?;
    let h = with_media_state(agent, node, |st| st.video_height)?;
    Ok(Value::number(f64::from(h)))
}

fn video_get_poster(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_video_node(agent, this)?;
    let p = get_attr(agent, this, "poster")?;
    agent.string(&p)
}

fn video_set_poster(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_video_node(agent, this)?;
    let s = js_to_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    set_attr(agent, this, "poster", &s)?;
    Ok(Value::UNDEFINED)
}

fn video_get_plays_inline(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = require_video_node(agent, this)?;
    Ok(Value::boolean(has_attr(agent, this, "playsinline")?))
}

fn video_set_plays_inline(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = require_video_node(agent, this)?;
    let b = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    set_bool_attr(agent, this, "playsinline", b)?;
    Ok(Value::UNDEFINED)
}

fn audio_ctor_fn(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("Audio constructor requires 'new'");
    }
    let root = with_page(agent, |_, page| Ok(page.root))?;
    let node = with_mut_tree(agent, root, |agent, doc, _, _| {
        let name = QualifiedName::from_parsed(Some(rustic_dom::HTML_NAMESPACE), None, "audio")
            .map_err(|e| super::dom_exception::from_dom_error(agent, e))?;
        doc.create_element(name)
            .map_err(|e| super::dom_exception::from_dom_error(agent, e))
    })?;
    let el = wrap_node(agent, node)?;
    if let Some(&src_val) = args.first() {
        if src_val != Value::UNDEFINED {
            let s = js_to_string(agent, src_val)?;
            set_attr(agent, el, "src", &s)?;
            with_media_state(agent, node, |st| {
                st.current_src = s;
                st.ready_state = HAVE_ENOUGH_DATA;
                st.network_state = NETWORK_IDLE;
                st.duration = 60.0;
            })?;
        }
    }
    Ok(el)
}
