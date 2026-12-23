//! Web Audio API (`media.webaudio`), WebCodecs & Media Capabilities
//! (`media.webcodecs`), and MediaSource / Clear Key EME JS bindings.
//!
//! All DSP render lengths, sample rates, channel counts, audio graph node
//! counts, automation event timelines, worklet quantum invocations, video/audio
//! frame buffers, encoded chunks, MSE source buffers, and EME key sessions
//! enforce explicit upper bounds so hostile scripts cannot exhaust host memory
//! or stall the main thread.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::PI;
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, NativeFn, ObjectId, PropertyDescriptor,
    PropertyKey, Value,
};

use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

use super::events::{self, define_method};
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};

// ---------------------------------------------------------------------------
// Interface Names
// ---------------------------------------------------------------------------

const BASE_AUDIO_CONTEXT: &str = "BaseAudioContext";
const AUDIO_CONTEXT: &str = "AudioContext";
const OFFLINE_AUDIO_CONTEXT: &str = "OfflineAudioContext";
const AUDIO_BUFFER: &str = "AudioBuffer";
const AUDIO_NODE: &str = "AudioNode";
const AUDIO_DESTINATION_NODE: &str = "AudioDestinationNode";
const AUDIO_PARAM: &str = "AudioParam";
const GAIN_NODE: &str = "GainNode";
const OSCILLATOR_NODE: &str = "OscillatorNode";
const BIQUAD_FILTER_NODE: &str = "BiquadFilterNode";
const ANALYSER_NODE: &str = "AnalyserNode";
const AUDIO_BUFFER_SOURCE_NODE: &str = "AudioBufferSourceNode";
const AUDIO_WORKLET: &str = "AudioWorklet";
const AUDIO_WORKLET_PROCESSOR: &str = "AudioWorkletProcessor";
const AUDIO_WORKLET_NODE: &str = "AudioWorkletNode";

const VIDEO_FRAME: &str = "VideoFrame";
const AUDIO_DATA: &str = "AudioData";
const ENCODED_VIDEO_CHUNK: &str = "EncodedVideoChunk";
const ENCODED_AUDIO_CHUNK: &str = "EncodedAudioChunk";
const VIDEO_DECODER: &str = "VideoDecoder";
const VIDEO_ENCODER: &str = "VideoEncoder";
const AUDIO_DECODER: &str = "AudioDecoder";
const AUDIO_ENCODER: &str = "AudioEncoder";
const MEDIA_CAPABILITIES: &str = "MediaCapabilities";

const MEDIA_SOURCE: &str = "MediaSource";
const SOURCE_BUFFER: &str = "SourceBuffer";
const TIME_RANGES: &str = "TimeRanges";
const MEDIA_KEY_SYSTEM_ACCESS: &str = "MediaKeySystemAccess";
const MEDIA_KEYS: &str = "MediaKeys";
const MEDIA_KEY_SESSION: &str = "MediaKeySession";
const MEDIA_KEY_STATUS_MAP: &str = "MediaKeyStatusMap";

// ---------------------------------------------------------------------------
// Hard Limits & Constants
// ---------------------------------------------------------------------------

/// Web Audio render quantum size in sample frames (Web Audio API §1.2).
const RENDER_QUANTUM: usize = 128;
/// Default AudioContext sample rate in Hz.
const DEFAULT_SAMPLE_RATE: f32 = 48_000.0;
/// Minimum allowed sample rate in Hz (Web Audio API §1.2).
const MIN_SAMPLE_RATE: f32 = 3_000.0;
/// Maximum allowed sample rate in Hz (Web Audio API §1.2).
const MAX_SAMPLE_RATE: f32 = 384_000.0;
/// Maximum audio channels per buffer / context (Web Audio API §1.2).
const MAX_CHANNELS: usize = 32;
/// Maximum sample frames in a single `AudioBuffer` or `OfflineAudioContext`.
const MAX_RENDER_FRAMES: usize = 48_000 * 60;
/// Maximum total float32 samples (`channels * length`) in a single buffer (64 MiB).
const MAX_BUFFER_SAMPLES: usize = 16_777_216;
/// Maximum nodes created in a single `BaseAudioContext`.
const MAX_NODES_PER_CONTEXT: usize = 512;
/// Maximum scheduled automation events per `AudioParam`.
const MAX_AUTOMATION_EVENTS: usize = 1024;
/// Maximum registered `AudioWorkletProcessor` classes per `AudioWorklet`.
const MAX_WORKLET_PROCESSORS: usize = 64;
/// Maximum `AudioWorkletProcessor.process()` invocations per render.
const MAX_WORKLET_QUANTA: usize = 16_384;
/// Maximum decoded module script size for `AudioWorklet.addModule`.
const MAX_WORKLET_MODULE_BYTES: usize = 512 * 1024;

/// Maximum `VideoFrame` coded width or height in pixels.
const MAX_FRAME_DIM: u32 = 8192;
/// Maximum `VideoFrame` byte payload (32 MiB).
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
/// Maximum `AudioData` frame count.
const MAX_AUDIO_DATA_FRAMES: u32 = 48_000 * 10;
/// Maximum `AudioData` byte payload (16 MiB).
const MAX_AUDIO_DATA_BYTES: usize = 16 * 1024 * 1024;
/// Maximum `EncodedVideoChunk` / `EncodedAudioChunk` byte payload (16 MiB).
const MAX_CHUNK_BYTES: usize = 16 * 1024 * 1024;

/// Maximum `SourceBuffer`s attached to a single `MediaSource`.
const MAX_SOURCE_BUFFERS: usize = 8;
/// Maximum buffered bytes per `SourceBuffer` (16 MiB).
const MAX_SOURCE_BUFFER_BYTES: usize = 16 * 1024 * 1024;
/// Maximum `TimeRanges` intervals per `SourceBuffer`.
const MAX_TIME_RANGES: usize = 256;
/// Maximum `MediaKeySession`s per `MediaKeys`.
const MAX_MEDIA_KEY_SESSIONS: usize = 16;
/// Maximum EME `initData` or license `update` payload size (64 KiB).
const MAX_EME_DATA_BYTES: usize = 65_536;
/// Maximum Clear Key entries tracked in a single `MediaKeySession`.
const MAX_EME_KEYS: usize = 128;

/// Clear Key EME system identifier (W3C EME §10).
const CLEAR_KEY_SYSTEM: &str = "org.w3.clearkey";

// ---------------------------------------------------------------------------
// Per-Page State
// ---------------------------------------------------------------------------

/// Per-page media state (`navigator.mediaCapabilities`, active worklet scope,
/// and EME session ID counter).
#[derive(Debug, Default)]
pub(super) struct MediaState {
    media_capabilities_obj: RefCell<Option<(Value, HostRoot)>>,
    active_worklet: RefCell<Option<Rc<RefCell<AudioWorkletInner>>>>,
    next_eme_session_id: Cell<u64>,
    /// The page's realtime audio contexts, to tell whether it may be
    /// making sound (a tab that is is never discarded, ADR 0119).
    contexts: RefCell<Vec<std::rc::Weak<RefCell<AudioContextInner>>>>,
}

impl MediaState {
    /// Whether a realtime `AudioContext` is running.
    pub(super) fn audible(&self) -> bool {
        let mut contexts = self.contexts.borrow_mut();
        contexts.retain(|context| context.strong_count() > 0);
        contexts
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .any(|context| {
                let context = context.borrow();
                context.offline_length == 0 && context.state == ContextRunState::Running
            })
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Install Web Audio, WebCodecs, Media Capabilities, MediaSource, and Clear Key
/// EME interfaces on the page realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_webaudio(agent)?;
    install_webcodecs(agent)?;
    install_mse_eme(agent)?;
    Ok(())
}

fn install_webaudio(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        AUDIO_PARAM,
        None,
        illegal_constructor,
        0,
        &[
            ("defaultValue", "get defaultValue", param_default_value),
            ("minValue", "get minValue", param_min_value),
            ("maxValue", "get maxValue", param_max_value),
        ],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "value",
                param_get_value,
                Some(param_set_value),
            )?;
            define_method(agent, proto, "setValueAtTime", param_set_value_at_time, 2)?;
            define_method(
                agent,
                proto,
                "linearRampToValueAtTime",
                param_linear_ramp,
                2,
            )?;
            define_method(
                agent,
                proto,
                "exponentialRampToValueAtTime",
                param_exponential_ramp,
                2,
            )?;
            define_method(
                agent,
                proto,
                "cancelScheduledValues",
                param_cancel_scheduled,
                1,
            )
        },
    )?;

    install_interface(
        agent,
        AUDIO_BUFFER,
        None,
        construct_audio_buffer,
        1,
        &[
            ("sampleRate", "get sampleRate", buffer_sample_rate),
            ("length", "get length", buffer_length),
            ("duration", "get duration", buffer_duration),
            (
                "numberOfChannels",
                "get numberOfChannels",
                buffer_number_of_channels,
            ),
        ],
        |agent, proto| {
            define_method(agent, proto, "getChannelData", buffer_get_channel_data, 1)?;
            define_method(agent, proto, "copyFromChannel", buffer_copy_from_channel, 2)?;
            define_method(agent, proto, "copyToChannel", buffer_copy_to_channel, 2)
        },
    )?;

    install_interface(
        agent,
        AUDIO_WORKLET,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "addModule", worklet_add_module, 1),
    )?;

    install_interface(
        agent,
        AUDIO_WORKLET_PROCESSOR,
        None,
        construct_worklet_processor,
        0,
        &[],
        |_, _| Ok(()),
    )?;

    // Global `registerProcessor(name, processorCtor)` used inside AudioWorklet modules.
    let reg_fn = Value::object(agent.new_native_function(
        register_worklet_processor,
        "registerProcessor",
        2,
    )?);
    let global = agent.intrinsics.global;
    let reg_key = agent.heap.key("registerProcessor")?;
    agent.define_property_or_throw(
        global,
        reg_key,
        PropertyDescriptor::data_with(reg_fn, true, false, true),
    )?;

    install_interface(
        agent,
        AUDIO_NODE,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("context", "get context", node_context),
            ("numberOfInputs", "get numberOfInputs", node_num_inputs),
            ("numberOfOutputs", "get numberOfOutputs", node_num_outputs),
            ("channelCount", "get channelCount", node_channel_count),
        ],
        |agent, proto| {
            define_method(agent, proto, "connect", node_connect, 1)?;
            define_method(agent, proto, "disconnect", node_disconnect, 0)
        },
    )?;

    install_interface(
        agent,
        AUDIO_DESTINATION_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[(
            "maxChannelCount",
            "get maxChannelCount",
            destination_max_channel_count,
        )],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        GAIN_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[("gain", "get gain", gain_node_gain)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        OSCILLATOR_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[
            ("frequency", "get frequency", osc_frequency),
            ("detune", "get detune", osc_detune),
        ],
        |agent, proto| {
            define_accessor(agent, proto, "type", osc_get_type, Some(osc_set_type))?;
            define_method(agent, proto, "start", osc_start, 0)?;
            define_method(agent, proto, "stop", osc_stop, 0)
        },
    )?;

    install_interface(
        agent,
        BIQUAD_FILTER_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[
            ("frequency", "get frequency", biquad_frequency),
            ("Q", "get Q", biquad_q),
            ("detune", "get detune", biquad_detune),
            ("gain", "get gain", biquad_gain),
        ],
        |agent, proto| {
            define_accessor(agent, proto, "type", biquad_get_type, Some(biquad_set_type))
        },
    )?;

    install_interface(
        agent,
        ANALYSER_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[(
            "frequencyBinCount",
            "get frequencyBinCount",
            analyser_frequency_bin_count,
        )],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "fftSize",
                analyser_get_fft_size,
                Some(analyser_set_fft_size),
            )?;
            define_method(
                agent,
                proto,
                "getFloatTimeDomainData",
                analyser_get_float_time_domain_data,
                1,
            )?;
            define_method(
                agent,
                proto,
                "getByteTimeDomainData",
                analyser_get_byte_time_domain_data,
                1,
            )
        },
    )?;

    install_interface(
        agent,
        AUDIO_BUFFER_SOURCE_NODE,
        Some(AUDIO_NODE),
        illegal_constructor,
        0,
        &[("playbackRate", "get playbackRate", bufsrc_playback_rate)],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "buffer",
                bufsrc_get_buffer,
                Some(bufsrc_set_buffer),
            )?;
            define_accessor(agent, proto, "loop", bufsrc_get_loop, Some(bufsrc_set_loop))?;
            define_method(agent, proto, "start", bufsrc_start, 0)?;
            define_method(agent, proto, "stop", bufsrc_stop, 0)
        },
    )?;

    install_interface(
        agent,
        AUDIO_WORKLET_NODE,
        Some(AUDIO_NODE),
        construct_worklet_node,
        2,
        &[],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        BASE_AUDIO_CONTEXT,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("sampleRate", "get sampleRate", ctx_sample_rate),
            ("currentTime", "get currentTime", ctx_current_time),
            ("state", "get state", ctx_state),
            ("destination", "get destination", ctx_destination),
            ("audioWorklet", "get audioWorklet", ctx_audio_worklet),
        ],
        |agent, proto| {
            define_method(agent, proto, "createBuffer", ctx_create_buffer, 3)?;
            define_method(agent, proto, "createGain", ctx_create_gain, 0)?;
            define_method(agent, proto, "createOscillator", ctx_create_oscillator, 0)?;
            define_method(
                agent,
                proto,
                "createBiquadFilter",
                ctx_create_biquad_filter,
                0,
            )?;
            define_method(agent, proto, "createAnalyser", ctx_create_analyser, 0)?;
            define_method(
                agent,
                proto,
                "createBufferSource",
                ctx_create_buffer_source,
                0,
            )?;
            define_method(agent, proto, "resume", ctx_resume, 0)?;
            define_method(agent, proto, "suspend", ctx_suspend, 0)?;
            define_method(agent, proto, "close", ctx_close, 0)
        },
    )?;

    install_interface(
        agent,
        AUDIO_CONTEXT,
        Some(BASE_AUDIO_CONTEXT),
        construct_audio_context,
        0,
        &[],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        OFFLINE_AUDIO_CONTEXT,
        Some(BASE_AUDIO_CONTEXT),
        construct_offline_audio_context,
        1,
        &[("length", "get length", offline_ctx_length)],
        |agent, proto| define_method(agent, proto, "startRendering", offline_start_rendering, 0),
    )?;

    Ok(())
}

fn install_webcodecs(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        VIDEO_FRAME,
        None,
        construct_video_frame,
        2,
        &[
            ("codedWidth", "get codedWidth", vf_coded_width),
            ("codedHeight", "get codedHeight", vf_coded_height),
            ("format", "get format", vf_format),
            ("timestamp", "get timestamp", vf_timestamp),
            ("duration", "get duration", vf_duration),
        ],
        |agent, proto| {
            define_method(agent, proto, "allocationSize", vf_allocation_size, 0)?;
            define_method(agent, proto, "copyTo", vf_copy_to, 1)?;
            define_method(agent, proto, "clone", vf_clone, 0)?;
            define_method(agent, proto, "close", vf_close, 0)
        },
    )?;

    install_interface(
        agent,
        AUDIO_DATA,
        None,
        construct_audio_data,
        1,
        &[
            ("format", "get format", ad_format),
            ("sampleRate", "get sampleRate", ad_sample_rate),
            ("numberOfFrames", "get numberOfFrames", ad_number_of_frames),
            (
                "numberOfChannels",
                "get numberOfChannels",
                ad_number_of_channels,
            ),
            ("timestamp", "get timestamp", ad_timestamp),
            ("duration", "get duration", ad_duration),
        ],
        |agent, proto| {
            define_method(agent, proto, "allocationSize", ad_allocation_size, 1)?;
            define_method(agent, proto, "copyTo", ad_copy_to, 2)?;
            define_method(agent, proto, "clone", ad_clone, 0)?;
            define_method(agent, proto, "close", ad_close, 0)
        },
    )?;

    install_interface(
        agent,
        ENCODED_VIDEO_CHUNK,
        None,
        construct_encoded_video_chunk,
        1,
        &[
            ("type", "get type", evc_type),
            ("timestamp", "get timestamp", evc_timestamp),
            ("duration", "get duration", evc_duration),
            ("byteLength", "get byteLength", evc_byte_length),
        ],
        |agent, proto| define_method(agent, proto, "copyTo", evc_copy_to, 1),
    )?;

    install_interface(
        agent,
        ENCODED_AUDIO_CHUNK,
        None,
        construct_encoded_audio_chunk,
        1,
        &[
            ("type", "get type", eac_type),
            ("timestamp", "get timestamp", eac_timestamp),
            ("duration", "get duration", eac_duration),
            ("byteLength", "get byteLength", eac_byte_length),
        ],
        |agent, proto| define_method(agent, proto, "copyTo", eac_copy_to, 1),
    )?;

    install_interface(
        agent,
        VIDEO_DECODER,
        None,
        construct_video_decoder,
        1,
        &[
            ("state", "get state", vdec_state),
            ("decodeQueueSize", "get decodeQueueSize", vdec_queue_size),
        ],
        |agent, proto| {
            define_method(agent, proto, "configure", vdec_configure, 1)?;
            define_method(agent, proto, "decode", vdec_decode, 1)?;
            define_method(agent, proto, "flush", vdec_flush, 0)?;
            define_method(agent, proto, "reset", vdec_reset, 0)?;
            define_method(agent, proto, "close", vdec_close, 0)
        },
    )?;
    install_static_method(
        agent,
        VIDEO_DECODER,
        "isConfigSupported",
        video_codec_is_config_supported,
        1,
    )?;

    install_interface(
        agent,
        VIDEO_ENCODER,
        None,
        construct_video_encoder,
        1,
        &[
            ("state", "get state", venc_state),
            ("encodeQueueSize", "get encodeQueueSize", venc_queue_size),
        ],
        |agent, proto| {
            define_method(agent, proto, "configure", venc_configure, 1)?;
            define_method(agent, proto, "encode", venc_encode, 1)?;
            define_method(agent, proto, "flush", venc_flush, 0)?;
            define_method(agent, proto, "reset", venc_reset, 0)?;
            define_method(agent, proto, "close", venc_close, 0)
        },
    )?;
    install_static_method(
        agent,
        VIDEO_ENCODER,
        "isConfigSupported",
        video_codec_is_config_supported,
        1,
    )?;

    install_interface(
        agent,
        AUDIO_DECODER,
        None,
        construct_audio_decoder,
        1,
        &[
            ("state", "get state", adec_state),
            ("decodeQueueSize", "get decodeQueueSize", adec_queue_size),
        ],
        |agent, proto| {
            define_method(agent, proto, "configure", adec_configure, 1)?;
            define_method(agent, proto, "decode", adec_decode, 1)?;
            define_method(agent, proto, "flush", adec_flush, 0)?;
            define_method(agent, proto, "reset", adec_reset, 0)?;
            define_method(agent, proto, "close", adec_close, 0)
        },
    )?;
    install_static_method(
        agent,
        AUDIO_DECODER,
        "isConfigSupported",
        audio_codec_is_config_supported,
        1,
    )?;

    install_interface(
        agent,
        AUDIO_ENCODER,
        None,
        construct_audio_encoder,
        1,
        &[
            ("state", "get state", aenc_state),
            ("encodeQueueSize", "get encodeQueueSize", aenc_queue_size),
        ],
        |agent, proto| {
            define_method(agent, proto, "configure", aenc_configure, 1)?;
            define_method(agent, proto, "encode", aenc_encode, 1)?;
            define_method(agent, proto, "flush", aenc_flush, 0)?;
            define_method(agent, proto, "reset", aenc_reset, 0)?;
            define_method(agent, proto, "close", aenc_close, 0)
        },
    )?;
    install_static_method(
        agent,
        AUDIO_ENCODER,
        "isConfigSupported",
        audio_codec_is_config_supported,
        1,
    )?;

    install_interface(
        agent,
        MEDIA_CAPABILITIES,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "decodingInfo", mc_decoding_info, 1)?;
            define_method(agent, proto, "encodingInfo", mc_encoding_info, 1)
        },
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        let get = Value::object(agent.new_native_function(
            navigator_media_capabilities_getter,
            "get mediaCapabilities",
            0,
        )?);
        let key = agent.heap.key("mediaCapabilities")?;
        agent.define_property_or_throw(
            nav_proto,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }

    Ok(())
}

fn install_mse_eme(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        TIME_RANGES,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", tr_length)],
        |agent, proto| {
            define_method(agent, proto, "start", tr_start, 1)?;
            define_method(agent, proto, "end", tr_end, 1)
        },
    )?;

    install_interface(
        agent,
        SOURCE_BUFFER,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("buffered", "get buffered", sb_buffered),
            ("updating", "get updating", sb_updating),
        ],
        |agent, proto| {
            define_accessor(agent, proto, "mode", sb_get_mode, Some(sb_set_mode))?;
            define_accessor(
                agent,
                proto,
                "timestampOffset",
                sb_get_timestamp_offset,
                Some(sb_set_timestamp_offset),
            )?;
            define_method(agent, proto, "appendBuffer", sb_append_buffer, 1)?;
            define_method(agent, proto, "remove", sb_remove, 2)?;
            define_method(agent, proto, "abort", sb_abort, 0)
        },
    )?;

    install_interface(
        agent,
        MEDIA_SOURCE,
        Some(events::TARGET),
        construct_media_source,
        0,
        &[
            ("readyState", "get readyState", ms_ready_state),
            ("sourceBuffers", "get sourceBuffers", ms_source_buffers),
        ],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "duration",
                ms_get_duration,
                Some(ms_set_duration),
            )?;
            define_method(agent, proto, "addSourceBuffer", ms_add_source_buffer, 1)?;
            define_method(agent, proto, "endOfStream", ms_end_of_stream, 0)
        },
    )?;
    install_static_method(
        agent,
        MEDIA_SOURCE,
        "isTypeSupported",
        ms_is_type_supported,
        1,
    )?;

    install_interface(
        agent,
        MEDIA_KEY_STATUS_MAP,
        None,
        illegal_constructor,
        0,
        &[("size", "get size", mksm_size)],
        |agent, proto| {
            define_method(agent, proto, "has", mksm_has, 1)?;
            define_method(agent, proto, "get", mksm_get, 1)
        },
    )?;

    install_interface(
        agent,
        MEDIA_KEY_SESSION,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("sessionId", "get sessionId", mks_session_id),
            ("expiration", "get expiration", mks_expiration),
            ("closed", "get closed", mks_closed),
            ("keyStatuses", "get keyStatuses", mks_key_statuses),
        ],
        |agent, proto| {
            define_method(agent, proto, "generateRequest", mks_generate_request, 2)?;
            define_method(agent, proto, "update", mks_update, 1)?;
            define_method(agent, proto, "close", mks_close, 0)
        },
    )?;

    install_interface(
        agent,
        MEDIA_KEYS,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "createSession", mk_create_session, 0)?;
            define_method(
                agent,
                proto,
                "setServerCertificate",
                mk_set_server_certificate,
                1,
            )
        },
    )?;

    install_interface(
        agent,
        MEDIA_KEY_SYSTEM_ACCESS,
        None,
        illegal_constructor,
        0,
        &[("keySystem", "get keySystem", mksa_key_system)],
        |agent, proto| {
            define_method(agent, proto, "getConfiguration", mksa_get_configuration, 0)?;
            define_method(agent, proto, "createMediaKeys", mksa_create_media_keys, 0)
        },
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_method(
            agent,
            nav_proto,
            "requestMediaKeySystemAccess",
            navigator_request_media_key_system_access,
            2,
        )?;
    }

    Ok(())
}

// ===========================================================================
// PART 1: WEB AUDIO API (`media.webaudio`)
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextRunState {
    Suspended,
    Running,
    Closed,
}

impl ContextRunState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Suspended => "suspended",
            Self::Running => "running",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OscWave {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

impl OscWave {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Square => "square",
            Self::Sawtooth => "sawtooth",
            Self::Triangle => "triangle",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "sine" => Some(Self::Sine),
            "square" => Some(Self::Square),
            "sawtooth" => Some(Self::Sawtooth),
            "triangle" => Some(Self::Triangle),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BiquadType {
    Lowpass,
    Highpass,
    Bandpass,
}

impl BiquadType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lowpass => "lowpass",
            Self::Highpass => "highpass",
            Self::Bandpass => "bandpass",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "lowpass" => Some(Self::Lowpass),
            "highpass" => Some(Self::Highpass),
            "bandpass" => Some(Self::Bandpass),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum AutomationKind {
    SetValue,
    LinearRamp,
    ExponentialRamp,
}

#[derive(Clone, Copy, Debug)]
struct AutomationEvent {
    time: f64,
    value: f32,
    kind: AutomationKind,
}

#[derive(Debug)]
struct AudioParamData {
    value: f32,
    default_value: f32,
    min_value: f32,
    max_value: f32,
    events: Vec<AutomationEvent>,
}

impl AudioParamData {
    fn new(default_value: f32, min_value: f32, max_value: f32) -> Self {
        Self {
            value: default_value,
            default_value,
            min_value,
            max_value,
            events: Vec::new(),
        }
    }

    fn clamp(&self, v: f32) -> f32 {
        v.clamp(self.min_value, self.max_value)
    }

    fn schedule(&mut self, event: AutomationEvent) -> Result<(), &'static str> {
        if self.events.len() >= MAX_AUTOMATION_EVENTS {
            return Err("AudioParam automation event limit exceeded");
        }
        self.events.push(event);
        self.events.sort_by(|a, b| a.time.total_cmp(&b.time));
        Ok(())
    }

    fn value_at(&self, t: f64) -> f32 {
        if self.events.is_empty() {
            return self.clamp(self.value);
        }
        // Find the last event at or before `t`, and the first event strictly after `t`.
        let mut prev: Option<AutomationEvent> = None;
        let mut next: Option<AutomationEvent> = None;
        for &ev in &self.events {
            if ev.time <= t {
                prev = Some(ev);
            } else {
                next = Some(ev);
                break;
            }
        }

        if let Some(nxt) = next {
            match nxt.kind {
                AutomationKind::LinearRamp => {
                    let (t0, v0) = match prev {
                        Some(p) => (p.time, f64::from(p.value)),
                        None => (0.0, f64::from(self.value)),
                    };
                    let dt = nxt.time - t0;
                    if dt > 0.0 {
                        let frac = ((t - t0) / dt).clamp(0.0, 1.0);
                        let v = v0 + (f64::from(nxt.value) - v0) * frac;
                        return self.clamp(v as f32);
                    }
                    return self.clamp(nxt.value);
                }
                AutomationKind::ExponentialRamp => {
                    let (t0, v0) = match prev {
                        Some(p) => (p.time, f64::from(p.value)),
                        None => (0.0, f64::from(self.value)),
                    };
                    let v1 = f64::from(nxt.value);
                    let dt = nxt.time - t0;
                    if dt > 0.0 && v0 != 0.0 && (v0 > 0.0) == (v1 > 0.0) {
                        let frac = ((t - t0) / dt).clamp(0.0, 1.0);
                        let v = v0 * (v1 / v0).powf(frac);
                        return self.clamp(v as f32);
                    }
                    return self.clamp(nxt.value);
                }
                AutomationKind::SetValue => {}
            }
        }

        match prev {
            Some(p) => self.clamp(p.value),
            None => self.clamp(self.value),
        }
    }
}

struct AudioParamHandle(Rc<RefCell<AudioParamData>>);

struct AudioBufferData {
    sample_rate: f32,
    length: usize,
    channels: Vec<Vec<f32>>,
    js_arrays: Vec<Option<(ObjectId, HostRoot)>>,
}

impl AudioBufferData {
    fn new(num_channels: usize, length: usize, sample_rate: f32) -> Self {
        let mut channels = Vec::with_capacity(num_channels);
        let mut js_arrays = Vec::with_capacity(num_channels);
        for _ in 0..num_channels {
            channels.push(vec![0.0_f32; length]);
            js_arrays.push(None);
        }
        Self {
            sample_rate,
            length,
            channels,
            js_arrays,
        }
    }

    fn from_channels(channels: Vec<Vec<f32>>, sample_rate: f32) -> Self {
        let length = channels.first().map_or(0, Vec::len);
        let js_arrays = (0..channels.len()).map(|_| None).collect();
        Self {
            sample_rate,
            length,
            channels,
            js_arrays,
        }
    }

    fn sync_from_js(&mut self, agent: &mut Agent) {
        for (ch, slot) in self.js_arrays.iter().enumerate() {
            if let Some((arr_obj, _)) = slot {
                if let Ok(src) = agent.web_buffer_source(Value::object(*arr_obj)) {
                    let bytes = agent.web_buffer_bytes(src);
                    let dst = &mut self.channels[ch];
                    let count = dst.len().min(bytes.len() / 4);
                    for (i, out) in dst.iter_mut().take(count).enumerate() {
                        let off = i * 4;
                        *out = f32::from_le_bytes([
                            bytes[off],
                            bytes[off + 1],
                            bytes[off + 2],
                            bytes[off + 3],
                        ]);
                    }
                }
            }
        }
    }
}

struct AudioBufferHandle(Rc<RefCell<AudioBufferData>>);

struct AudioWorkletInner {
    processors: HashMap<String, (Value, HostRoot)>,
}

impl std::fmt::Debug for AudioWorkletInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioWorkletInner")
            .field("processors", &self.processors.len())
            .finish()
    }
}

struct AudioWorkletHandle(Rc<RefCell<AudioWorkletInner>>);

enum AudioNodeKind {
    Destination,
    Gain {
        gain: Rc<RefCell<AudioParamData>>,
        gain_obj: Value,
        _gain_root: HostRoot,
    },
    Oscillator {
        wave: OscWave,
        frequency: Rc<RefCell<AudioParamData>>,
        frequency_obj: Value,
        _frequency_root: HostRoot,
        detune: Rc<RefCell<AudioParamData>>,
        detune_obj: Value,
        _detune_root: HostRoot,
        start_time: Option<f64>,
        stop_time: Option<f64>,
        phase: f64,
    },
    BiquadFilter {
        filter_type: BiquadType,
        frequency: Rc<RefCell<AudioParamData>>,
        frequency_obj: Value,
        _frequency_root: HostRoot,
        q: Rc<RefCell<AudioParamData>>,
        q_obj: Value,
        _q_root: HostRoot,
        detune: Rc<RefCell<AudioParamData>>,
        detune_obj: Value,
        _detune_root: HostRoot,
        _gain: Rc<RefCell<AudioParamData>>,
        gain_obj: Value,
        _gain_root: HostRoot,
        /// Per-channel biquad state: `[x1, x2, y1, y2]`.
        state: Vec<[f64; 4]>,
    },
    Analyser {
        fft_size: usize,
        ring: Vec<f32>,
        write_pos: usize,
    },
    BufferSource {
        buffer: Option<(Rc<RefCell<AudioBufferData>>, Value, HostRoot)>,
        looping: bool,
        playback_rate: Rc<RefCell<AudioParamData>>,
        playback_rate_obj: Value,
        _playback_rate_root: HostRoot,
        start_time: Option<f64>,
        stop_time: Option<f64>,
        offset: f64,
        read_pos: f64,
    },
    Worklet {
        processor_obj: Value,
        _processor_root: HostRoot,
    },
}

struct AudioNodeInner {
    id: u64,
    ctx: Rc<RefCell<AudioContextInner>>,
    num_inputs: u32,
    num_outputs: u32,
    channel_count: usize,
    kind: AudioNodeKind,
}

struct AudioNodeHandle(Rc<RefCell<AudioNodeInner>>);

struct AudioContextInner {
    sample_rate: f32,
    channels: usize,
    offline_length: usize,
    current_time: f64,
    state: ContextRunState,
    rendering_started: bool,
    next_node_id: u64,
    nodes: HashMap<u64, Rc<RefCell<AudioNodeInner>>>,
    edges: Vec<(u64, u64)>,
    destination_id: u64,
    destination_obj: Option<(Value, HostRoot)>,
    worklet: Rc<RefCell<AudioWorkletInner>>,
    worklet_obj: Option<(Value, HostRoot)>,
    js_obj: Option<(Value, HostRoot)>,
}

struct AudioContextHandle(Rc<RefCell<AudioContextInner>>);

fn validate_sample_rate(agent: &mut Agent, sr: f64) -> JsResult<f32> {
    if !sr.is_finite() || sr < f64::from(MIN_SAMPLE_RATE) || sr > f64::from(MAX_SAMPLE_RATE) {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            "sampleRate must be between 3000 and 384000 Hz",
        );
    }
    Ok(sr as f32)
}

fn validate_buffer_dims(agent: &mut Agent, channels: usize, length: usize) -> JsResult<()> {
    if channels == 0 || channels > MAX_CHANNELS {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            "numberOfChannels must be between 1 and 32",
        );
    }
    if length == 0 || length > MAX_RENDER_FRAMES {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            "length must be between 1 and 2880000 frames",
        );
    }
    match channels.checked_mul(length) {
        Some(total) if total <= MAX_BUFFER_SAMPLES => Ok(()),
        _ => throw_dom_err(
            agent,
            "NotSupportedError",
            "AudioBuffer exceeds maximum sample budget",
        ),
    }
}

fn make_audio_param(
    agent: &mut Agent,
    default_value: f32,
    min_value: f32,
    max_value: f32,
) -> JsResult<(Rc<RefCell<AudioParamData>>, Value, HostRoot)> {
    let data = Rc::new(RefCell::new(AudioParamData::new(
        default_value,
        min_value,
        max_value,
    )));
    let proto = prototype(agent, AUDIO_PARAM)?;
    let obj = agent.new_host_state(AUDIO_PARAM, proto, AudioParamHandle(Rc::clone(&data)), 0)?;
    let val = Value::object(obj);
    let root = agent.root(val)?;
    Ok((data, val, root))
}

fn create_context_inner(
    agent: &mut Agent,
    proto_name: &'static str,
    channels: usize,
    offline_length: usize,
    sample_rate: f32,
    initial_state: ContextRunState,
) -> JsResult<Value> {
    let worklet_inner = Rc::new(RefCell::new(AudioWorkletInner {
        processors: HashMap::new(),
    }));
    let worklet_proto = prototype(agent, AUDIO_WORKLET)?;
    let worklet_id = agent.new_host_state(
        AUDIO_WORKLET,
        worklet_proto,
        AudioWorkletHandle(Rc::clone(&worklet_inner)),
        0,
    )?;
    let worklet_val = Value::object(worklet_id);
    let worklet_root = agent.root(worklet_val)?;

    let ctx_rc = Rc::new(RefCell::new(AudioContextInner {
        sample_rate,
        channels,
        offline_length,
        current_time: 0.0,
        state: initial_state,
        rendering_started: false,
        next_node_id: 2,
        nodes: HashMap::new(),
        edges: Vec::new(),
        destination_id: 1,
        destination_obj: None,
        worklet: worklet_inner,
        worklet_obj: Some((worklet_val, worklet_root)),
        js_obj: None,
    }));
    if offline_length == 0 {
        with_page(agent, |_, page| {
            page.media
                .contexts
                .borrow_mut()
                .push(Rc::downgrade(&ctx_rc));
            Ok(())
        })?;
    }

    let dest_inner = Rc::new(RefCell::new(AudioNodeInner {
        id: 1,
        ctx: Rc::clone(&ctx_rc),
        num_inputs: 1,
        num_outputs: 0,
        channel_count: channels,
        kind: AudioNodeKind::Destination,
    }));
    let dest_proto = prototype(agent, AUDIO_DESTINATION_NODE)?;
    let dest_id = agent.new_host_state(
        AUDIO_NODE,
        dest_proto,
        AudioNodeHandle(Rc::clone(&dest_inner)),
        0,
    )?;
    events::register_target(agent, Value::object(dest_id))?;
    let dest_val = Value::object(dest_id);
    let dest_root = agent.root(dest_val)?;

    let ctx_proto = prototype(agent, proto_name)?;
    let ctx_obj = agent.new_host_state(
        BASE_AUDIO_CONTEXT,
        ctx_proto,
        AudioContextHandle(Rc::clone(&ctx_rc)),
        0,
    )?;
    events::register_target(agent, Value::object(ctx_obj))?;
    let ctx_val = Value::object(ctx_obj);
    let ctx_root = agent.root(ctx_val)?;

    {
        let mut inner = ctx_rc.borrow_mut();
        inner.nodes.insert(1, dest_inner);
        inner.destination_obj = Some((dest_val, dest_root));
        inner.js_obj = Some((ctx_val, ctx_root));
    }

    Ok(ctx_val)
}

fn require_audio_ctx(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<AudioContextInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a BaseAudioContext receiver");
    };
    match agent.host_state::<AudioContextHandle>(obj, BASE_AUDIO_CONTEXT) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a BaseAudioContext receiver"),
    }
}

fn require_audio_node(agent: &mut Agent, val: Value) -> JsResult<Rc<RefCell<AudioNodeInner>>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected an AudioNode");
    };
    match agent.host_state::<AudioNodeHandle>(obj, AUDIO_NODE) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioNode"),
    }
}

fn require_audio_param(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<AudioParamData>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an AudioParam receiver");
    };
    match agent.host_state::<AudioParamHandle>(obj, AUDIO_PARAM) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioParam receiver"),
    }
}

fn require_audio_buffer(agent: &mut Agent, val: Value) -> JsResult<Rc<RefCell<AudioBufferData>>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected an AudioBuffer");
    };
    match agent.host_state::<AudioBufferHandle>(obj, AUDIO_BUFFER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioBuffer"),
    }
}

fn construct_audio_context(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioContext constructor requires 'new'");
    }
    let mut sample_rate = DEFAULT_SAMPLE_RATE;
    if let Some(&opt) = args.first() {
        if !opt.is_nullish() {
            let Some(obj) = opt.as_object() else {
                return agent.type_error("AudioContext options must be an object");
            };
            let k = agent.heap.key("sampleRate")?;
            let v = agent.get(obj, k)?;
            if v != Value::UNDEFINED {
                let sr = agent.to_number(v)?;
                sample_rate = validate_sample_rate(agent, sr)?;
            }
        }
    }
    create_context_inner(
        agent,
        AUDIO_CONTEXT,
        2,
        0,
        sample_rate,
        ContextRunState::Running,
    )
}

fn construct_offline_audio_context(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("OfflineAudioContext constructor requires 'new'");
    }
    let a0 = required_arg(agent, args, 0)?;
    let (channels, length, sample_rate) = if let Some(opt_obj) = a0.as_object() {
        let ch = read_optional_u32(agent, opt_obj, "numberOfChannels")?.unwrap_or(1) as usize;
        let len = read_required_u32(agent, opt_obj, "length")? as usize;
        let sr_k = agent.heap.key("sampleRate")?;
        let sr_v = agent.get(opt_obj, sr_k)?;
        if sr_v == Value::UNDEFINED {
            return agent.type_error("OfflineAudioContext options requires sampleRate");
        }
        let sr = {
            let __sr = agent.to_number(sr_v)?;
            validate_sample_rate(agent, __sr)?
        };
        (ch, len, sr)
    } else {
        let a1 = required_arg(agent, args, 1)?;
        let a2 = required_arg(agent, args, 2)?;
        let ch = to_non_neg_u32(agent, a0, "numberOfChannels")? as usize;
        let len = to_non_neg_u32(agent, a1, "length")? as usize;
        let sr = {
            let __sr = agent.to_number(a2)?;
            validate_sample_rate(agent, __sr)?
        };
        (ch, len, sr)
    };
    validate_buffer_dims(agent, channels, length)?;
    create_context_inner(
        agent,
        OFFLINE_AUDIO_CONTEXT,
        channels,
        length,
        sample_rate,
        ContextRunState::Suspended,
    )
}

fn ctx_sample_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let sr = ctx.borrow().sample_rate;
    Ok(Value::number(f64::from(sr)))
}

fn ctx_current_time(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let t = ctx.borrow().current_time;
    Ok(Value::number(t))
}

fn ctx_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let s = ctx.borrow().state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn ctx_destination(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let val = ctx
        .borrow()
        .destination_obj
        .as_ref()
        .map_or(Value::UNDEFINED, |(v, _)| *v);
    Ok(val)
}

fn ctx_audio_worklet(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let val = ctx
        .borrow()
        .worklet_obj
        .as_ref()
        .map_or(Value::UNDEFINED, |(v, _)| *v);
    Ok(val)
}

fn offline_ctx_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let len = ctx.borrow().offline_length;
    Ok(Value::number(len as f64))
}

fn ctx_resume(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let mut inner = ctx.borrow_mut();
    if inner.state == ContextRunState::Closed {
        drop(inner);
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot resume a closed AudioContext",
        )?;
        return rejected_promise(agent, err);
    }
    inner.state = ContextRunState::Running;
    drop(inner);
    resolved_promise(agent, Value::UNDEFINED)
}

fn ctx_suspend(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let mut inner = ctx.borrow_mut();
    if inner.state == ContextRunState::Closed {
        drop(inner);
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot suspend a closed AudioContext",
        )?;
        return rejected_promise(agent, err);
    }
    inner.state = ContextRunState::Suspended;
    drop(inner);
    resolved_promise(agent, Value::UNDEFINED)
}

fn ctx_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    ctx.borrow_mut().state = ContextRunState::Closed;
    resolved_promise(agent, Value::UNDEFINED)
}

fn alloc_node_in_ctx(
    agent: &mut Agent,
    ctx: &Rc<RefCell<AudioContextInner>>,
    proto_name: &'static str,
    num_inputs: u32,
    num_outputs: u32,
    kind: AudioNodeKind,
) -> JsResult<Value> {
    let (id, channel_count) = {
        let mut inner = ctx.borrow_mut();
        if inner.nodes.len() >= MAX_NODES_PER_CONTEXT {
            return throw_dom_err(
                agent,
                "QuotaExceededError",
                "AudioContext node limit exceeded",
            );
        }
        let id = inner.next_node_id;
        inner.next_node_id = id.saturating_add(1);
        (id, inner.channels)
    };

    let node_rc = Rc::new(RefCell::new(AudioNodeInner {
        id,
        ctx: Rc::clone(ctx),
        num_inputs,
        num_outputs,
        channel_count,
        kind,
    }));

    let proto = prototype(agent, proto_name)?;
    let obj = agent.new_host_state(AUDIO_NODE, proto, AudioNodeHandle(Rc::clone(&node_rc)), 0)?;
    events::register_target(agent, Value::object(obj))?;
    ctx.borrow_mut().nodes.insert(id, node_rc);
    Ok(Value::object(obj))
}

fn ctx_create_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ctx = require_audio_ctx(agent, this)?;
    let a0 = required_arg(agent, args, 0)?;
    let a1 = required_arg(agent, args, 1)?;
    let a2 = required_arg(agent, args, 2)?;
    let channels = to_non_neg_u32(agent, a0, "numberOfChannels")? as usize;
    let length = to_non_neg_u32(agent, a1, "length")? as usize;
    let sample_rate = {
        let __sr = agent.to_number(a2)?;
        validate_sample_rate(agent, __sr)?
    };
    validate_buffer_dims(agent, channels, length)?;

    let buf = Rc::new(RefCell::new(AudioBufferData::new(
        channels,
        length,
        sample_rate,
    )));
    let proto = prototype(agent, AUDIO_BUFFER)?;
    let obj = agent.new_host_state(AUDIO_BUFFER, proto, AudioBufferHandle(buf), 0)?;
    Ok(Value::object(obj))
}

fn ctx_create_gain(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let (gain, gain_obj, gain_root) =
        make_audio_param(agent, 1.0, -3.402_823_5e38, 3.402_823_5e38)?;
    alloc_node_in_ctx(
        agent,
        &ctx,
        GAIN_NODE,
        1,
        1,
        AudioNodeKind::Gain {
            gain,
            gain_obj,
            _gain_root: gain_root,
        },
    )
}

fn ctx_create_oscillator(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let nyquist = ctx.borrow().sample_rate * 0.5;
    let (frequency, frequency_obj, frequency_root) =
        make_audio_param(agent, 440.0, -nyquist, nyquist)?;
    let (detune, detune_obj, detune_root) = make_audio_param(agent, 0.0, -153_600.0, 153_600.0)?;
    alloc_node_in_ctx(
        agent,
        &ctx,
        OSCILLATOR_NODE,
        0,
        1,
        AudioNodeKind::Oscillator {
            wave: OscWave::Sine,
            frequency,
            frequency_obj,
            _frequency_root: frequency_root,
            detune,
            detune_obj,
            _detune_root: detune_root,
            start_time: None,
            stop_time: None,
            phase: 0.0,
        },
    )
}

fn ctx_create_biquad_filter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let nyquist = ctx.borrow().sample_rate * 0.5;
    let (frequency, frequency_obj, frequency_root) = make_audio_param(agent, 350.0, 10.0, nyquist)?;
    let (q, q_obj, q_root) = make_audio_param(agent, 1.0, 0.0001, 1000.0)?;
    let (detune, detune_obj, detune_root) = make_audio_param(agent, 0.0, -153_600.0, 153_600.0)?;
    let (gain, gain_obj, gain_root) = make_audio_param(agent, 0.0, -40.0, 40.0)?;
    alloc_node_in_ctx(
        agent,
        &ctx,
        BIQUAD_FILTER_NODE,
        1,
        1,
        AudioNodeKind::BiquadFilter {
            filter_type: BiquadType::Lowpass,
            frequency,
            frequency_obj,
            _frequency_root: frequency_root,
            q,
            q_obj,
            _q_root: q_root,
            detune,
            detune_obj,
            _detune_root: detune_root,
            _gain: gain,
            gain_obj,
            _gain_root: gain_root,
            state: Vec::new(),
        },
    )
}

fn ctx_create_analyser(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    alloc_node_in_ctx(
        agent,
        &ctx,
        ANALYSER_NODE,
        1,
        1,
        AudioNodeKind::Analyser {
            fft_size: 2048,
            ring: vec![0.0_f32; 2048],
            write_pos: 0,
        },
    )
}

fn ctx_create_buffer_source(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let (playback_rate, playback_rate_obj, playback_rate_root) =
        make_audio_param(agent, 1.0, 0.0, 1024.0)?;
    alloc_node_in_ctx(
        agent,
        &ctx,
        AUDIO_BUFFER_SOURCE_NODE,
        0,
        1,
        AudioNodeKind::BufferSource {
            buffer: None,
            looping: false,
            playback_rate,
            playback_rate_obj,
            _playback_rate_root: playback_rate_root,
            start_time: None,
            stop_time: None,
            offset: 0.0,
            read_pos: 0.0,
        },
    )
}

// --- AudioBuffer ---

fn construct_audio_buffer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioBuffer constructor requires 'new'");
    }
    let a0 = required_arg(agent, args, 0)?;
    let Some(obj) = a0.as_object() else {
        return agent.type_error("AudioBuffer options must be an object");
    };
    let channels = read_optional_u32(agent, obj, "numberOfChannels")?.unwrap_or(1) as usize;
    let length = read_required_u32(agent, obj, "length")? as usize;
    let sr_k = agent.heap.key("sampleRate")?;
    let sr_v = agent.get(obj, sr_k)?;
    if sr_v == Value::UNDEFINED {
        return agent.type_error("AudioBuffer options requires sampleRate");
    }
    let sample_rate = {
        let __sr = agent.to_number(sr_v)?;
        validate_sample_rate(agent, __sr)?
    };
    validate_buffer_dims(agent, channels, length)?;

    let buf = Rc::new(RefCell::new(AudioBufferData::new(
        channels,
        length,
        sample_rate,
    )));
    let proto = prototype(agent, AUDIO_BUFFER)?;
    let out = agent.new_host_state(AUDIO_BUFFER, proto, AudioBufferHandle(buf), 0)?;
    Ok(Value::object(out))
}

fn buffer_sample_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let sr = b.borrow().sample_rate;
    Ok(Value::number(f64::from(sr)))
}

fn buffer_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let len = b.borrow().length;
    Ok(Value::number(len as f64))
}

fn buffer_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let inner = b.borrow();
    Ok(Value::number(
        inner.length as f64 / f64::from(inner.sample_rate),
    ))
}

fn buffer_number_of_channels(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let ch = b.borrow().channels.len();
    Ok(Value::number(ch as f64))
}

fn buffer_get_channel_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let a0 = required_arg(agent, args, 0)?;
    let ch = to_non_neg_u32(agent, a0, "channel")? as usize;

    {
        let inner = b.borrow();
        if ch >= inner.channels.len() {
            return throw_dom_err(
                agent,
                "IndexSizeError",
                "channel index exceeds AudioBuffer numberOfChannels",
            );
        }
        if let Some((arr_id, _)) = inner.js_arrays[ch] {
            return Ok(Value::object(arr_id));
        }
    }

    let samples = b.borrow().channels[ch].clone();
    let f32_val = make_float32_array(agent, &samples)?;
    let arr_id = f32_val.as_object().expect("Float32Array object");
    let root = agent.root(f32_val)?;
    b.borrow_mut().js_arrays[ch] = Some((arr_id, root));
    Ok(f32_val)
}

fn buffer_copy_from_channel(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let ch = to_non_neg_u32(agent, __arg1, "channelNumber")? as usize;
    let offset = match args.get(2).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u32(agent, v, "bufferOffset")? as usize,
        _ => 0,
    };
    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("copyFromChannel destination must be a Float32Array");
    };
    b.borrow_mut().sync_from_js(agent);
    let bytes = {
        let inner = b.borrow();
        if ch >= inner.channels.len() {
            return throw_dom_err(agent, "IndexSizeError", "channel index out of bounds");
        }
        let src = &inner.channels[ch];
        let avail = src.len().saturating_sub(offset);
        let dst_floats = view.byte_length / 4;
        let count = avail.min(dst_floats);
        let mut out = Vec::with_capacity(count * 4);
        for &s in &src[offset..offset + count] {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    };
    if !bytes.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, &bytes)?;
    }
    Ok(Value::UNDEFINED)
}

fn buffer_copy_to_channel(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let b = require_audio_buffer(agent, this)?;
    let src_val = required_arg(agent, args, 0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let ch = to_non_neg_u32(agent, __arg1, "channelNumber")? as usize;
    let offset = match args.get(2).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u32(agent, v, "bufferOffset")? as usize,
        _ => 0,
    };
    if !agent.is_web_buffer_source(src_val) {
        return agent.type_error("copyToChannel source must be a Float32Array");
    }
    let src_buf = agent.web_buffer_source(src_val)?;
    let raw = agent.web_buffer_bytes(src_buf).to_vec();
    let count_in = raw.len() / 4;
    let mut inner = b.borrow_mut();
    if ch >= inner.channels.len() {
        return throw_dom_err(agent, "IndexSizeError", "channel index out of bounds");
    }
    let avail = inner.channels[ch].len().saturating_sub(offset);
    let count = avail.min(count_in);
    for i in 0..count {
        let off = i * 4;
        inner.channels[ch][offset + i] =
            f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
    }
    // Invalidate cached Float32Array if present so it mirrors updated data.
    if let Some((arr_id, _)) = inner.js_arrays[ch] {
        if let Some(view) = agent.web_view(Value::object(arr_id)) {
            let mut slice_bytes = Vec::with_capacity(count * 4);
            for &s in &inner.channels[ch][offset..offset + count] {
                slice_bytes.extend_from_slice(&s.to_le_bytes());
            }
            drop(inner);
            if !slice_bytes.is_empty() {
                write_bytes_to_view(
                    agent,
                    view.buffer,
                    view.byte_offset + offset * 4,
                    &slice_bytes,
                )?;
            }
        }
    }
    Ok(Value::UNDEFINED)
}

// --- AudioParam ---

fn param_get_value(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    Ok(Value::number(f64::from(p.borrow().value)))
}

fn param_set_value(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let v = agent.to_number(__arg0)?;
    if !v.is_finite() {
        return agent.type_error("AudioParam.value must be finite");
    }
    let mut inner = p.borrow_mut();
    inner.value = inner.clamp(v as f32);
    Ok(Value::UNDEFINED)
}

fn param_default_value(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    Ok(Value::number(f64::from(p.borrow().default_value)))
}

fn param_min_value(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    Ok(Value::number(f64::from(p.borrow().min_value)))
}

fn param_max_value(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    Ok(Value::number(f64::from(p.borrow().max_value)))
}

fn param_set_value_at_time(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let value = agent.to_number(__arg0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let time = agent.to_number(__arg1)?;
    if !value.is_finite() || !time.is_finite() || time < 0.0 {
        return range_error(
            agent,
            "setValueAtTime requires finite value and non-negative time",
        );
    }
    let mut inner = p.borrow_mut();
    let clamped = inner.clamp(value as f32);
    if let Err(msg) = inner.schedule(AutomationEvent {
        time,
        value: clamped,
        kind: AutomationKind::SetValue,
    }) {
        drop(inner);
        return throw_dom_err(agent, "QuotaExceededError", msg);
    }
    Ok(this)
}

fn param_linear_ramp(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let value = agent.to_number(__arg0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let time = agent.to_number(__arg1)?;
    if !value.is_finite() || !time.is_finite() || time < 0.0 {
        return range_error(
            agent,
            "linearRampToValueAtTime requires finite value and non-negative time",
        );
    }
    let mut inner = p.borrow_mut();
    let clamped = inner.clamp(value as f32);
    if let Err(msg) = inner.schedule(AutomationEvent {
        time,
        value: clamped,
        kind: AutomationKind::LinearRamp,
    }) {
        drop(inner);
        return throw_dom_err(agent, "QuotaExceededError", msg);
    }
    Ok(this)
}

fn param_exponential_ramp(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let value = agent.to_number(__arg0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let time = agent.to_number(__arg1)?;
    if !value.is_finite() || value == 0.0 || !time.is_finite() || time < 0.0 {
        return range_error(
            agent,
            "exponentialRampToValueAtTime requires non-zero finite value and non-negative time",
        );
    }
    let mut inner = p.borrow_mut();
    let clamped = inner.clamp(value as f32);
    if let Err(msg) = inner.schedule(AutomationEvent {
        time,
        value: clamped,
        kind: AutomationKind::ExponentialRamp,
    }) {
        drop(inner);
        return throw_dom_err(agent, "QuotaExceededError", msg);
    }
    Ok(this)
}

fn param_cancel_scheduled(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = require_audio_param(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let cancel_time = agent.to_number(__arg0)?;
    if !cancel_time.is_finite() || cancel_time < 0.0 {
        return range_error(
            agent,
            "cancelScheduledValues requires non-negative finite time",
        );
    }
    p.borrow_mut().events.retain(|ev| ev.time < cancel_time);
    Ok(this)
}

// --- AudioNode ---

fn node_context(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let ctx_val = n
        .borrow()
        .ctx
        .borrow()
        .js_obj
        .as_ref()
        .map_or(Value::UNDEFINED, |(v, _)| *v);
    Ok(ctx_val)
}

fn node_num_inputs(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    Ok(Value::number(f64::from(n.borrow().num_inputs)))
}

fn node_num_outputs(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    Ok(Value::number(f64::from(n.borrow().num_outputs)))
}

fn node_channel_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    Ok(Value::number(n.borrow().channel_count as f64))
}

fn node_connect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let src = require_audio_node(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let dst = require_audio_node(agent, dst_val)?;

    let (src_id, dst_id, same_ctx) = {
        let s = src.borrow();
        let d = dst.borrow();
        (s.id, d.id, Rc::ptr_eq(&s.ctx, &d.ctx))
    };
    if !same_ctx {
        return throw_dom_err(
            agent,
            "InvalidAccessError",
            "cannot connect AudioNodes belonging to different AudioContexts",
        );
    }
    let ctx_rc = Rc::clone(&src.borrow().ctx);
    let mut ctx = ctx_rc.borrow_mut();
    if !ctx.edges.contains(&(src_id, dst_id)) {
        ctx.edges.push((src_id, dst_id));
    }
    Ok(dst_val)
}

fn node_disconnect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let src = require_audio_node(agent, this)?;
    let src_id = src.borrow().id;
    let ctx_rc = Rc::clone(&src.borrow().ctx);
    if let Some(&dst_val) = args.first() {
        if dst_val != Value::UNDEFINED {
            let dst = require_audio_node(agent, dst_val)?;
            let dst_id = dst.borrow().id;
            ctx_rc
                .borrow_mut()
                .edges
                .retain(|&(from, to)| !(from == src_id && to == dst_id));
            return Ok(Value::UNDEFINED);
        }
    }
    ctx_rc
        .borrow_mut()
        .edges
        .retain(|&(from, _)| from != src_id);
    Ok(Value::UNDEFINED)
}

fn destination_max_channel_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _n = require_audio_node(agent, this)?;
    Ok(Value::number(MAX_CHANNELS as f64))
}

// --- GainNode ---

fn gain_node_gain(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Gain { gain_obj, .. } = &inner.kind {
        return Ok(*gain_obj);
    }
    agent.type_error("expected a GainNode receiver")
}

// --- OscillatorNode ---

fn osc_frequency(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Oscillator { frequency_obj, .. } = &inner.kind {
        return Ok(*frequency_obj);
    }
    agent.type_error("expected an OscillatorNode receiver")
}

fn osc_detune(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Oscillator { detune_obj, .. } = &inner.kind {
        return Ok(*detune_obj);
    }
    agent.type_error("expected an OscillatorNode receiver")
}

fn osc_get_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Oscillator { wave, .. } = &inner.kind {
        return Ok(Value::string(agent.heap.intern_str(wave.as_str())?));
    }
    agent.type_error("expected an OscillatorNode receiver")
}

fn osc_set_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let s = to_lossy(agent, __arg0)?;
    let Some(w) = OscWave::parse(&s) else {
        return agent.type_error(&format!("invalid OscillatorType '{s}'"));
    };
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::Oscillator { wave, .. } = &mut inner.kind {
        *wave = w;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an OscillatorNode receiver")
}

fn osc_start(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let when = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => agent.to_number(v)?,
        _ => 0.0,
    };
    if !when.is_finite() || when < 0.0 {
        return range_error(
            agent,
            "OscillatorNode.start when must be non-negative finite",
        );
    }
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::Oscillator { start_time, .. } = &mut inner.kind {
        if start_time.is_some() {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "OscillatorNode cannot be started more than once",
            );
        }
        *start_time = Some(when);
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an OscillatorNode receiver")
}

fn osc_stop(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let when = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => agent.to_number(v)?,
        _ => 0.0,
    };
    if !when.is_finite() || when < 0.0 {
        return range_error(
            agent,
            "OscillatorNode.stop when must be non-negative finite",
        );
    }
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::Oscillator {
        start_time,
        stop_time,
        ..
    } = &mut inner.kind
    {
        if start_time.is_none() {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "OscillatorNode cannot be stopped before start()",
            );
        }
        *stop_time = Some(when);
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an OscillatorNode receiver")
}

// --- BiquadFilterNode ---

fn biquad_frequency(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BiquadFilter { frequency_obj, .. } = &inner.kind {
        return Ok(*frequency_obj);
    }
    agent.type_error("expected a BiquadFilterNode receiver")
}

fn biquad_q(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BiquadFilter { q_obj, .. } = &inner.kind {
        return Ok(*q_obj);
    }
    agent.type_error("expected a BiquadFilterNode receiver")
}

fn biquad_detune(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BiquadFilter { detune_obj, .. } = &inner.kind {
        return Ok(*detune_obj);
    }
    agent.type_error("expected a BiquadFilterNode receiver")
}

fn biquad_gain(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BiquadFilter { gain_obj, .. } = &inner.kind {
        return Ok(*gain_obj);
    }
    agent.type_error("expected a BiquadFilterNode receiver")
}

fn biquad_get_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BiquadFilter { filter_type, .. } = &inner.kind {
        return Ok(Value::string(agent.heap.intern_str(filter_type.as_str())?));
    }
    agent.type_error("expected a BiquadFilterNode receiver")
}

fn biquad_set_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let s = to_lossy(agent, __arg0)?;
    let Some(ft) = BiquadType::parse(&s) else {
        return agent.type_error(&format!("invalid BiquadFilterType '{s}'"));
    };
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::BiquadFilter { filter_type, .. } = &mut inner.kind {
        *filter_type = ft;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected a BiquadFilterNode receiver")
}

// --- AnalyserNode ---

fn analyser_get_fft_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Analyser { fft_size, .. } = &inner.kind {
        return Ok(Value::number(*fft_size as f64));
    }
    agent.type_error("expected an AnalyserNode receiver")
}

fn analyser_set_fft_size(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let size = to_non_neg_u32(agent, __arg0, "fftSize")? as usize;
    if !(32..=32_768).contains(&size) || !size.is_power_of_two() {
        return throw_dom_err(
            agent,
            "IndexSizeError",
            "fftSize must be a power of two between 32 and 32768",
        );
    }
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::Analyser {
        fft_size,
        ring,
        write_pos,
    } = &mut inner.kind
    {
        *fft_size = size;
        *ring = vec![0.0_f32; size];
        *write_pos = 0;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an AnalyserNode receiver")
}

fn analyser_frequency_bin_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::Analyser { fft_size, .. } = &inner.kind {
        return Ok(Value::number((*fft_size / 2) as f64));
    }
    agent.type_error("expected an AnalyserNode receiver")
}

fn analyser_get_float_time_domain_data(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("getFloatTimeDomainData requires a Float32Array");
    };
    let bytes = {
        let inner = n.borrow();
        let AudioNodeKind::Analyser {
            fft_size,
            ring,
            write_pos,
        } = &inner.kind
        else {
            drop(inner);
            return agent.type_error("expected an AnalyserNode receiver");
        };
        let count = (*fft_size).min(view.byte_length / 4);
        let mut out = Vec::with_capacity(count * 4);
        let len = ring.len();
        for i in 0..count {
            let idx = (*write_pos + len - count + i) % len;
            out.extend_from_slice(&ring[idx].to_le_bytes());
        }
        out
    };
    if !bytes.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, &bytes)?;
    }
    Ok(Value::UNDEFINED)
}

fn analyser_get_byte_time_domain_data(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("getByteTimeDomainData requires a Uint8Array");
    };
    let bytes = {
        let inner = n.borrow();
        let AudioNodeKind::Analyser {
            fft_size,
            ring,
            write_pos,
        } = &inner.kind
        else {
            drop(inner);
            return agent.type_error("expected an AnalyserNode receiver");
        };
        let count = (*fft_size).min(view.byte_length);
        let mut out = Vec::with_capacity(count);
        let len = ring.len();
        for i in 0..count {
            let idx = (*write_pos + len - count + i) % len;
            let s = ring[idx];
            let byte = ((s * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            out.push(byte);
        }
        out
    };
    if !bytes.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, &bytes)?;
    }
    Ok(Value::UNDEFINED)
}

// --- AudioBufferSourceNode ---

fn bufsrc_playback_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BufferSource {
        playback_rate_obj, ..
    } = &inner.kind
    {
        return Ok(*playback_rate_obj);
    }
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_get_buffer(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BufferSource { buffer, .. } = &inner.kind {
        return Ok(buffer.as_ref().map_or(Value::NULL, |(_, v, _)| *v));
    }
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_set_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let val = required_arg(agent, args, 0)?;
    let new_buf = if val.is_nullish() {
        None
    } else {
        let b = require_audio_buffer(agent, val)?;
        let root = agent.root(val)?;
        Some((b, val, root))
    };
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::BufferSource { buffer, .. } = &mut inner.kind {
        *buffer = new_buf;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_get_loop(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let inner = n.borrow();
    if let AudioNodeKind::BufferSource { looping, .. } = &inner.kind {
        return Ok(Value::boolean(*looping));
    }
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_set_loop(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let flag = agent.to_boolean(__arg0);
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::BufferSource { looping, .. } = &mut inner.kind {
        *looping = flag;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_start(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let when = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => agent.to_number(v)?,
        _ => 0.0,
    };
    let off = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => agent.to_number(v)?,
        _ => 0.0,
    };
    if !when.is_finite() || when < 0.0 || !off.is_finite() || off < 0.0 {
        return range_error(
            agent,
            "AudioBufferSourceNode.start arguments must be non-negative",
        );
    }
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::BufferSource {
        start_time, offset, ..
    } = &mut inner.kind
    {
        if start_time.is_some() {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "AudioBufferSourceNode cannot be started more than once",
            );
        }
        *start_time = Some(when);
        *offset = off;
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

fn bufsrc_stop(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let n = require_audio_node(agent, this)?;
    let when = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => agent.to_number(v)?,
        _ => 0.0,
    };
    if !when.is_finite() || when < 0.0 {
        return range_error(
            agent,
            "AudioBufferSourceNode.stop when must be non-negative",
        );
    }
    let mut inner = n.borrow_mut();
    if let AudioNodeKind::BufferSource {
        start_time,
        stop_time,
        ..
    } = &mut inner.kind
    {
        if start_time.is_none() {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "AudioBufferSourceNode cannot be stopped before start()",
            );
        }
        *stop_time = Some(when);
        return Ok(Value::UNDEFINED);
    }
    drop(inner);
    agent.type_error("expected an AudioBufferSourceNode receiver")
}

// --- AudioWorklet & AudioWorkletNode ---

fn construct_worklet_processor(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("AudioWorkletProcessor constructor requires 'new'");
    };
    let proto = agent.host_prototype_from_new_target(AUDIO_WORKLET_PROCESSOR, target)?;
    let obj = agent.new_object_with(Some(proto))?;
    Ok(Value::object(obj))
}

fn register_worklet_processor(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let __arg0 = required_arg(agent, args, 0)?;
    let name = to_lossy(agent, __arg0)?;
    if name.is_empty() {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            "registerProcessor name must not be empty",
        );
    }
    let ctor = required_arg(agent, args, 1)?;
    if !agent.is_callable(ctor) {
        return agent.type_error("registerProcessor processorCtor must be callable");
    }
    let active = with_page(agent, |_, page| {
        Ok(page.media.active_worklet.borrow().clone())
    })?;
    let Some(worklet) = active else {
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "registerProcessor called outside AudioWorklet.addModule()",
        );
    };
    let mut inner = worklet.borrow_mut();
    if inner.processors.contains_key(&name) {
        drop(inner);
        return throw_dom_err(
            agent,
            "NotSupportedError",
            "AudioWorkletProcessor name is already registered",
        );
    }
    if inner.processors.len() >= MAX_WORKLET_PROCESSORS {
        drop(inner);
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "AudioWorklet processor registration limit exceeded",
        );
    }
    let root = agent.root(ctor)?;
    inner.processors.insert(name, (ctor, root));
    Ok(Value::UNDEFINED)
}

fn worklet_add_module(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an AudioWorklet receiver");
    };
    let worklet = match agent.host_state::<AudioWorkletHandle>(obj, AUDIO_WORKLET) {
        Some(h) => Rc::clone(&h.0),
        None => return agent.type_error("expected an AudioWorklet receiver"),
    };
    let __arg0 = required_arg(agent, args, 0)?;
    let url = to_lossy(agent, __arg0)?;
    let source = match resolve_worklet_module_source(agent, &url)? {
        Ok(src) => src,
        Err((err_name, msg)) => {
            let err = dom_exception::new(agent, err_name, &msg)?;
            return rejected_promise(agent, err);
        }
    };
    if source.len() > MAX_WORKLET_MODULE_BYTES {
        let err = dom_exception::new(
            agent,
            "QuotaExceededError",
            "AudioWorklet module exceeds size limit",
        )?;
        return rejected_promise(agent, err);
    }

    let prev = with_page(agent, |_, page| {
        Ok(page.media.active_worklet.borrow_mut().replace(worklet))
    })?;
    let eval_res = agent.evaluate(&source);
    with_page(agent, |_, page| {
        *page.media.active_worklet.borrow_mut() = prev;
        Ok(())
    })?;

    match eval_res {
        Ok(_) => resolved_promise(agent, Value::UNDEFINED),
        Err(e) => {
            let err = dom_exception::new(
                agent,
                "AbortError",
                &format!("AudioWorklet module evaluation failed: {e:?}"),
            )?;
            rejected_promise(agent, err)
        }
    }
}

fn resolve_worklet_module_source(
    agent: &mut Agent,
    url: &str,
) -> JsResult<Result<String, (&'static str, String)>> {
    if let Some(rest) = url.strip_prefix("data:") {
        let Some((meta, payload)) = rest.split_once(',') else {
            return Ok(Err((
                "AbortError",
                "malformed data: URL for AudioWorklet.addModule".to_owned(),
            )));
        };
        let is_base64 = meta.split(';').any(|p| p.eq_ignore_ascii_case("base64"));
        let decoded = if is_base64 {
            match decode_base64(payload) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => {
                    return Ok(Err((
                        "AbortError",
                        "invalid base64 payload in AudioWorklet data: URL".to_owned(),
                    )));
                }
            }
        } else {
            percent_decode_str(payload)
        };
        return Ok(Ok(decoded));
    }

    if url.starts_with("blob:") {
        if let Ok(parsed) = rustic_url::Url::parse(url, None) {
            if let Some(resp) = super::blob_url::fetch(agent, &parsed, "GET")? {
                let capped = resp.body.len().min(MAX_WORKLET_MODULE_BYTES + 1);
                return Ok(Ok(
                    String::from_utf8_lossy(&resp.body[..capped]).into_owned()
                ));
            }
        }
        return Ok(Err((
            "AbortError",
            "blob: URL not found for AudioWorklet.addModule".to_owned(),
        )));
    }

    Ok(Err((
        "AbortError",
        format!("unsupported AudioWorklet module URL scheme: {url}"),
    )))
}

fn construct_worklet_node(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioWorkletNode constructor requires 'new'");
    }
    let ctx_val = required_arg(agent, args, 0)?;
    let ctx = require_audio_ctx(agent, ctx_val)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let name = to_lossy(agent, __arg1)?;
    let options = args.get(2).copied().unwrap_or(Value::UNDEFINED);

    let ctor = {
        let inner = ctx.borrow();
        let wl = inner.worklet.borrow();
        wl.processors.get(&name).map(|(v, _)| *v)
    };
    let Some(ctor) = ctor else {
        return throw_dom_err(
            agent,
            "InvalidStateError",
            &format!("AudioWorkletProcessor '{name}' is not registered"),
        );
    };

    let processor_obj = reflect_construct(agent, ctor, &[options])?;
    let processor_root = agent.root(processor_obj)?;

    alloc_node_in_ctx(
        agent,
        &ctx,
        AUDIO_WORKLET_NODE,
        1,
        1,
        AudioNodeKind::Worklet {
            processor_obj,
            _processor_root: processor_root,
        },
    )
}

// --- OfflineAudioContext 128-Sample Render-Quantum DSP Engine ---

fn offline_start_rendering(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = require_audio_ctx(agent, this)?;
    let (channels, total_frames, sample_rate) = {
        let mut inner = ctx.borrow_mut();
        if inner.offline_length == 0 {
            drop(inner);
            return agent.type_error("startRendering requires an OfflineAudioContext");
        }
        if inner.rendering_started || inner.state == ContextRunState::Closed {
            drop(inner);
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "OfflineAudioContext.startRendering() has already been called",
            )?;
            return rejected_promise(agent, err);
        }
        inner.rendering_started = true;
        inner.state = ContextRunState::Running;
        (inner.channels, inner.offline_length, inner.sample_rate)
    };

    // Sync any JS edits to attached AudioBuffers before rendering.
    let nodes_snapshot: Vec<Rc<RefCell<AudioNodeInner>>> =
        ctx.borrow().nodes.values().cloned().collect();
    for node_rc in &nodes_snapshot {
        let n = node_rc.borrow();
        if let AudioNodeKind::BufferSource {
            buffer: Some((buf_rc, _, _)),
            ..
        } = &n.kind
        {
            buf_rc.borrow_mut().sync_from_js(agent);
        }
    }

    // Build topological execution order over nodes reachable from destination,
    // breaking any feedback cycles deterministically so rendering never hangs.
    let (topo_order, incoming) = {
        let inner = ctx.borrow();
        compute_topo_order(inner.destination_id, &inner.edges)
    };

    let mut output_channels: Vec<Vec<f32>> =
        (0..channels).map(|_| vec![0.0_f32; total_frames]).collect();
    let mut node_buffers: HashMap<u64, Vec<[f32; RENDER_QUANTUM]>> = HashMap::new();
    let num_quanta = total_frames.div_ceil(RENDER_QUANTUM);
    let mut worklet_calls: usize = 0;

    for q in 0..num_quanta {
        let quantum_start = q * RENDER_QUANTUM;
        let quantum_time = quantum_start as f64 / f64::from(sample_rate);
        ctx.borrow_mut().current_time = quantum_time;
        node_buffers.clear();

        for &node_id in &topo_order {
            let Some(node_rc) = ctx.borrow().nodes.get(&node_id).cloned() else {
                continue;
            };

            // Sum all upstream node outputs into `input`.
            let mut input = vec![[0.0_f32; RENDER_QUANTUM]; channels];
            if let Some(srcs) = incoming.get(&node_id) {
                for &src_id in srcs {
                    if let Some(src_buf) = node_buffers.get(&src_id) {
                        for (ch, in_ch) in input.iter_mut().enumerate() {
                            let src_ch = &src_buf[ch.min(src_buf.len().saturating_sub(1))];
                            for i in 0..RENDER_QUANTUM {
                                in_ch[i] += src_ch[i];
                            }
                        }
                    }
                }
            }

            let mut out = vec![[0.0_f32; RENDER_QUANTUM]; channels];
            let is_worklet = matches!(node_rc.borrow().kind, AudioNodeKind::Worklet { .. });

            if is_worklet {
                let proc_obj = {
                    let n = node_rc.borrow();
                    if let AudioNodeKind::Worklet { processor_obj, .. } = &n.kind {
                        *processor_obj
                    } else {
                        Value::UNDEFINED
                    }
                };
                if worklet_calls < MAX_WORKLET_QUANTA {
                    worklet_calls += 1;
                    if let Err(err) =
                        run_worklet_quantum(agent, proc_obj, &input, &mut out, channels)
                    {
                        ctx.borrow_mut().state = ContextRunState::Closed;
                        return match err {
                            Abrupt::Throw(v) => rejected_promise(agent, v),
                            other => Err(other),
                        };
                    }
                }
            } else {
                let mut n = node_rc.borrow_mut();
                match &mut n.kind {
                    AudioNodeKind::Destination => {
                        let copy_len = (total_frames - quantum_start).min(RENDER_QUANTUM);
                        for ch in 0..channels {
                            output_channels[ch][quantum_start..quantum_start + copy_len]
                                .copy_from_slice(&input[ch][..copy_len]);
                        }
                        out = input;
                    }
                    AudioNodeKind::Gain { gain, .. } => {
                        let g = gain.borrow();
                        for i in 0..RENDER_QUANTUM {
                            let t = (quantum_start + i) as f64 / f64::from(sample_rate);
                            let gv = g.value_at(t);
                            for ch in 0..channels {
                                out[ch][i] = input[ch][i] * gv;
                            }
                        }
                    }
                    AudioNodeKind::Oscillator {
                        wave,
                        frequency,
                        detune,
                        start_time,
                        stop_time,
                        phase,
                        ..
                    } => {
                        if let Some(st) = *start_time {
                            let freq_p = frequency.borrow();
                            let det_p = detune.borrow();
                            let sr = f64::from(sample_rate);
                            let mut mono_quantum = [0.0_f32; RENDER_QUANTUM];
                            for (i, slot) in mono_quantum.iter_mut().enumerate() {
                                let t = (quantum_start + i) as f64 / sr;
                                if t < st {
                                    continue;
                                }
                                if let Some(stop) = *stop_time {
                                    if t >= stop {
                                        continue;
                                    }
                                }
                                let f0 = f64::from(freq_p.value_at(t));
                                let dt = f64::from(det_p.value_at(t));
                                let eff_freq = f0 * 2.0_f64.powf(dt / 1200.0);
                                let sample = match *wave {
                                    OscWave::Sine => (2.0 * PI * *phase).sin(),
                                    OscWave::Square => {
                                        if *phase < 0.5 {
                                            1.0
                                        } else {
                                            -1.0
                                        }
                                    }
                                    OscWave::Sawtooth => 2.0 * *phase - 1.0,
                                    OscWave::Triangle => {
                                        if *phase < 0.25 {
                                            4.0 * *phase
                                        } else if *phase < 0.75 {
                                            2.0 - 4.0 * *phase
                                        } else {
                                            4.0 * *phase - 4.0
                                        }
                                    }
                                } as f32;
                                *phase = (*phase + eff_freq / sr).rem_euclid(1.0);
                                *slot = sample;
                            }
                            for out_ch in out.iter_mut().take(channels) {
                                out_ch.copy_from_slice(&mono_quantum);
                            }
                        }
                    }
                    AudioNodeKind::BiquadFilter {
                        filter_type,
                        frequency,
                        q,
                        detune,
                        state,
                        ..
                    } => {
                        if state.len() < channels {
                            state.resize(channels, [0.0; 4]);
                        }
                        let sr = f64::from(sample_rate);
                        let nyquist = sr * 0.5;
                        let f_base = f64::from(frequency.borrow().value_at(quantum_time));
                        let dt = f64::from(detune.borrow().value_at(quantum_time));
                        let f0 = (f_base * 2.0_f64.powf(dt / 1200.0)).clamp(10.0, nyquist * 0.99);
                        let q_val =
                            f64::from(q.borrow().value_at(quantum_time)).clamp(0.0001, 1000.0);

                        let w0 = 2.0 * PI * f0 / sr;
                        let cos_w0 = w0.cos();
                        let sin_w0 = w0.sin();
                        let alpha = sin_w0 / (2.0 * q_val);
                        let (b0, b1, b2, a0, a1, a2) = match *filter_type {
                            BiquadType::Lowpass => (
                                (1.0 - cos_w0) * 0.5,
                                1.0 - cos_w0,
                                (1.0 - cos_w0) * 0.5,
                                1.0 + alpha,
                                -2.0 * cos_w0,
                                1.0 - alpha,
                            ),
                            BiquadType::Highpass => (
                                (1.0 + cos_w0) * 0.5,
                                -(1.0 + cos_w0),
                                (1.0 + cos_w0) * 0.5,
                                1.0 + alpha,
                                -2.0 * cos_w0,
                                1.0 - alpha,
                            ),
                            BiquadType::Bandpass => {
                                (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
                            }
                        };
                        let nb0 = b0 / a0;
                        let nb1 = b1 / a0;
                        let nb2 = b2 / a0;
                        let na1 = a1 / a0;
                        let na2 = a2 / a0;

                        for ch in 0..channels {
                            let st = &mut state[ch];
                            for i in 0..RENDER_QUANTUM {
                                let x0 = f64::from(input[ch][i]);
                                let y0 = nb0 * x0 + nb1 * st[0] + nb2 * st[1]
                                    - na1 * st[2]
                                    - na2 * st[3];
                                st[1] = st[0];
                                st[0] = x0;
                                st[3] = st[2];
                                st[2] = y0;
                                out[ch][i] = y0 as f32;
                            }
                        }
                    }
                    AudioNodeKind::Analyser {
                        ring, write_pos, ..
                    } => {
                        let ring_len = ring.len();
                        if ring_len > 0 {
                            let mut mono_quantum = [0.0_f32; RENDER_QUANTUM];
                            for in_ch in input.iter().take(channels) {
                                for (dst, &src) in mono_quantum.iter_mut().zip(in_ch.iter()) {
                                    *dst += src;
                                }
                            }
                            let inv_ch = 1.0 / (channels as f32);
                            for sample in mono_quantum {
                                ring[*write_pos] = sample * inv_ch;
                                *write_pos = (*write_pos + 1) % ring_len;
                            }
                        }
                        out = input;
                    }
                    AudioNodeKind::BufferSource {
                        buffer,
                        looping,
                        playback_rate,
                        start_time,
                        stop_time,
                        offset,
                        read_pos,
                        ..
                    } => {
                        if let (Some(st), Some((buf_rc, _, _))) = (*start_time, buffer.as_ref()) {
                            let buf = buf_rc.borrow();
                            let buf_len = buf.length;
                            let buf_ch = buf.channels.len();
                            if buf_len > 0 && buf_ch > 0 {
                                let rate_p = playback_rate.borrow();
                                let sr = f64::from(sample_rate);
                                let buf_sr = f64::from(buf.sample_rate);
                                if quantum_start == 0 && *read_pos == 0.0 && *offset > 0.0 {
                                    *read_pos = *offset * buf_sr;
                                }
                                let mut frame_idx = 0usize;
                                while frame_idx < RENDER_QUANTUM {
                                    let i = frame_idx;
                                    frame_idx += 1;
                                    let t = (quantum_start + i) as f64 / sr;
                                    if t < st {
                                        continue;
                                    }
                                    if let Some(stop) = *stop_time {
                                        if t >= stop {
                                            continue;
                                        }
                                    }
                                    if *read_pos >= buf_len as f64 {
                                        if *looping {
                                            *read_pos %= buf_len as f64;
                                        } else {
                                            continue;
                                        }
                                    }
                                    let idx0 = (*read_pos as usize).min(buf_len - 1);
                                    let idx1 = if idx0 + 1 < buf_len {
                                        idx0 + 1
                                    } else if *looping {
                                        0
                                    } else {
                                        idx0
                                    };
                                    let frac = (*read_pos - (*read_pos).floor()) as f32;
                                    for (ch, out_ch) in out.iter_mut().enumerate().take(channels) {
                                        let src_ch = ch.min(buf_ch - 1);
                                        let s0 = buf.channels[src_ch][idx0];
                                        let s1 = buf.channels[src_ch][idx1];
                                        out_ch[i] = s0 + (s1 - s0) * frac;
                                    }
                                    let step = f64::from(rate_p.value_at(t)) * (buf_sr / sr);
                                    *read_pos += step.max(0.0);
                                }
                            }
                        }
                    }
                    AudioNodeKind::Worklet { .. } => {}
                }
            }

            node_buffers.insert(node_id, out);
        }
    }

    {
        let mut inner = ctx.borrow_mut();
        inner.current_time = total_frames as f64 / f64::from(sample_rate);
        inner.state = ContextRunState::Closed;
    }

    let rendered = Rc::new(RefCell::new(AudioBufferData::from_channels(
        output_channels,
        sample_rate,
    )));
    let proto = prototype(agent, AUDIO_BUFFER)?;
    let buf_obj = agent.new_host_state(AUDIO_BUFFER, proto, AudioBufferHandle(rendered), 0)?;
    resolved_promise(agent, Value::object(buf_obj))
}

fn compute_topo_order(
    destination_id: u64,
    edges: &[(u64, u64)],
) -> (Vec<u64>, HashMap<u64, Vec<u64>>) {
    // 1. Reverse BFS from destination to find all reachable upstream nodes.
    let mut rev: HashMap<u64, Vec<u64>> = HashMap::new();
    for &(u, v) in edges {
        rev.entry(v).or_default().push(u);
    }
    let mut reachable = HashSet::new();
    let mut queue = VecDeque::new();
    reachable.insert(destination_id);
    queue.push_back(destination_id);
    while let Some(cur) = queue.pop_front() {
        if let Some(preds) = rev.get(&cur) {
            for &p in preds {
                if reachable.insert(p) {
                    queue.push_back(p);
                }
            }
        }
    }

    // 2. Build forward adjacency and in-degrees restricted to `reachable`.
    let mut adj: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut incoming: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut in_deg: BTreeMap<u64, usize> = BTreeMap::new();
    for &id in &reachable {
        in_deg.insert(id, 0);
    }
    for &(u, v) in edges {
        if reachable.contains(&u) && reachable.contains(&v) {
            adj.entry(u).or_default().push(v);
            incoming.entry(v).or_default().push(u);
            if let Some(d) = in_deg.get_mut(&v) {
                *d += 1;
            }
        }
    }

    // 3. Kahn's topological sort with deterministic cycle breaking.
    let mut order = Vec::with_capacity(reachable.len());
    let mut placed = HashSet::new();
    while order.len() < reachable.len() {
        let next = in_deg
            .iter()
            .find(|&(id, &deg)| deg == 0 && !placed.contains(id))
            .map(|(&id, _)| id)
            .or_else(|| {
                // Feedback cycle detected: deterministically break cycle at lowest unplaced ID.
                in_deg.keys().find(|&&id| !placed.contains(&id)).copied()
            });
        let Some(u) = next else {
            break;
        };
        placed.insert(u);
        order.push(u);
        if let Some(nbrs) = adj.get(&u) {
            for &v in nbrs {
                if let Some(d) = in_deg.get_mut(&v) {
                    *d = d.saturating_sub(1);
                }
            }
        }
    }
    (order, incoming)
}

fn run_worklet_quantum(
    agent: &mut Agent,
    processor_obj: Value,
    input: &[[f32; RENDER_QUANTUM]],
    output: &mut [[f32; RENDER_QUANTUM]],
    channels: usize,
) -> JsResult<()> {
    let Some(proc_id) = processor_obj.as_object() else {
        return Ok(());
    };
    let process_k = agent.heap.key("process")?;
    let process_fn = agent.get(proc_id, process_k)?;
    if !agent.is_callable(process_fn) {
        return Ok(());
    }

    // Build `inputs = [[Float32Array(128), ...]]`
    let in_bus = agent.new_array()?;
    for (ch, ch_samples) in input.iter().enumerate().take(channels) {
        let arr = make_float32_array(agent, ch_samples)?;
        let k = agent.heap.key(&ch.to_string())?;
        agent.create_data_property_or_throw(in_bus, k, arr)?;
    }
    let inputs = agent.new_array()?;
    let k0 = agent.heap.key("0")?;
    agent.create_data_property_or_throw(inputs, k0, Value::object(in_bus))?;

    // Build `outputs = [[Float32Array(128), ...]]`
    let out_bus = agent.new_array()?;
    let mut out_f32_arrays = Vec::with_capacity(channels);
    let zeros = [0.0_f32; RENDER_QUANTUM];
    for ch in 0..channels {
        let arr = make_float32_array(agent, &zeros)?;
        let k = agent.heap.key(&ch.to_string())?;
        agent.create_data_property_or_throw(out_bus, k, arr)?;
        out_f32_arrays.push(arr);
    }
    let outputs = agent.new_array()?;
    agent.create_data_property_or_throw(outputs, k0, Value::object(out_bus))?;

    let params = agent.new_object()?;
    let _ = agent.call(
        process_fn,
        processor_obj,
        &[
            Value::object(inputs),
            Value::object(outputs),
            Value::object(params),
        ],
    )?;

    // Read samples back from `outputs[0][ch]`.
    for (ch, arr_val) in out_f32_arrays.into_iter().enumerate() {
        if let Ok(src) = agent.web_buffer_source(arr_val) {
            let bytes = agent.web_buffer_bytes(src);
            let count = RENDER_QUANTUM.min(bytes.len() / 4);
            for (i, dst) in output[ch].iter_mut().enumerate().take(count) {
                let off = i * 4;
                *dst = f32::from_le_bytes([
                    bytes[off],
                    bytes[off + 1],
                    bytes[off + 2],
                    bytes[off + 3],
                ]);
            }
        }
    }

    Ok(())
}

// ===========================================================================
// PART 2: WEBCODECS & MEDIA CAPABILITIES (`media.webcodecs`)
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoPixelFormat {
    I420,
    Nv12,
    Rgba,
    Rgbx,
    Bgra,
    Bgrx,
}

impl VideoPixelFormat {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "I420" => Some(Self::I420),
            "NV12" => Some(Self::Nv12),
            "RGBA" => Some(Self::Rgba),
            "RGBX" => Some(Self::Rgbx),
            "BGRA" => Some(Self::Bgra),
            "BGRX" => Some(Self::Bgrx),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::I420 => "I420",
            Self::Nv12 => "NV12",
            Self::Rgba => "RGBA",
            Self::Rgbx => "RGBX",
            Self::Bgra => "BGRA",
            Self::Bgrx => "BGRX",
        }
    }

    fn allocation_size(self, width: u32, height: u32) -> Option<usize> {
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        match self {
            Self::Rgba | Self::Rgbx | Self::Bgra | Self::Bgrx => w.checked_mul(h)?.checked_mul(4),
            Self::I420 | Self::Nv12 => {
                let y = w.checked_mul(h)?;
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                let uv = cw.checked_mul(ch)?.checked_mul(2)?;
                y.checked_add(uv)
            }
        }
    }
}

struct VideoFrameInner {
    coded_width: u32,
    coded_height: u32,
    format: Option<VideoPixelFormat>,
    timestamp: i64,
    duration: Option<u64>,
    data: Vec<u8>,
    closed: bool,
}

struct VideoFrameHandle(Rc<RefCell<VideoFrameInner>>);

fn require_video_frame(agent: &mut Agent, val: Value) -> JsResult<Rc<RefCell<VideoFrameInner>>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected a VideoFrame");
    };
    match agent.host_state::<VideoFrameHandle>(obj, VIDEO_FRAME) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a VideoFrame"),
    }
}

fn construct_video_frame(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("VideoFrame constructor requires 'new'");
    }
    let data_val = required_arg(agent, args, 0)?;
    let init_val = required_arg(agent, args, 1)?;
    if !agent.is_web_buffer_source(data_val) {
        return agent.type_error("VideoFrame data must be a BufferSource");
    }
    let Some(init_obj) = init_val.as_object() else {
        return agent.type_error("VideoFrame init must be an object");
    };
    let fmt_str = read_required_string(agent, init_obj, "format")?;
    let Some(fmt) = VideoPixelFormat::parse(&fmt_str) else {
        return agent.type_error(&format!("unsupported VideoPixelFormat '{fmt_str}'"));
    };
    let coded_width = read_required_u32(agent, init_obj, "codedWidth")?;
    let coded_height = read_required_u32(agent, init_obj, "codedHeight")?;
    if coded_width == 0
        || coded_height == 0
        || coded_width > MAX_FRAME_DIM
        || coded_height > MAX_FRAME_DIM
    {
        return agent.type_error("VideoFrame dimensions out of allowed range");
    }
    let ts_k = agent.heap.key("timestamp")?;
    let ts_v = agent.get(init_obj, ts_k)?;
    if ts_v == Value::UNDEFINED {
        return agent.type_error("VideoFrame init requires timestamp");
    }
    let ts_f = agent.to_number(ts_v)?;
    if !ts_f.is_finite() {
        return agent.type_error("VideoFrame timestamp must be finite");
    }
    let timestamp = ts_f.trunc() as i64;
    let duration = read_optional_u64(agent, init_obj, "duration")?;

    let Some(required_bytes) = fmt.allocation_size(coded_width, coded_height) else {
        return range_error(agent, "VideoFrame allocation size overflow");
    };
    if required_bytes > MAX_FRAME_BYTES {
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "VideoFrame exceeds maximum byte budget",
        );
    }
    let src = agent.web_buffer_source(data_val)?;
    let raw_len = agent.web_buffer_bytes(src).len();
    if raw_len < required_bytes {
        return agent.type_error("VideoFrame buffer is smaller than required allocationSize");
    }
    let data = agent.web_buffer_bytes(src)[..required_bytes].to_vec();

    let inner = Rc::new(RefCell::new(VideoFrameInner {
        coded_width,
        coded_height,
        format: Some(fmt),
        timestamp,
        duration,
        data,
        closed: false,
    }));
    let proto = prototype(agent, VIDEO_FRAME)?;
    let obj = agent.new_host_state(VIDEO_FRAME, proto, VideoFrameHandle(inner), required_bytes)?;
    Ok(Value::object(obj))
}

fn vf_coded_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let inner = f.borrow();
    Ok(Value::number(if inner.closed {
        0.0
    } else {
        f64::from(inner.coded_width)
    }))
}

fn vf_coded_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let inner = f.borrow();
    Ok(Value::number(if inner.closed {
        0.0
    } else {
        f64::from(inner.coded_height)
    }))
}

fn vf_format(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let inner = f.borrow();
    if inner.closed {
        return Ok(Value::NULL);
    }
    match inner.format {
        Some(fmt) => Ok(Value::string(agent.heap.intern_str(fmt.as_str())?)),
        None => Ok(Value::NULL),
    }
}

fn vf_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    Ok(Value::number(f.borrow().timestamp as f64))
}

fn vf_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let inner = f.borrow();
    if inner.closed {
        return Ok(Value::NULL);
    }
    Ok(inner
        .duration
        .map_or(Value::NULL, |d| Value::number(d as f64)))
}

fn vf_allocation_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let inner = f.borrow();
    if inner.closed {
        drop(inner);
        return throw_dom_err(agent, "InvalidStateError", "VideoFrame is closed");
    }
    Ok(Value::number(inner.data.len() as f64))
}

fn vf_copy_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let (closed, data_clone, width) = {
        let inner = f.borrow();
        (inner.closed, inner.data.clone(), inner.coded_width)
    };
    if closed {
        let err = dom_exception::new(agent, "InvalidStateError", "VideoFrame is closed")?;
        return rejected_promise(agent, err);
    }
    let Some(view) = agent.web_view(dst_val) else {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "copyTo destination must be an ArrayBufferView",
        )?;
        return rejected_promise(agent, err);
    };
    if view.byte_length < data_clone.len() {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "copyTo destination buffer is too small",
        )?;
        return rejected_promise(agent, err);
    }
    if !data_clone.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, &data_clone)?;
    }
    let layout = agent.new_array()?;
    let plane = agent.new_object()?;
    set_data_prop(agent, plane, "offset", Value::number(0.0))?;
    set_data_prop(
        agent,
        plane,
        "stride",
        Value::number(f64::from(width) * 4.0),
    )?;
    let k0 = agent.heap.key("0")?;
    agent.create_data_property_or_throw(layout, k0, Value::object(plane))?;
    resolved_promise(agent, Value::object(layout))
}

fn vf_clone(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let cloned = {
        let inner = f.borrow();
        if inner.closed {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "cannot clone a closed VideoFrame",
            );
        }
        VideoFrameInner {
            coded_width: inner.coded_width,
            coded_height: inner.coded_height,
            format: inner.format,
            timestamp: inner.timestamp,
            duration: inner.duration,
            data: inner.data.clone(),
            closed: false,
        }
    };
    let byte_len = cloned.data.len();
    let proto = prototype(agent, VIDEO_FRAME)?;
    let obj = agent.new_host_state(
        VIDEO_FRAME,
        proto,
        VideoFrameHandle(Rc::new(RefCell::new(cloned))),
        byte_len,
    )?;
    Ok(Value::object(obj))
}

fn vf_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let f = require_video_frame(agent, this)?;
    let mut inner = f.borrow_mut();
    inner.closed = true;
    inner.format = None;
    inner.data.clear();
    inner.data.shrink_to_fit();
    Ok(Value::UNDEFINED)
}

// --- AudioData ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioSampleFormat {
    U8,
    S16,
    S32,
    F32,
    U8Planar,
    S16Planar,
    S32Planar,
    F32Planar,
}

impl AudioSampleFormat {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "u8" => Some(Self::U8),
            "s16" => Some(Self::S16),
            "s32" => Some(Self::S32),
            "f32" => Some(Self::F32),
            "u8-planar" => Some(Self::U8Planar),
            "s16-planar" => Some(Self::S16Planar),
            "s32-planar" => Some(Self::S32Planar),
            "f32-planar" => Some(Self::F32Planar),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::S16 => "s16",
            Self::S32 => "s32",
            Self::F32 => "f32",
            Self::U8Planar => "u8-planar",
            Self::S16Planar => "s16-planar",
            Self::S32Planar => "s32-planar",
            Self::F32Planar => "f32-planar",
        }
    }

    fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::U8Planar => 1,
            Self::S16 | Self::S16Planar => 2,
            Self::S32 | Self::S32Planar | Self::F32 | Self::F32Planar => 4,
        }
    }

    fn is_planar(self) -> bool {
        matches!(
            self,
            Self::U8Planar | Self::S16Planar | Self::S32Planar | Self::F32Planar
        )
    }
}

struct AudioDataInner {
    format: Option<AudioSampleFormat>,
    sample_rate: f32,
    number_of_frames: u32,
    number_of_channels: u32,
    timestamp: i64,
    data: Vec<u8>,
    closed: bool,
}

struct AudioDataHandle(Rc<RefCell<AudioDataInner>>);

fn require_audio_data(agent: &mut Agent, val: Value) -> JsResult<Rc<RefCell<AudioDataInner>>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected an AudioData");
    };
    match agent.host_state::<AudioDataHandle>(obj, AUDIO_DATA) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioData"),
    }
}

fn construct_audio_data(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioData constructor requires 'new'");
    }
    let a0 = required_arg(agent, args, 0)?;
    let Some(init) = a0.as_object() else {
        return agent.type_error("AudioData init must be an object");
    };
    let fmt_s = read_required_string(agent, init, "format")?;
    let Some(fmt) = AudioSampleFormat::parse(&fmt_s) else {
        return agent.type_error(&format!("unsupported AudioSampleFormat '{fmt_s}'"));
    };
    let sr_k = agent.heap.key("sampleRate")?;
    let sr_v = agent.get(init, sr_k)?;
    if sr_v == Value::UNDEFINED {
        return agent.type_error("AudioData init requires sampleRate");
    }
    let sample_rate = {
        let __sr = agent.to_number(sr_v)?;
        validate_sample_rate(agent, __sr)?
    };
    let number_of_frames = read_required_u32(agent, init, "numberOfFrames")?;
    let number_of_channels = read_required_u32(agent, init, "numberOfChannels")?;
    if number_of_frames == 0 || number_of_frames > MAX_AUDIO_DATA_FRAMES {
        return agent.type_error("AudioData numberOfFrames out of range");
    }
    if number_of_channels == 0 || number_of_channels as usize > MAX_CHANNELS {
        return agent.type_error("AudioData numberOfChannels out of range");
    }
    let ts_k = agent.heap.key("timestamp")?;
    let ts_v = agent.get(init, ts_k)?;
    if ts_v == Value::UNDEFINED {
        return agent.type_error("AudioData init requires timestamp");
    }
    let ts_f = agent.to_number(ts_v)?;
    if !ts_f.is_finite() {
        return agent.type_error("AudioData timestamp must be finite");
    }
    let timestamp = ts_f.trunc() as i64;

    let data_k = agent.heap.key("data")?;
    let data_v = agent.get(init, data_k)?;
    if !agent.is_web_buffer_source(data_v) {
        return agent.type_error("AudioData init.data must be a BufferSource");
    }
    let Some(required) = (number_of_frames as usize)
        .checked_mul(number_of_channels as usize)
        .and_then(|n| n.checked_mul(fmt.bytes_per_sample()))
    else {
        return range_error(agent, "AudioData size overflow");
    };
    if required > MAX_AUDIO_DATA_BYTES {
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "AudioData exceeds maximum byte budget",
        );
    }
    let src = agent.web_buffer_source(data_v)?;
    let raw_len = agent.web_buffer_bytes(src).len();
    if raw_len < required {
        return agent.type_error("AudioData buffer is smaller than required size");
    }
    let data = agent.web_buffer_bytes(src)[..required].to_vec();

    let inner = Rc::new(RefCell::new(AudioDataInner {
        format: Some(fmt),
        sample_rate,
        number_of_frames,
        number_of_channels,
        timestamp,
        data,
        closed: false,
    }));
    let proto = prototype(agent, AUDIO_DATA)?;
    let obj = agent.new_host_state(AUDIO_DATA, proto, AudioDataHandle(inner), required)?;
    Ok(Value::object(obj))
}

fn ad_format(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    if inner.closed {
        return Ok(Value::NULL);
    }
    match inner.format {
        Some(f) => Ok(Value::string(agent.heap.intern_str(f.as_str())?)),
        None => Ok(Value::NULL),
    }
}

fn ad_sample_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    Ok(Value::number(if inner.closed {
        0.0
    } else {
        f64::from(inner.sample_rate)
    }))
}

fn ad_number_of_frames(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    Ok(Value::number(if inner.closed {
        0.0
    } else {
        f64::from(inner.number_of_frames)
    }))
}

fn ad_number_of_channels(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    Ok(Value::number(if inner.closed {
        0.0
    } else {
        f64::from(inner.number_of_channels)
    }))
}

fn ad_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    Ok(Value::number(a.borrow().timestamp as f64))
}

fn ad_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    if inner.closed || inner.sample_rate <= 0.0 {
        return Ok(Value::number(0.0));
    }
    let us =
        (f64::from(inner.number_of_frames) * 1_000_000.0 / f64::from(inner.sample_rate)).trunc();
    Ok(Value::number(us))
}

fn audio_data_slice_range(
    agent: &mut Agent,
    inner: &AudioDataInner,
    opts_val: Value,
) -> JsResult<(usize, usize)> {
    let fmt = inner.format.expect("open AudioData has format");
    let (plane_index, frame_offset, frame_count_opt) = if let Some(opts) = opts_val.as_object() {
        let plane = read_optional_u32(agent, opts, "planeIndex")?.unwrap_or(0);
        let offset = read_optional_u32(agent, opts, "frameOffset")?.unwrap_or(0);
        let count = read_optional_u32(agent, opts, "frameCount")?;
        (plane, offset, count)
    } else {
        (0, 0, None)
    };
    if fmt.is_planar() {
        if plane_index >= inner.number_of_channels {
            return range_error(agent, "AudioData planeIndex out of bounds");
        }
    } else if plane_index != 0 {
        return range_error(agent, "interleaved AudioData planeIndex must be 0");
    }
    if frame_offset > inner.number_of_frames {
        return range_error(agent, "AudioData frameOffset exceeds numberOfFrames");
    }
    let remaining = inner.number_of_frames - frame_offset;
    let count = frame_count_opt.unwrap_or(remaining);
    if count > remaining {
        return range_error(agent, "AudioData frameCount exceeds available frames");
    }
    let bps = fmt.bytes_per_sample();
    if fmt.is_planar() {
        let plane_bytes = (inner.number_of_frames as usize) * bps;
        let start = (plane_index as usize) * plane_bytes + (frame_offset as usize) * bps;
        let len = (count as usize) * bps;
        Ok((start, len))
    } else {
        let frame_bytes = (inner.number_of_channels as usize) * bps;
        let start = (frame_offset as usize) * frame_bytes;
        let len = (count as usize) * frame_bytes;
        Ok((start, len))
    }
}

fn ad_allocation_size(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let inner = a.borrow();
    if inner.closed {
        drop(inner);
        return throw_dom_err(agent, "InvalidStateError", "AudioData is closed");
    }
    let opts = args.first().copied().unwrap_or(Value::UNDEFINED);
    let (_, len) = audio_data_slice_range(agent, &inner, opts)?;
    Ok(Value::number(len as f64))
}

fn ad_copy_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let dst_val = required_arg(agent, args, 0)?;
    let opts = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("AudioData.copyTo destination must be an ArrayBufferView");
    };
    let slice = {
        let inner = a.borrow();
        if inner.closed {
            drop(inner);
            return throw_dom_err(agent, "InvalidStateError", "AudioData is closed");
        }
        let (start, len) = audio_data_slice_range(agent, &inner, opts)?;
        if view.byte_length < len {
            drop(inner);
            return range_error(agent, "AudioData.copyTo destination buffer is too small");
        }
        inner.data[start..start + len].to_vec()
    };
    if !slice.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, &slice)?;
    }
    Ok(Value::UNDEFINED)
}

fn ad_clone(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let cloned = {
        let inner = a.borrow();
        if inner.closed {
            drop(inner);
            return throw_dom_err(agent, "InvalidStateError", "cannot clone closed AudioData");
        }
        AudioDataInner {
            format: inner.format,
            sample_rate: inner.sample_rate,
            number_of_frames: inner.number_of_frames,
            number_of_channels: inner.number_of_channels,
            timestamp: inner.timestamp,
            data: inner.data.clone(),
            closed: false,
        }
    };
    let byte_len = cloned.data.len();
    let proto = prototype(agent, AUDIO_DATA)?;
    let obj = agent.new_host_state(
        AUDIO_DATA,
        proto,
        AudioDataHandle(Rc::new(RefCell::new(cloned))),
        byte_len,
    )?;
    Ok(Value::object(obj))
}

fn ad_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_audio_data(agent, this)?;
    let mut inner = a.borrow_mut();
    inner.closed = true;
    inner.format = None;
    inner.data.clear();
    inner.data.shrink_to_fit();
    Ok(Value::UNDEFINED)
}

// --- EncodedVideoChunk & EncodedAudioChunk ---

struct EncodedChunkData {
    chunk_type: &'static str,
    timestamp: i64,
    duration: Option<u64>,
    data: Vec<u8>,
}

struct EncodedVideoChunkHandle(Rc<EncodedChunkData>);
struct EncodedAudioChunkHandle(Rc<EncodedChunkData>);

fn parse_chunk_init(agent: &mut Agent, args: &[Value]) -> JsResult<EncodedChunkData> {
    let a0 = required_arg(agent, args, 0)?;
    let Some(init) = a0.as_object() else {
        return agent.type_error("EncodedChunk init must be an object");
    };
    let ty_s = read_required_string(agent, init, "type")?;
    let chunk_type = match ty_s.as_str() {
        "key" => "key",
        "delta" => "delta",
        _ => return agent.type_error(&format!("invalid EncodedChunk type '{ty_s}'")),
    };
    let ts_k = agent.heap.key("timestamp")?;
    let ts_v = agent.get(init, ts_k)?;
    if ts_v == Value::UNDEFINED {
        return agent.type_error("EncodedChunk init requires timestamp");
    }
    let ts_f = agent.to_number(ts_v)?;
    if !ts_f.is_finite() {
        return agent.type_error("EncodedChunk timestamp must be finite");
    }
    let timestamp = ts_f.trunc() as i64;
    let duration = read_optional_u64(agent, init, "duration")?;
    let data_k = agent.heap.key("data")?;
    let data_v = agent.get(init, data_k)?;
    if !agent.is_web_buffer_source(data_v) {
        return agent.type_error("EncodedChunk init.data must be a BufferSource");
    }
    let src = agent.web_buffer_source(data_v)?;
    let raw_len = agent.web_buffer_bytes(src).len();
    if raw_len > MAX_CHUNK_BYTES {
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "EncodedChunk exceeds maximum byte size",
        );
    }
    let data = agent.web_buffer_bytes(src).to_vec();
    Ok(EncodedChunkData {
        chunk_type,
        timestamp,
        duration,
        data,
    })
}

fn construct_encoded_video_chunk(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("EncodedVideoChunk constructor requires 'new'");
    }
    let chunk = parse_chunk_init(agent, args)?;
    let len = chunk.data.len();
    let proto = prototype(agent, ENCODED_VIDEO_CHUNK)?;
    let obj = agent.new_host_state(
        ENCODED_VIDEO_CHUNK,
        proto,
        EncodedVideoChunkHandle(Rc::new(chunk)),
        len,
    )?;
    Ok(Value::object(obj))
}

fn construct_encoded_audio_chunk(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("EncodedAudioChunk constructor requires 'new'");
    }
    let chunk = parse_chunk_init(agent, args)?;
    let len = chunk.data.len();
    let proto = prototype(agent, ENCODED_AUDIO_CHUNK)?;
    let obj = agent.new_host_state(
        ENCODED_AUDIO_CHUNK,
        proto,
        EncodedAudioChunkHandle(Rc::new(chunk)),
        len,
    )?;
    Ok(Value::object(obj))
}

fn require_evc(agent: &mut Agent, val: Value) -> JsResult<Rc<EncodedChunkData>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected an EncodedVideoChunk");
    };
    match agent.host_state::<EncodedVideoChunkHandle>(obj, ENCODED_VIDEO_CHUNK) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an EncodedVideoChunk"),
    }
}

fn require_eac(agent: &mut Agent, val: Value) -> JsResult<Rc<EncodedChunkData>> {
    let Some(obj) = val.as_object() else {
        return agent.type_error("expected an EncodedAudioChunk");
    };
    match agent.host_state::<EncodedAudioChunkHandle>(obj, ENCODED_AUDIO_CHUNK) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an EncodedAudioChunk"),
    }
}

fn evc_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let c = require_evc(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(c.chunk_type)?))
}

fn evc_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(require_evc(agent, this)?.timestamp as f64))
}

fn evc_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(require_evc(agent, this)?
        .duration
        .map_or(Value::NULL, |d| Value::number(d as f64)))
}

fn evc_byte_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(require_evc(agent, this)?.data.len() as f64))
}

fn evc_copy_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let c = require_evc(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    copy_chunk_to(agent, &c.data, __arg0)
}

fn eac_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let c = require_eac(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(c.chunk_type)?))
}

fn eac_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(require_eac(agent, this)?.timestamp as f64))
}

fn eac_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(require_eac(agent, this)?
        .duration
        .map_or(Value::NULL, |d| Value::number(d as f64)))
}

fn eac_byte_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(require_eac(agent, this)?.data.len() as f64))
}

fn eac_copy_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let c = require_eac(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    copy_chunk_to(agent, &c.data, __arg0)
}

fn copy_chunk_to(agent: &mut Agent, data: &[u8], dst_val: Value) -> JsResult<Value> {
    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("copyTo destination must be an ArrayBufferView");
    };
    if view.byte_length < data.len() {
        return agent.type_error("copyTo destination buffer is too small");
    }
    if !data.is_empty() {
        write_bytes_to_view(agent, view.buffer, view.byte_offset, data)?;
    }
    Ok(Value::UNDEFINED)
}

// --- Codec Support Policy ---

fn is_supported_video_codec(codec: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    c == "vp8"
        || c.starts_with("vp09.")
        || c == "vp9"
        || c.starts_with("av01.")
        || c.starts_with("avc1.")
        || c.starts_with("avc3.")
}

fn is_supported_audio_codec(codec: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    c == "opus"
        || c == "flac"
        || c == "pcm"
        || c == "f32"
        || c == "mp3"
        || c == "vorbis"
        || c.starts_with("mp4a.")
}

// --- VideoDecoder / VideoEncoder / AudioDecoder / AudioEncoder ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodecState {
    Unconfigured,
    Configured,
    Closed,
}

impl CodecState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unconfigured => "unconfigured",
            Self::Configured => "configured",
            Self::Closed => "closed",
        }
    }
}

struct CodecEngineInner {
    state: CodecState,
    output_cb: Option<(Value, HostRoot)>,
    error_cb: Option<(Value, HostRoot)>,
    require_key_chunk: bool,
    width: u32,
    height: u32,
    sample_rate: f32,
    channels: u32,
    queue_size: u32,
}

struct VideoDecoderHandle(Rc<RefCell<CodecEngineInner>>);
struct VideoEncoderHandle(Rc<RefCell<CodecEngineInner>>);
struct AudioDecoderHandle(Rc<RefCell<CodecEngineInner>>);
struct AudioEncoderHandle(Rc<RefCell<CodecEngineInner>>);

fn parse_codec_init(agent: &mut Agent, args: &[Value]) -> JsResult<CodecEngineInner> {
    let a0 = required_arg(agent, args, 0)?;
    let Some(init) = a0.as_object() else {
        return agent.type_error("Codec init must be an object");
    };
    let out_k = agent.heap.key("output")?;
    let out_v = agent.get(init, out_k)?;
    if !agent.is_callable(out_v) {
        return agent.type_error("Codec init.output must be a function");
    }
    let err_k = agent.heap.key("error")?;
    let err_v = agent.get(init, err_k)?;
    if !agent.is_callable(err_v) {
        return agent.type_error("Codec init.error must be a function");
    }
    let out_root = agent.root(out_v)?;
    let err_root = agent.root(err_v)?;
    Ok(CodecEngineInner {
        state: CodecState::Unconfigured,
        output_cb: Some((out_v, out_root)),
        error_cb: Some((err_v, err_root)),
        require_key_chunk: true,
        width: 16,
        height: 16,
        sample_rate: DEFAULT_SAMPLE_RATE,
        channels: 2,
        queue_size: 0,
    })
}

fn construct_video_decoder(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("VideoDecoder constructor requires 'new'");
    }
    let inner = Rc::new(RefCell::new(parse_codec_init(agent, args)?));
    let proto = prototype(agent, VIDEO_DECODER)?;
    let obj = agent.new_host_state(VIDEO_DECODER, proto, VideoDecoderHandle(inner), 0)?;
    Ok(Value::object(obj))
}

fn construct_video_encoder(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("VideoEncoder constructor requires 'new'");
    }
    let inner = Rc::new(RefCell::new(parse_codec_init(agent, args)?));
    let proto = prototype(agent, VIDEO_ENCODER)?;
    let obj = agent.new_host_state(VIDEO_ENCODER, proto, VideoEncoderHandle(inner), 0)?;
    Ok(Value::object(obj))
}

fn construct_audio_decoder(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioDecoder constructor requires 'new'");
    }
    let inner = Rc::new(RefCell::new(parse_codec_init(agent, args)?));
    let proto = prototype(agent, AUDIO_DECODER)?;
    let obj = agent.new_host_state(AUDIO_DECODER, proto, AudioDecoderHandle(inner), 0)?;
    Ok(Value::object(obj))
}

fn construct_audio_encoder(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("AudioEncoder constructor requires 'new'");
    }
    let inner = Rc::new(RefCell::new(parse_codec_init(agent, args)?));
    let proto = prototype(agent, AUDIO_ENCODER)?;
    let obj = agent.new_host_state(AUDIO_ENCODER, proto, AudioEncoderHandle(inner), 0)?;
    Ok(Value::object(obj))
}

fn require_vdec(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<CodecEngineInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a VideoDecoder receiver");
    };
    match agent.host_state::<VideoDecoderHandle>(obj, VIDEO_DECODER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a VideoDecoder receiver"),
    }
}

fn require_venc(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<CodecEngineInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a VideoEncoder receiver");
    };
    match agent.host_state::<VideoEncoderHandle>(obj, VIDEO_ENCODER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a VideoEncoder receiver"),
    }
}

fn require_adec(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<CodecEngineInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an AudioDecoder receiver");
    };
    match agent.host_state::<AudioDecoderHandle>(obj, AUDIO_DECODER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioDecoder receiver"),
    }
}

fn require_aenc(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<CodecEngineInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an AudioEncoder receiver");
    };
    match agent.host_state::<AudioEncoderHandle>(obj, AUDIO_ENCODER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected an AudioEncoder receiver"),
    }
}

fn vdec_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_vdec(agent, this)?.borrow().state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn vdec_queue_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        require_vdec(agent, this)?.borrow().queue_size,
    )))
}

fn venc_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_venc(agent, this)?.borrow().state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn venc_queue_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        require_venc(agent, this)?.borrow().queue_size,
    )))
}

fn adec_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_adec(agent, this)?.borrow().state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn adec_queue_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        require_adec(agent, this)?.borrow().queue_size,
    )))
}

fn aenc_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_aenc(agent, this)?.borrow().state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn aenc_queue_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        require_aenc(agent, this)?.borrow().queue_size,
    )))
}

fn configure_video_codec(
    agent: &mut Agent,
    engine: &Rc<RefCell<CodecEngineInner>>,
    args: &[Value],
) -> JsResult<Value> {
    if engine.borrow().state == CodecState::Closed {
        return throw_dom_err(agent, "InvalidStateError", "Video codec is closed");
    }
    let a0 = required_arg(agent, args, 0)?;
    let Some(cfg) = a0.as_object() else {
        return agent.type_error("codec config must be an object");
    };
    let codec = read_required_string(agent, cfg, "codec")?;
    if !is_supported_video_codec(&codec) {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            &format!("unsupported video codec '{codec}'"),
        );
    }
    let width = read_optional_u32(agent, cfg, "codedWidth")?
        .or(read_optional_u32(agent, cfg, "width")?)
        .unwrap_or(16)
        .clamp(1, MAX_FRAME_DIM);
    let height = read_optional_u32(agent, cfg, "codedHeight")?
        .or(read_optional_u32(agent, cfg, "height")?)
        .unwrap_or(16)
        .clamp(1, MAX_FRAME_DIM);
    let mut inner = engine.borrow_mut();
    inner.width = width;
    inner.height = height;
    inner.state = CodecState::Configured;
    inner.require_key_chunk = true;
    Ok(Value::UNDEFINED)
}

fn configure_audio_codec(
    agent: &mut Agent,
    engine: &Rc<RefCell<CodecEngineInner>>,
    args: &[Value],
) -> JsResult<Value> {
    if engine.borrow().state == CodecState::Closed {
        return throw_dom_err(agent, "InvalidStateError", "Audio codec is closed");
    }
    let a0 = required_arg(agent, args, 0)?;
    let Some(cfg) = a0.as_object() else {
        return agent.type_error("codec config must be an object");
    };
    let codec = read_required_string(agent, cfg, "codec")?;
    if !is_supported_audio_codec(&codec) {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            &format!("unsupported audio codec '{codec}'"),
        );
    }
    let sr = match read_optional_u32(agent, cfg, "sampleRate")? {
        Some(v) => validate_sample_rate(agent, f64::from(v))?,
        None => DEFAULT_SAMPLE_RATE,
    };
    let ch = read_optional_u32(agent, cfg, "numberOfChannels")?
        .unwrap_or(2)
        .clamp(1, MAX_CHANNELS as u32);
    let mut inner = engine.borrow_mut();
    inner.sample_rate = sr;
    inner.channels = ch;
    inner.state = CodecState::Configured;
    inner.require_key_chunk = true;
    Ok(Value::UNDEFINED)
}

fn vdec_configure(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_vdec(agent, this)?;
    configure_video_codec(agent, &e, args)
}

fn venc_configure(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_venc(agent, this)?;
    configure_video_codec(agent, &e, args)
}

fn adec_configure(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_adec(agent, this)?;
    configure_audio_codec(agent, &e, args)
}

fn aenc_configure(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_aenc(agent, this)?;
    configure_audio_codec(agent, &e, args)
}

fn vdec_decode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_vdec(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let chunk = require_evc(agent, __arg0)?;
    let (width, height, output_cb) = {
        let mut inner = e.borrow_mut();
        if inner.state != CodecState::Configured {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "VideoDecoder must be configured before decode()",
            );
        }
        if inner.require_key_chunk {
            if chunk.chunk_type != "key" {
                drop(inner);
                return throw_dom_err(
                    agent,
                    "DataError",
                    "first chunk after configure/reset must be a key chunk",
                );
            }
            inner.require_key_chunk = false;
        }
        (
            inner.width,
            inner.height,
            inner.output_cb.as_ref().map(|(v, _)| *v),
        )
    };
    let byte_len = VideoPixelFormat::Rgba
        .allocation_size(width, height)
        .unwrap_or(64)
        .min(MAX_FRAME_BYTES);
    let mut pixels = vec![0_u8; byte_len];
    let copy_len = chunk.data.len().min(byte_len);
    pixels[..copy_len].copy_from_slice(&chunk.data[..copy_len]);
    let frame_inner = Rc::new(RefCell::new(VideoFrameInner {
        coded_width: width,
        coded_height: height,
        format: Some(VideoPixelFormat::Rgba),
        timestamp: chunk.timestamp,
        duration: chunk.duration,
        data: pixels,
        closed: false,
    }));
    let proto = prototype(agent, VIDEO_FRAME)?;
    let frame_obj =
        agent.new_host_state(VIDEO_FRAME, proto, VideoFrameHandle(frame_inner), byte_len)?;
    if let Some(cb) = output_cb {
        let _ = agent.call(cb, Value::UNDEFINED, &[Value::object(frame_obj)])?;
    }
    Ok(Value::UNDEFINED)
}

fn venc_encode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_venc(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let frame = require_video_frame(agent, __arg0)?;
    let key_frame_opt = match args.get(1).copied() {
        Some(v) if v.as_object().is_some() => {
            read_optional_bool(agent, v.as_object().expect("object"), "keyFrame")?
        }
        _ => false,
    };
    let (timestamp, duration, bytes) = {
        let f = frame.borrow();
        if f.closed {
            drop(f);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "cannot encode closed VideoFrame",
            );
        }
        (f.timestamp, f.duration, f.data.clone())
    };
    let (chunk_type, output_cb) = {
        let mut inner = e.borrow_mut();
        if inner.state != CodecState::Configured {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "VideoEncoder must be configured before encode()",
            );
        }
        let is_key = inner.require_key_chunk || key_frame_opt;
        inner.require_key_chunk = false;
        (
            if is_key { "key" } else { "delta" },
            inner.output_cb.as_ref().map(|(v, _)| *v),
        )
    };
    let len = bytes.len();
    let chunk = Rc::new(EncodedChunkData {
        chunk_type,
        timestamp,
        duration,
        data: bytes,
    });
    let proto = prototype(agent, ENCODED_VIDEO_CHUNK)?;
    let chunk_obj = agent.new_host_state(
        ENCODED_VIDEO_CHUNK,
        proto,
        EncodedVideoChunkHandle(chunk),
        len,
    )?;
    if let Some(cb) = output_cb {
        let _ = agent.call(cb, Value::UNDEFINED, &[Value::object(chunk_obj)])?;
    }
    Ok(Value::UNDEFINED)
}

fn adec_decode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_adec(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let chunk = require_eac(agent, __arg0)?;
    let (sample_rate, channels, output_cb) = {
        let mut inner = e.borrow_mut();
        if inner.state != CodecState::Configured {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "AudioDecoder must be configured before decode()",
            );
        }
        if inner.require_key_chunk {
            if chunk.chunk_type != "key" {
                drop(inner);
                return throw_dom_err(
                    agent,
                    "DataError",
                    "first chunk after configure/reset must be a key chunk",
                );
            }
            inner.require_key_chunk = false;
        }
        (
            inner.sample_rate,
            inner.channels,
            inner.output_cb.as_ref().map(|(v, _)| *v),
        )
    };
    let frame_bytes = (channels as usize) * 4;
    let num_frames = (chunk.data.len() / frame_bytes).max(1) as u32;
    let total_bytes = (num_frames as usize) * frame_bytes;
    let mut pcm = vec![0_u8; total_bytes];
    let copy_len = chunk.data.len().min(total_bytes);
    pcm[..copy_len].copy_from_slice(&chunk.data[..copy_len]);
    let ad_inner = Rc::new(RefCell::new(AudioDataInner {
        format: Some(AudioSampleFormat::F32),
        sample_rate,
        number_of_frames: num_frames,
        number_of_channels: channels,
        timestamp: chunk.timestamp,
        data: pcm,
        closed: false,
    }));
    let proto = prototype(agent, AUDIO_DATA)?;
    let ad_obj = agent.new_host_state(AUDIO_DATA, proto, AudioDataHandle(ad_inner), total_bytes)?;
    if let Some(cb) = output_cb {
        let _ = agent.call(cb, Value::UNDEFINED, &[Value::object(ad_obj)])?;
    }
    Ok(Value::UNDEFINED)
}

fn aenc_encode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let e = require_aenc(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let ad = require_audio_data(agent, __arg0)?;
    let (timestamp, duration, bytes) = {
        let inner = ad.borrow();
        if inner.closed {
            drop(inner);
            return throw_dom_err(agent, "InvalidStateError", "cannot encode closed AudioData");
        }
        let dur_us =
            (f64::from(inner.number_of_frames) * 1_000_000.0 / f64::from(inner.sample_rate)) as u64;
        (inner.timestamp, Some(dur_us), inner.data.clone())
    };
    let (chunk_type, output_cb) = {
        let mut inner = e.borrow_mut();
        if inner.state != CodecState::Configured {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "AudioEncoder must be configured before encode()",
            );
        }
        let is_key = inner.require_key_chunk;
        inner.require_key_chunk = false;
        (
            if is_key { "key" } else { "delta" },
            inner.output_cb.as_ref().map(|(v, _)| *v),
        )
    };
    let len = bytes.len();
    let chunk = Rc::new(EncodedChunkData {
        chunk_type,
        timestamp,
        duration,
        data: bytes,
    });
    let proto = prototype(agent, ENCODED_AUDIO_CHUNK)?;
    let chunk_obj = agent.new_host_state(
        ENCODED_AUDIO_CHUNK,
        proto,
        EncodedAudioChunkHandle(chunk),
        len,
    )?;
    if let Some(cb) = output_cb {
        let _ = agent.call(cb, Value::UNDEFINED, &[Value::object(chunk_obj)])?;
    }
    Ok(Value::UNDEFINED)
}

fn codec_flush(agent: &mut Agent, e: &Rc<RefCell<CodecEngineInner>>) -> JsResult<Value> {
    if e.borrow().state != CodecState::Configured {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "cannot flush an unconfigured or closed codec",
        )?;
        return rejected_promise(agent, err);
    }
    resolved_promise(agent, Value::UNDEFINED)
}

fn codec_reset(agent: &mut Agent, e: &Rc<RefCell<CodecEngineInner>>) -> JsResult<Value> {
    let mut inner = e.borrow_mut();
    if inner.state == CodecState::Closed {
        drop(inner);
        return throw_dom_err(agent, "InvalidStateError", "cannot reset a closed codec");
    }
    inner.state = CodecState::Unconfigured;
    inner.require_key_chunk = true;
    inner.queue_size = 0;
    Ok(Value::UNDEFINED)
}

fn codec_close(e: &Rc<RefCell<CodecEngineInner>>) -> JsResult<Value> {
    let mut inner = e.borrow_mut();
    inner.state = CodecState::Closed;
    inner.output_cb = None;
    inner.error_cb = None;
    inner.queue_size = 0;
    Ok(Value::UNDEFINED)
}

fn vdec_flush(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_vdec(agent, this)?;
    codec_flush(agent, &e)
}
fn vdec_reset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_vdec(agent, this)?;
    codec_reset(agent, &e)
}
fn vdec_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_vdec(agent, this)?;
    codec_close(&e)
}

fn venc_flush(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_venc(agent, this)?;
    codec_flush(agent, &e)
}
fn venc_reset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_venc(agent, this)?;
    codec_reset(agent, &e)
}
fn venc_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_venc(agent, this)?;
    codec_close(&e)
}

fn adec_flush(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_adec(agent, this)?;
    codec_flush(agent, &e)
}
fn adec_reset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_adec(agent, this)?;
    codec_reset(agent, &e)
}
fn adec_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_adec(agent, this)?;
    codec_close(&e)
}

fn aenc_flush(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_aenc(agent, this)?;
    codec_flush(agent, &e)
}
fn aenc_reset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_aenc(agent, this)?;
    codec_reset(agent, &e)
}
fn aenc_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = require_aenc(agent, this)?;
    codec_close(&e)
}

fn video_codec_is_config_supported(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let a0 = required_arg(agent, args, 0)?;
    let Some(cfg) = a0.as_object() else {
        let err = agent.new_error(ErrorKind::TypeError, "config must be an object")?;
        return rejected_promise(agent, err);
    };
    let codec = read_required_string(agent, cfg, "codec")?;
    let supported = is_supported_video_codec(&codec);
    let out = agent.new_object()?;
    set_data_prop(agent, out, "supported", Value::boolean(supported))?;
    set_data_prop(agent, out, "config", a0)?;
    resolved_promise(agent, Value::object(out))
}

fn audio_codec_is_config_supported(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let a0 = required_arg(agent, args, 0)?;
    let Some(cfg) = a0.as_object() else {
        let err = agent.new_error(ErrorKind::TypeError, "config must be an object")?;
        return rejected_promise(agent, err);
    };
    let codec = read_required_string(agent, cfg, "codec")?;
    let supported = is_supported_audio_codec(&codec);
    let out = agent.new_object()?;
    set_data_prop(agent, out, "supported", Value::boolean(supported))?;
    set_data_prop(agent, out, "config", a0)?;
    resolved_promise(agent, Value::object(out))
}

// --- navigator.mediaCapabilities ---

fn navigator_media_capabilities_getter(
    agent: &mut Agent,
    _: Value,
    _: &[Value],
) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if let Some((obj, _)) = page.media.media_capabilities_obj.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, MEDIA_CAPABILITIES)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(obj)?;
        *page.media.media_capabilities_obj.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

fn mc_decoding_info(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    evaluate_media_capabilities(agent, args, true)
}

fn mc_encoding_info(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    evaluate_media_capabilities(agent, args, false)
}

fn evaluate_media_capabilities(
    agent: &mut Agent,
    args: &[Value],
    is_decoding: bool,
) -> JsResult<Value> {
    let a0 = required_arg(agent, args, 0)?;
    let Some(cfg) = a0.as_object() else {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "MediaCapabilities configuration must be an object",
        )?;
        return rejected_promise(agent, err);
    };
    let ty = read_required_string(agent, cfg, "type")?;
    let valid_type = if is_decoding {
        ty == "file" || ty == "media-source" || ty == "webrtc"
    } else {
        ty == "record" || ty == "webrtc"
    };
    if !valid_type {
        let err = agent.new_error(
            ErrorKind::TypeError,
            &format!("invalid MediaCapabilities type '{ty}'"),
        )?;
        return rejected_promise(agent, err);
    }

    let video_k = agent.heap.key("video")?;
    let video_v = agent.get(cfg, video_k)?;
    let audio_k = agent.heap.key("audio")?;
    let audio_v = agent.get(cfg, audio_k)?;
    if video_v.is_nullish() && audio_v.is_nullish() {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "MediaCapabilities config requires at least video or audio",
        )?;
        return rejected_promise(agent, err);
    }

    let mut supported = true;
    let mut has_video = false;
    if let Some(v_obj) = video_v.as_object() {
        has_video = true;
        let ct = read_required_string(agent, v_obj, "contentType")?;
        if !is_supported_mime_codecs(&ct, true, false) {
            supported = false;
        }
    }
    if let Some(a_obj) = audio_v.as_object() {
        let ct = read_required_string(agent, a_obj, "contentType")?;
        if !is_supported_mime_codecs(&ct, false, true) {
            supported = false;
        }
    }

    let smooth = supported;
    let power_efficient = supported && !has_video;

    let res = agent.new_object()?;
    set_data_prop(agent, res, "supported", Value::boolean(supported))?;
    set_data_prop(agent, res, "smooth", Value::boolean(smooth))?;
    set_data_prop(
        agent,
        res,
        "powerEfficient",
        Value::boolean(power_efficient),
    )?;
    resolved_promise(agent, Value::object(res))
}

/// Parse a MIME string such as `video/webm; codecs="vp09.00.10.08, opus"` and
/// verify that the container and every listed codec are open & supported.
fn is_supported_mime_codecs(mime: &str, allow_video: bool, allow_audio: bool) -> bool {
    let trimmed = mime.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut parts = trimmed.split(';');
    let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let container_ok = match essence.as_str() {
        "video/webm" | "video/mp4" => allow_video,
        "audio/webm" | "audio/mp4" | "audio/ogg" | "audio/flac" => allow_audio,
        _ => false,
    };
    if !container_ok {
        return false;
    }

    let mut codecs_param: Option<String> = None;
    for param in parts {
        let p = param.trim();
        if let Some((k, v)) = p.split_once('=') {
            if k.trim().eq_ignore_ascii_case("codecs") {
                let unquoted = v.trim().trim_matches('"').trim_matches('\'');
                codecs_param = Some(unquoted.to_owned());
            }
        }
    }

    let Some(codecs_str) = codecs_param else {
        return essence == "audio/flac" || essence == "audio/ogg";
    };
    let codecs: Vec<&str> = codecs_str
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if codecs.is_empty() {
        return false;
    }
    for c in codecs {
        let ok = (allow_video && is_supported_video_codec(c))
            || (allow_audio && is_supported_audio_codec(c));
        if !ok {
            return false;
        }
    }
    true
}

// ===========================================================================
// PART 3: MEDIASOURCE (MSE) & CLEAR KEY EME
// ===========================================================================

struct TimeRangesData {
    ranges: Vec<(f64, f64)>,
}

struct TimeRangesHandle(Rc<TimeRangesData>);

fn tr_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let tr = require_time_ranges(agent, this)?;
    Ok(Value::number(tr.ranges.len() as f64))
}

fn tr_start(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let tr = require_time_ranges(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let idx = to_non_neg_u32(agent, __arg0, "index")? as usize;
    match tr.ranges.get(idx) {
        Some(&(s, _)) => Ok(Value::number(s)),
        None => throw_dom_err(agent, "IndexSizeError", "TimeRanges index out of bounds"),
    }
}

fn tr_end(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let tr = require_time_ranges(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let idx = to_non_neg_u32(agent, __arg0, "index")? as usize;
    match tr.ranges.get(idx) {
        Some(&(_, e)) => Ok(Value::number(e)),
        None => throw_dom_err(agent, "IndexSizeError", "TimeRanges index out of bounds"),
    }
}

fn require_time_ranges(agent: &mut Agent, this: Value) -> JsResult<Rc<TimeRangesData>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a TimeRanges receiver");
    };
    match agent.host_state::<TimeRangesHandle>(obj, TIME_RANGES) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a TimeRanges receiver"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaSourceReadyState {
    Closed,
    Open,
    Ended,
}

impl MediaSourceReadyState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::Ended => "ended",
        }
    }
}

struct SourceBufferInner {
    parent: Rc<RefCell<MediaSourceInner>>,
    mode: &'static str,
    updating: bool,
    timestamp_offset: f64,
    used_bytes: usize,
    ranges: Vec<(f64, f64)>,
}

struct SourceBufferHandle(Rc<RefCell<SourceBufferInner>>);

struct MediaSourceInner {
    ready_state: MediaSourceReadyState,
    duration: f64,
    source_buffers: Vec<(Value, HostRoot)>,
}

struct MediaSourceHandle(Rc<RefCell<MediaSourceInner>>);

fn require_media_source(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<MediaSourceInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a MediaSource receiver");
    };
    match agent.host_state::<MediaSourceHandle>(obj, MEDIA_SOURCE) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a MediaSource receiver"),
    }
}

pub(super) fn is_media_source(agent: &Agent, value: Value) -> bool {
    value.as_object().is_some_and(|obj| {
        agent
            .host_state::<MediaSourceHandle>(obj, MEDIA_SOURCE)
            .is_some()
    })
}

fn require_source_buffer(
    agent: &mut Agent,
    this: Value,
) -> JsResult<Rc<RefCell<SourceBufferInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a SourceBuffer receiver");
    };
    match agent.host_state::<SourceBufferHandle>(obj, SOURCE_BUFFER) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a SourceBuffer receiver"),
    }
}

fn construct_media_source(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("MediaSource constructor requires 'new'");
    }
    let inner = Rc::new(RefCell::new(MediaSourceInner {
        ready_state: MediaSourceReadyState::Open,
        duration: f64::NAN,
        source_buffers: Vec::new(),
    }));
    let proto = prototype(agent, MEDIA_SOURCE)?;
    let obj = agent.new_host_state(MEDIA_SOURCE, proto, MediaSourceHandle(inner), 0)?;
    events::register_target(agent, Value::object(obj))?;
    Ok(Value::object(obj))
}

fn ms_is_type_supported(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let __arg0 = required_arg(agent, args, 0)?;
    let mime = to_lossy(agent, __arg0)?;
    let supported = is_supported_mime_codecs(&mime, true, true);
    Ok(Value::boolean(supported))
}

fn ms_ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    let s = ms.borrow().ready_state.as_str();
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn ms_get_duration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    Ok(Value::number(ms.borrow().duration))
}

fn ms_set_duration(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let d = agent.to_number(__arg0)?;
    if d.is_nan() || d < 0.0 {
        return agent.type_error("MediaSource.duration must be non-negative");
    }
    let mut inner = ms.borrow_mut();
    if inner.ready_state != MediaSourceReadyState::Open {
        drop(inner);
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "MediaSource must be open to set duration",
        );
    }
    inner.duration = d;
    Ok(Value::UNDEFINED)
}

fn ms_source_buffers(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    let list: Vec<Value> = ms.borrow().source_buffers.iter().map(|(v, _)| *v).collect();
    let arr = agent.new_array()?;
    for (i, v) in list.into_iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, v)?;
    }
    Ok(Value::object(arr))
}

fn ms_add_source_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let mime = to_lossy(agent, __arg0)?;
    if mime.is_empty() {
        return agent.type_error("addSourceBuffer mimeType must not be empty");
    }
    if !is_supported_mime_codecs(&mime, true, true) {
        return throw_dom_err(
            agent,
            "NotSupportedError",
            &format!("unsupported MediaSource MIME type '{mime}'"),
        );
    }
    {
        let inner = ms.borrow();
        if inner.ready_state != MediaSourceReadyState::Open {
            drop(inner);
            return throw_dom_err(
                agent,
                "InvalidStateError",
                "MediaSource must be open to addSourceBuffer",
            );
        }
        if inner.source_buffers.len() >= MAX_SOURCE_BUFFERS {
            drop(inner);
            return throw_dom_err(
                agent,
                "QuotaExceededError",
                "MediaSource SourceBuffer limit exceeded",
            );
        }
    }
    let sb = Rc::new(RefCell::new(SourceBufferInner {
        parent: Rc::clone(&ms),
        mode: "segments",
        updating: false,
        timestamp_offset: 0.0,
        used_bytes: 0,
        ranges: Vec::new(),
    }));
    let proto = prototype(agent, SOURCE_BUFFER)?;
    let obj = agent.new_host_state(SOURCE_BUFFER, proto, SourceBufferHandle(sb), 0)?;
    events::register_target(agent, Value::object(obj))?;
    let val = Value::object(obj);
    let root = agent.root(val)?;
    ms.borrow_mut().source_buffers.push((val, root));
    Ok(val)
}

fn ms_end_of_stream(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ms = require_media_source(agent, this)?;
    if let Some(&arg) = args.first() {
        if arg != Value::UNDEFINED {
            let err_s = to_lossy(agent, arg)?;
            if err_s != "network" && err_s != "decode" {
                return agent.type_error(&format!("invalid EndOfStreamError '{err_s}'"));
            }
        }
    }
    let mut inner = ms.borrow_mut();
    if inner.ready_state != MediaSourceReadyState::Open {
        drop(inner);
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "MediaSource must be open to call endOfStream()",
        );
    }
    inner.ready_state = MediaSourceReadyState::Ended;
    Ok(Value::UNDEFINED)
}

fn sb_buffered(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let ranges = sb.borrow().ranges.clone();
    let proto = prototype(agent, TIME_RANGES)?;
    let obj = agent.new_host_state(
        TIME_RANGES,
        proto,
        TimeRangesHandle(Rc::new(TimeRangesData { ranges })),
        0,
    )?;
    Ok(Value::object(obj))
}

fn sb_updating(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    Ok(Value::boolean(sb.borrow().updating))
}

fn sb_get_mode(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(sb.borrow().mode)?))
}

fn sb_set_mode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let s = to_lossy(agent, __arg0)?;
    let mode = match s.as_str() {
        "segments" => "segments",
        "sequence" => "sequence",
        _ => return agent.type_error(&format!("invalid AppendMode '{s}'")),
    };
    sb.borrow_mut().mode = mode;
    Ok(Value::UNDEFINED)
}

fn sb_get_timestamp_offset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    Ok(Value::number(sb.borrow().timestamp_offset))
}

fn sb_set_timestamp_offset(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let v = agent.to_number(__arg0)?;
    if !v.is_finite() {
        return agent.type_error("SourceBuffer.timestampOffset must be finite");
    }
    sb.borrow_mut().timestamp_offset = v;
    Ok(Value::UNDEFINED)
}

fn sb_append_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let data_val = required_arg(agent, args, 0)?;
    if !agent.is_web_buffer_source(data_val) {
        return agent.type_error("appendBuffer data must be a BufferSource");
    }
    let src = agent.web_buffer_source(data_val)?;
    let byte_len = agent.web_buffer_bytes(src).len();

    let mut inner = sb.borrow_mut();
    let parent_state = inner.parent.borrow().ready_state;
    if parent_state == MediaSourceReadyState::Closed {
        drop(inner);
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "cannot appendBuffer when MediaSource is closed",
        );
    }
    let Some(new_used) = inner.used_bytes.checked_add(byte_len) else {
        drop(inner);
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "SourceBuffer byte quota overflow",
        );
    };
    if new_used > MAX_SOURCE_BUFFER_BYTES {
        drop(inner);
        return throw_dom_err(
            agent,
            "QuotaExceededError",
            "SourceBuffer exceeds 16 MiB quota",
        );
    }

    if parent_state == MediaSourceReadyState::Ended {
        inner.parent.borrow_mut().ready_state = MediaSourceReadyState::Open;
    }

    inner.used_bytes = new_used;
    if byte_len > 0 {
        // Deterministic segment duration proportional to appended payload (nominal 64 KB/s, min 0.1s).
        let seg_dur = ((byte_len as f64) / 65_536.0).max(0.1);
        let start = inner
            .ranges
            .last()
            .map_or(inner.timestamp_offset.max(0.0), |&(_, e)| {
                e.max(inner.timestamp_offset.max(0.0))
            });
        let end = start + seg_dur;
        insert_merged_range(&mut inner.ranges, start, end);
        let mut parent = inner.parent.borrow_mut();
        if parent.duration.is_nan() || end > parent.duration {
            parent.duration = end;
        }
    }
    Ok(Value::UNDEFINED)
}

fn insert_merged_range(ranges: &mut Vec<(f64, f64)>, start: f64, end: f64) {
    if end <= start {
        return;
    }
    ranges.push((start, end));
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 1e-6 {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        if merged.len() < MAX_TIME_RANGES {
            merged.push((s, e));
        }
    }
    *ranges = merged;
}

fn sb_remove(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let start = agent.to_number(__arg0)?;
    let __arg1 = required_arg(agent, args, 1)?;
    let end = agent.to_number(__arg1)?;
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return agent.type_error("SourceBuffer.remove requires 0 <= start < end");
    }
    let mut inner = sb.borrow_mut();
    if inner.parent.borrow().ready_state == MediaSourceReadyState::Closed {
        drop(inner);
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "cannot remove when MediaSource is closed",
        );
    }
    let mut next = Vec::with_capacity(inner.ranges.len());
    let mut total_before = 0.0_f64;
    let mut total_after = 0.0_f64;
    for &(s, e) in &inner.ranges {
        total_before += e - s;
        if e <= start || s >= end {
            next.push((s, e));
            total_after += e - s;
        } else {
            if s < start {
                next.push((s, start));
                total_after += start - s;
            }
            if e > end {
                next.push((end, e));
                total_after += e - end;
            }
        }
    }
    inner.ranges = next;
    if total_before > 0.0 {
        let ratio = (total_after / total_before).clamp(0.0, 1.0);
        inner.used_bytes = ((inner.used_bytes as f64) * ratio).round() as usize;
    }
    Ok(Value::UNDEFINED)
}

fn sb_abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let sb = require_source_buffer(agent, this)?;
    let mut inner = sb.borrow_mut();
    if inner.parent.borrow().ready_state != MediaSourceReadyState::Open {
        drop(inner);
        return throw_dom_err(
            agent,
            "InvalidStateError",
            "MediaSource must be open to call SourceBuffer.abort()",
        );
    }
    inner.updating = false;
    Ok(Value::UNDEFINED)
}

// --- Clear Key EME ---

struct MediaKeySystemAccessInner {
    key_system: String,
    init_data_types: Vec<String>,
}

struct MediaKeySystemAccessHandle(Rc<MediaKeySystemAccessInner>);

struct MediaKeysInner {
    session_count: usize,
}

struct MediaKeysHandle(Rc<RefCell<MediaKeysInner>>);

struct MediaKeySessionInner {
    session_id: String,
    closed: bool,
    closed_promise: ObjectId,
    _closed_root: HostRoot,
    key_statuses: Rc<RefCell<HashMap<String, &'static str>>>,
    key_statuses_obj: Value,
    _key_statuses_root: HostRoot,
}

struct MediaKeySessionHandle(Rc<RefCell<MediaKeySessionInner>>);
struct MediaKeyStatusMapHandle(Rc<RefCell<HashMap<String, &'static str>>>);

fn navigator_request_media_key_system_access(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let __arg0 = required_arg(agent, args, 0)?;
    let key_system = to_lossy(agent, __arg0)?;
    let configs_val = required_arg(agent, args, 1)?;
    if key_system.is_empty() {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "requestMediaKeySystemAccess keySystem must not be empty",
        )?;
        return rejected_promise(agent, err);
    }
    let Some(cfg_arr) = configs_val.as_object() else {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "supportedConfigurations must be a non-empty sequence",
        )?;
        return rejected_promise(agent, err);
    };
    let len_k = agent.heap.key("length")?;
    let len_v = agent.get(cfg_arr, len_k)?;
    let len = agent.to_number(len_v).unwrap_or(0.0) as usize;
    if len == 0 {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "supportedConfigurations must not be empty",
        )?;
        return rejected_promise(agent, err);
    }

    // Only Clear Key ("org.w3.clearkey") is supported in-engine; all proprietary
    // vendor CDMs (Widevine, FairPlay, PlayReady, etc.) are honestly rejected.
    if key_system != CLEAR_KEY_SYSTEM {
        let err = dom_exception::new(
            agent,
            "NotSupportedError",
            &format!("unsupported keySystem '{key_system}' (only org.w3.clearkey is supported)"),
        )?;
        return rejected_promise(agent, err);
    }

    let init_data_types = vec!["cenc".to_owned(), "keyids".to_owned(), "webm".to_owned()];
    let access = Rc::new(MediaKeySystemAccessInner {
        key_system,
        init_data_types,
    });
    let proto = prototype(agent, MEDIA_KEY_SYSTEM_ACCESS)?;
    let obj = agent.new_host_state(
        MEDIA_KEY_SYSTEM_ACCESS,
        proto,
        MediaKeySystemAccessHandle(access),
        0,
    )?;
    resolved_promise(agent, Value::object(obj))
}

fn require_mksa(agent: &mut Agent, this: Value) -> JsResult<Rc<MediaKeySystemAccessInner>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a MediaKeySystemAccess receiver");
    };
    match agent.host_state::<MediaKeySystemAccessHandle>(obj, MEDIA_KEY_SYSTEM_ACCESS) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a MediaKeySystemAccess receiver"),
    }
}

fn mksa_key_system(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_mksa(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(&a.key_system)?))
}

fn mksa_get_configuration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let a = require_mksa(agent, this)?;
    let cfg = agent.new_object()?;
    let types_arr = agent.new_array()?;
    for (i, t) in a.init_data_types.iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        let v = Value::string(agent.heap.intern_str(t)?);
        agent.create_data_property_or_throw(types_arr, k, v)?;
    }
    set_data_prop(agent, cfg, "initDataTypes", Value::object(types_arr))?;
    Ok(Value::object(cfg))
}

fn mksa_create_media_keys(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _a = require_mksa(agent, this)?;
    let mk = Rc::new(RefCell::new(MediaKeysInner { session_count: 0 }));
    let proto = prototype(agent, MEDIA_KEYS)?;
    let obj = agent.new_host_state(MEDIA_KEYS, proto, MediaKeysHandle(mk), 0)?;
    resolved_promise(agent, Value::object(obj))
}

fn require_media_keys(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<MediaKeysInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a MediaKeys receiver");
    };
    match agent.host_state::<MediaKeysHandle>(obj, MEDIA_KEYS) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a MediaKeys receiver"),
    }
}

fn mk_create_session(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let mk = require_media_keys(agent, this)?;
    if let Some(&arg) = args.first() {
        if arg != Value::UNDEFINED {
            let st = to_lossy(agent, arg)?;
            if st != "temporary" && st != "persistent-license" {
                return agent.type_error(&format!("invalid MediaKeySessionType '{st}'"));
            }
        }
    }
    {
        let mut inner = mk.borrow_mut();
        if inner.session_count >= MAX_MEDIA_KEY_SESSIONS {
            drop(inner);
            return throw_dom_err(
                agent,
                "QuotaExceededError",
                "MediaKeys session limit exceeded",
            );
        }
        inner.session_count += 1;
    }

    let closed_promise = agent.new_host_promise()?;
    let closed_root = agent.root(Value::object(closed_promise))?;
    let key_statuses = Rc::new(RefCell::new(HashMap::new()));
    let map_proto = prototype(agent, MEDIA_KEY_STATUS_MAP)?;
    let map_obj = agent.new_host_state(
        MEDIA_KEY_STATUS_MAP,
        map_proto,
        MediaKeyStatusMapHandle(Rc::clone(&key_statuses)),
        0,
    )?;
    let map_val = Value::object(map_obj);
    let map_root = agent.root(map_val)?;

    let session = Rc::new(RefCell::new(MediaKeySessionInner {
        session_id: String::new(),
        closed: false,
        closed_promise,
        _closed_root: closed_root,
        key_statuses,
        key_statuses_obj: map_val,
        _key_statuses_root: map_root,
    }));
    let proto = prototype(agent, MEDIA_KEY_SESSION)?;
    let obj = agent.new_host_state(MEDIA_KEY_SESSION, proto, MediaKeySessionHandle(session), 0)?;
    events::register_target(agent, Value::object(obj))?;
    Ok(Value::object(obj))
}

fn mk_set_server_certificate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _mk = require_media_keys(agent, this)?;
    let cert = required_arg(agent, args, 0)?;
    if !agent.is_web_buffer_source(cert) {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "setServerCertificate requires a BufferSource",
        )?;
        return rejected_promise(agent, err);
    }
    resolved_promise(agent, Value::boolean(false))
}

fn require_mks(agent: &mut Agent, this: Value) -> JsResult<Rc<RefCell<MediaKeySessionInner>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a MediaKeySession receiver");
    };
    match agent.host_state::<MediaKeySessionHandle>(obj, MEDIA_KEY_SESSION) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a MediaKeySession receiver"),
    }
}

fn mks_session_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    let id = s.borrow().session_id.clone();
    Ok(Value::string(agent.heap.intern_str(&id)?))
}

fn mks_expiration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _s = require_mks(agent, this)?;
    Ok(Value::number(f64::NAN))
}

fn mks_closed(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    Ok(Value::object(s.borrow().closed_promise))
}

fn mks_key_statuses(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    Ok(s.borrow().key_statuses_obj)
}

fn mks_generate_request(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let init_data_type = to_lossy(agent, __arg0)?;
    let init_data_val = required_arg(agent, args, 1)?;
    if s.borrow().closed {
        let err = dom_exception::new(agent, "InvalidStateError", "MediaKeySession is closed")?;
        return rejected_promise(agent, err);
    }
    if init_data_type != "cenc" && init_data_type != "keyids" && init_data_type != "webm" {
        let err = dom_exception::new(
            agent,
            "NotSupportedError",
            &format!("unsupported initDataType '{init_data_type}'"),
        )?;
        return rejected_promise(agent, err);
    }
    if !agent.is_web_buffer_source(init_data_val) {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "generateRequest initData must be a BufferSource",
        )?;
        return rejected_promise(agent, err);
    }
    let src = agent.web_buffer_source(init_data_val)?;
    let len = agent.web_buffer_bytes(src).len();
    if len == 0 || len > MAX_EME_DATA_BYTES {
        let err = dom_exception::new(
            agent,
            "QuotaExceededError",
            "generateRequest initData size out of bounds",
        )?;
        return rejected_promise(agent, err);
    }
    let next_id = with_page(agent, |_, page| {
        let id = page.media.next_eme_session_id.get().saturating_add(1);
        page.media.next_eme_session_id.set(id);
        Ok(id)
    })?;
    s.borrow_mut().session_id = format!("clearkey-session-{next_id}");
    resolved_promise(agent, Value::UNDEFINED)
}

fn mks_update(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    let resp_val = required_arg(agent, args, 0)?;
    {
        let inner = s.borrow();
        if inner.closed || inner.session_id.is_empty() {
            drop(inner);
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "MediaKeySession must be initialized and open before update()",
            )?;
            return rejected_promise(agent, err);
        }
    }
    if !agent.is_web_buffer_source(resp_val) {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "MediaKeySession.update response must be a BufferSource",
        )?;
        return rejected_promise(agent, err);
    }
    let src = agent.web_buffer_source(resp_val)?;
    let bytes = agent.web_buffer_bytes(src).to_vec();
    if bytes.is_empty() || bytes.len() > MAX_EME_DATA_BYTES {
        let err = dom_exception::new(
            agent,
            "QuotaExceededError",
            "MediaKeySession.update response size out of bounds",
        )?;
        return rejected_promise(agent, err);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "Clear Key license response must be valid UTF-8 JSON",
        )?;
        return rejected_promise(agent, err);
    };
    let Some(kids) = parse_clearkey_jwk_kids(text) else {
        let err = agent.new_error(
            ErrorKind::TypeError,
            "Clear Key license response must be a valid JWK Set containing 'keys'",
        )?;
        return rejected_promise(agent, err);
    };
    let statuses = Rc::clone(&s.borrow().key_statuses);
    let mut map = statuses.borrow_mut();
    for kid in kids.into_iter().take(MAX_EME_KEYS) {
        map.insert(kid, "usable");
    }
    resolved_promise(agent, Value::UNDEFINED)
}

fn mks_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = require_mks(agent, this)?;
    let closed_promise = {
        let mut inner = s.borrow_mut();
        inner.closed = true;
        inner.key_statuses.borrow_mut().clear();
        inner.closed_promise
    };
    let _ = agent.resolve_host_promise(closed_promise, Value::UNDEFINED);
    resolved_promise(agent, Value::UNDEFINED)
}

fn require_mksm(
    agent: &mut Agent,
    this: Value,
) -> JsResult<Rc<RefCell<HashMap<String, &'static str>>>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a MediaKeyStatusMap receiver");
    };
    match agent.host_state::<MediaKeyStatusMapHandle>(obj, MEDIA_KEY_STATUS_MAP) {
        Some(h) => Ok(Rc::clone(&h.0)),
        None => agent.type_error("expected a MediaKeyStatusMap receiver"),
    }
}

fn mksm_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let m = require_mksm(agent, this)?;
    Ok(Value::number(m.borrow().len() as f64))
}

fn mksm_has(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let m = require_mksm(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let key = to_lossy(agent, __arg0)?;
    Ok(Value::boolean(m.borrow().contains_key(&key)))
}

fn mksm_get(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let m = require_mksm(agent, this)?;
    let __arg0 = required_arg(agent, args, 0)?;
    let key = to_lossy(agent, __arg0)?;
    match m.borrow().get(&key).copied() {
        Some(st) => Ok(Value::string(agent.heap.intern_str(st)?)),
        None => Ok(Value::UNDEFINED),
    }
}

/// Minimal strict extractor for Clear Key JWK Set `"keys"` entries (`"kid"`).
fn parse_clearkey_jwk_kids(json: &str) -> Option<Vec<String>> {
    let trimmed = json.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let keys_idx = trimmed.find("\"keys\"")?;
    let after_keys = &trimmed[keys_idx + 6..];
    let bracket_idx = after_keys.find('[')?;
    let mut rest = &after_keys[bracket_idx + 1..];
    let mut kids = Vec::new();
    while let Some(pos) = rest.find("\"kid\"") {
        rest = &rest[pos + 5..];
        let colon = rest.find(':')?;
        rest = rest[colon + 1..].trim_start();
        if !rest.starts_with('"') {
            return None;
        }
        rest = &rest[1..];
        let end_q = rest.find('"')?;
        kids.push(rest[..end_q].to_owned());
        rest = &rest[end_q + 1..];
        if kids.len() >= MAX_EME_KEYS {
            break;
        }
    }
    Some(kids)
}

// ---------------------------------------------------------------------------
// Shared JS / TypedArray / Promise / Parsing Helpers
// ---------------------------------------------------------------------------

fn define_accessor(
    agent: &mut Agent,
    proto: ObjectId,
    name: &str,
    getter: NativeFn,
    setter: Option<NativeFn>,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
    let set = match setter {
        Some(s) => Value::object(agent.new_native_function(s, &format!("set {name}"), 1)?),
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn install_static_method(
    agent: &mut Agent,
    interface: &'static str,
    method_name: &str,
    func: NativeFn,
    len: u32,
) -> JsResult<()> {
    let proto = prototype(agent, interface)?;
    let ctor_key = PropertyKey::String(agent.names.constructor);
    if let Some(ctor) = agent.get(proto, ctor_key)?.as_object() {
        define_method(agent, ctor, method_name, func, len)?;
    }
    Ok(())
}

fn set_data_prop(agent: &mut Agent, obj: ObjectId, name: &str, val: Value) -> JsResult<()> {
    let k = agent.heap.key(name)?;
    agent.create_data_property_or_throw(obj, k, val)
}

fn make_float32_array(agent: &mut Agent, samples: &[f32]) -> JsResult<Value> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let owner = agent.intrinsics.global;
    let ab_val = agent.new_web_array_buffer(owner, &bytes)?;
    let f32_k = agent.heap.key("Float32Array")?;
    let f32_ctor = agent.get(owner, f32_k)?;
    reflect_construct(agent, f32_ctor, &[ab_val])
}

fn reflect_construct(agent: &mut Agent, ctor: Value, args: &[Value]) -> JsResult<Value> {
    let global = agent.intrinsics.global;
    let reflect_k = agent.heap.key("Reflect")?;
    let reflect_val = agent.get(global, reflect_k)?;
    let Some(reflect_obj) = reflect_val.as_object() else {
        return agent.type_error("Reflect intrinsic is unavailable");
    };
    let construct_k = agent.heap.key("construct")?;
    let construct_fn = agent.get(reflect_obj, construct_k)?;
    let arr = agent.new_array()?;
    for (i, &arg) in args.iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, arg)?;
    }
    agent.call(construct_fn, reflect_val, &[ctor, Value::object(arr)])
}

fn write_bytes_to_view(
    agent: &mut Agent,
    dst_buffer: ObjectId,
    dst_offset: usize,
    bytes: &[u8],
) -> JsResult<()> {
    let owner = agent.intrinsics.global;
    let tmp_val = agent.new_web_array_buffer(owner, bytes)?;
    let tmp_buf = tmp_val.as_object().expect("ArrayBuffer object");
    agent.copy_web_buffer_bytes(dst_buffer, dst_offset, tmp_buf, 0, bytes.len())
}

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, value)?;
    Ok(Value::object(p))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.reject_host_promise(p, reason);
    Ok(Value::object(p))
}

fn throw_dom_err<T>(agent: &mut Agent, name: &str, msg: &str) -> JsResult<T> {
    let err = dom_exception::new(agent, name, msg)?;
    Err(Abrupt::Throw(err))
}

fn range_error<T>(agent: &mut Agent, msg: &str) -> JsResult<T> {
    Err(agent.throw(ErrorKind::RangeError, msg))
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn to_non_neg_u64(agent: &mut Agent, val: Value, name: &str) -> JsResult<u64> {
    let n = agent.to_number(val)?;
    if !n.is_finite() || n < 0.0 {
        return agent.type_error(&format!("{name} must be a non-negative finite number"));
    }
    Ok(n.trunc() as u64)
}

fn to_non_neg_u32(agent: &mut Agent, val: Value, name: &str) -> JsResult<u32> {
    let v = to_non_neg_u64(agent, val, name)?;
    u32::try_from(v).map_err(|_| agent.throw(ErrorKind::RangeError, &format!("{name} exceeds u32")))
}

fn read_required_u32(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<u32> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return agent.type_error(&format!("missing required field '{field}'"));
    }
    to_non_neg_u32(agent, v, field)
}

fn read_optional_u32(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<Option<u32>> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return Ok(None);
    }
    Ok(Some(to_non_neg_u32(agent, v, field)?))
}

fn read_optional_u64(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<Option<u64>> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return Ok(None);
    }
    Ok(Some(to_non_neg_u64(agent, v, field)?))
}

fn read_optional_bool(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<bool> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    Ok(v != Value::UNDEFINED && agent.to_boolean(v))
}

fn read_required_string(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<String> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return agent.type_error(&format!("missing required field '{field}'"));
    }
    to_lossy(agent, v)
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}
