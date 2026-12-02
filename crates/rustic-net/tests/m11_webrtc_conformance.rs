//! M11 Media Capture, WebRTC, and Codec/Container Conformance Gate
//! (`media.capture`, `media.webrtc`, `media.conformance`).

use rustic_base::CancellationToken;
use rustic_codecs::avif::{AvifLimits, CodecFormatDecision, evaluate_image_format, parse_avif};
use rustic_codecs::media::{
    ContainerFormat as CodecContainerFormat, MediaLimits, demux_container, sniff_container,
};
use rustic_codecs::{DecodeLimits, ImageError, decode_image, sniff};
use rustic_net::webrtc::{
    CaptureError, CaptureKind, CaptureLimits, CapturePermissionDecision, CapturePermissionPrompt,
    CaptureRequest, DataChannelState, DtlsIdentity, DtlsSetup, IceCandidate, IceCandidateType,
    IceConnectionState, IcePolicy, IceProtocol, MediaCaptureManager, MediaKind, MediaSection,
    MediaStreamTrack, MediaTrackConstraints, MediaTrackReadyState, NumericRange,
    RtcDataChannelConfig, RtcPeerConfig, RtcPeerConnection, RtcPeerPair, RtpCodecMap, RtpPacket,
    SctpChunk, SdpType, SessionDescription, SignalingState, SrtpContext, SrtpError, WebRtcError,
    WebRtcLimits, format_ice_candidate, format_sdp, parse_ice_candidate, parse_sdp,
};
use rustic_url::{Origin, Url};

fn origin(url: &str) -> Origin {
    Url::parse(url, None).expect("valid test URL").origin()
}

struct ScriptedPrompt {
    decision: CapturePermissionDecision,
    calls: usize,
}

impl ScriptedPrompt {
    fn new(decision: CapturePermissionDecision) -> Self {
        Self { decision, calls: 0 }
    }
}

impl CapturePermissionPrompt for ScriptedPrompt {
    fn prompt(&mut self, _origin: &Origin, _kinds: &[CaptureKind]) -> CapturePermissionDecision {
        self.calls += 1;
        self.decision
    }
}

// ===========================================================================
// 1. JSEP Signaling State Machine & Rollback Conformance
// ===========================================================================

#[test]
fn jsep_signaling_state_transitions_and_rollback() {
    let mut caller = RtcPeerConnection::from_seed(RtcPeerConfig::default(), &[1; 32]).unwrap();
    let mut callee = RtcPeerConnection::from_seed(RtcPeerConfig::default(), &[2; 32]).unwrap();

    assert_eq!(caller.signaling_state(), SignalingState::Stable);
    assert_eq!(callee.signaling_state(), SignalingState::Stable);

    // Invalid in Stable: create_answer, set_local_description(Answer), set_remote_description(Answer).
    assert!(matches!(
        caller.create_answer(),
        Err(WebRtcError::InvalidState(_))
    ));
    let dummy_offer = caller.create_offer().unwrap();
    let mut fake_answer = dummy_offer.clone();
    fake_answer.sdp_type = SdpType::Answer;
    assert!(matches!(
        caller.set_local_description(fake_answer.clone()),
        Err(WebRtcError::InvalidState(_))
    ));
    assert!(matches!(
        caller.set_remote_description(fake_answer),
        Err(WebRtcError::InvalidState(_))
    ));
    assert_eq!(caller.signaling_state(), SignalingState::Stable);

    // Local offer -> HaveLocalOffer -> Rollback -> Stable.
    caller.set_local_description(dummy_offer.clone()).unwrap();
    assert_eq!(caller.signaling_state(), SignalingState::HaveLocalOffer);

    // Invalid in HaveLocalOffer: setting a remote offer must fail atomically.
    assert!(matches!(
        caller.set_remote_description(dummy_offer.clone()),
        Err(WebRtcError::InvalidState(_))
    ));
    assert_eq!(caller.signaling_state(), SignalingState::HaveLocalOffer);

    caller
        .set_local_description(SessionDescription::rollback())
        .unwrap();
    assert_eq!(caller.signaling_state(), SignalingState::Stable);
    assert!(caller.local_description().is_none());

    // Remote offer -> HaveRemoteOffer -> Rollback -> Stable.
    callee.set_remote_description(dummy_offer.clone()).unwrap();
    assert_eq!(callee.signaling_state(), SignalingState::HaveRemoteOffer);
    callee
        .set_remote_description(SessionDescription::rollback())
        .unwrap();
    assert_eq!(callee.signaling_state(), SignalingState::Stable);
    assert!(callee.remote_description().is_none());

    // Full Offer -> Answer -> Stable on both peers.
    caller.set_local_description(dummy_offer.clone()).unwrap();
    callee.set_remote_description(dummy_offer).unwrap();
    let answer = callee.create_answer().unwrap();
    assert_eq!(answer.sdp_type, SdpType::Answer);
    callee.set_local_description(answer.clone()).unwrap();
    caller.set_remote_description(answer).unwrap();
    assert_eq!(caller.signaling_state(), SignalingState::Stable);
    assert_eq!(callee.signaling_state(), SignalingState::Stable);

    // Closed peer rejects all signaling operations.
    caller.close();
    assert_eq!(caller.signaling_state(), SignalingState::Closed);
    assert_eq!(caller.ice_connection_state(), IceConnectionState::Closed);
    assert!(matches!(
        caller.create_offer(),
        Err(WebRtcError::InvalidState(_))
    ));
}

// ===========================================================================
// 2. SDP Parse/Format Round-Trip & Malformed/Oversized Rejection
// ===========================================================================

#[test]
fn sdp_round_trip_and_negative_validation() {
    let limits = WebRtcLimits::default();
    let fp = DtlsIdentity::from_seed(&[0xAB; 32]).fingerprint();

    let desc = SessionDescription {
        sdp_type: SdpType::Offer,
        session_id: 9_876_543_210,
        session_version: 2,
        session_name: "rustic-session".to_string(),
        media_sections: vec![
            MediaSection {
                kind: MediaKind::Audio,
                port: 9,
                protocol: "UDP/TLS/RTP/SAVPF".to_string(),
                formats: vec!["111".to_string()],
                mid: "0".to_string(),
                ice_ufrag: "ufrag01".to_string(),
                ice_pwd: "0123456789abcdef01234567".to_string(),
                fingerprint: fp,
                setup: DtlsSetup::Actpass,
                rtpmap: vec![RtpCodecMap {
                    payload_type: 111,
                    encoding_name: "opus".to_string(),
                    clock_rate: 48_000,
                    channels: Some(2),
                }],
                sctp_port: None,
                candidates: vec![IceCandidate {
                    foundation: "1".to_string(),
                    component: 1,
                    protocol: IceProtocol::Udp,
                    priority: 2_122_260_223,
                    address: "192.0.2.10".to_string(),
                    port: 54_321,
                    candidate_type: IceCandidateType::Host,
                }],
            },
            MediaSection {
                kind: MediaKind::Application,
                port: 9,
                protocol: "UDP/DTLS/SCTP".to_string(),
                formats: vec!["webrtc-datachannel".to_string()],
                mid: "1".to_string(),
                ice_ufrag: "ufrag01".to_string(),
                ice_pwd: "0123456789abcdef01234567".to_string(),
                fingerprint: fp,
                setup: DtlsSetup::Actpass,
                rtpmap: Vec::new(),
                sctp_port: Some(5000),
                candidates: Vec::new(),
            },
        ],
    };

    let formatted = format_sdp(&desc);
    let parsed = parse_sdp(SdpType::Offer, &formatted, &limits).unwrap();
    assert_eq!(parsed, desc);

    // Oversized SDP rejected before parsing.
    let tiny_limits = WebRtcLimits {
        max_sdp_bytes: 32,
        ..WebRtcLimits::default()
    };
    assert!(matches!(
        parse_sdp(SdpType::Offer, &formatted, &tiny_limits),
        Err(WebRtcError::SdpTooLarge { .. })
    ));

    // Too many media sections rejected.
    let one_section_limit = WebRtcLimits {
        max_media_sections: 1,
        ..WebRtcLimits::default()
    };
    assert!(matches!(
        parse_sdp(SdpType::Offer, &formatted, &one_section_limit),
        Err(WebRtcError::TooManyMediaSections { limit: 1 })
    ));

    // Missing v=0, unsupported sha-1 fingerprint, short ice-pwd.
    assert!(matches!(
        parse_sdp(SdpType::Offer, "o=- 1 1 IN IP4 127.0.0.1\r\n", &limits),
        Err(WebRtcError::InvalidSdp(_))
    ));
    let bad_fp = formatted.replace("sha-256", "sha-1");
    assert!(matches!(
        parse_sdp(SdpType::Offer, &bad_fp, &limits),
        Err(WebRtcError::InvalidSdp(_))
    ));
    let short_pwd = formatted.replace("0123456789abcdef01234567", "short");
    assert!(matches!(
        parse_sdp(SdpType::Offer, &short_pwd, &limits),
        Err(WebRtcError::InvalidSdp(_))
    ));
}

// ===========================================================================
// 3. ICE Candidate Parsing, `IcePolicy::Relay` Privacy Filter & States
// ===========================================================================

#[test]
fn ice_candidate_parsing_relay_policy_and_state_transitions() {
    let host_line = "candidate:1 1 udp 2122260223 192.168.1.42 51000 typ host generation 0";
    let srflx_line = "a=candidate:2 1 udp 1686052607 198.51.100.7 52000 typ srflx";
    let relay_line = "candidate:3 1 tcp 33562623 203.0.113.9 443 typ relay";

    let host = parse_ice_candidate(host_line).unwrap();
    let srflx = parse_ice_candidate(srflx_line).unwrap();
    let relay = parse_ice_candidate(relay_line).unwrap();

    assert_eq!(host.candidate_type, IceCandidateType::Host);
    assert_eq!(srflx.candidate_type, IceCandidateType::Srflx);
    assert_eq!(relay.candidate_type, IceCandidateType::Relay);
    assert_eq!(relay.protocol, IceProtocol::Tcp);
    assert_eq!(
        parse_ice_candidate(&format_ice_candidate(&relay)).unwrap(),
        relay
    );

    // Negative parsing checks.
    assert!(parse_ice_candidate("candidate:1 1 udp 100 127.0.0.1 0 typ host").is_err());
    assert!(parse_ice_candidate("candidate:1 1 sctp 100 127.0.0.1 5000 typ host").is_err());
    assert!(parse_ice_candidate("candidate:1 1 udp 100 127.0.0.1 5000 bad host").is_err());
    assert!(parse_ice_candidate("candidate:1 1 udp 100 127.0.0.1 5000 typ host dangling").is_err());

    // Privacy anti-IP-leak: IcePolicy::Relay drops host & srflx, accepts relay.
    let relay_cfg = RtcPeerConfig {
        ice_policy: IcePolicy::Relay,
        limits: WebRtcLimits::default(),
    };
    let mut peer = RtcPeerConnection::from_seed(relay_cfg, &[7; 32]).unwrap();
    let offer = peer.create_offer().unwrap();
    peer.set_remote_description(offer).unwrap();

    assert_eq!(peer.ice_connection_state(), IceConnectionState::New);
    assert!(!peer.add_ice_candidate(host).unwrap());
    assert!(!peer.add_ice_candidate(srflx).unwrap());
    assert!(peer.remote_candidates().is_empty());
    assert_eq!(peer.ice_connection_state(), IceConnectionState::New);

    assert!(peer.add_ice_candidate(relay.clone()).unwrap());
    assert_eq!(peer.remote_candidates().len(), 1);
    assert_eq!(peer.remote_candidates()[0], relay);
    assert_eq!(peer.ice_connection_state(), IceConnectionState::Checking);
}

// ===========================================================================
// 4. DTLS Fingerprint MITM Rejection & SRTP AEAD + Replay Protection
// ===========================================================================

#[test]
fn dtls_mitm_rejection_and_srtp_tamper_and_replay_protection() {
    let mut caller = RtcPeerConnection::from_seed(RtcPeerConfig::default(), &[0x10; 32]).unwrap();
    let callee = RtcPeerConnection::from_seed(RtcPeerConfig::default(), &[0x20; 32]).unwrap();
    let mitm = DtlsIdentity::from_seed(&[0xFF; 32]);

    let offer = callee.create_offer().unwrap();
    caller.set_remote_description(offer).unwrap();

    // MITM presents a different certificate fingerprint than the SDP advertised.
    let err = caller
        .complete_dtls_handshake(&mitm.fingerprint(), &[0x42; 32], true)
        .unwrap_err();
    assert!(matches!(err, WebRtcError::FingerprintMismatch { .. }));
    assert!(!caller.is_dtls_established());

    // Authentic fingerprint succeeds.
    caller
        .complete_dtls_handshake(&callee.local_fingerprint(), &[0x42; 32], true)
        .unwrap();
    assert!(caller.is_dtls_established());

    // Standalone SRTP AEAD protect/unprotect, tamper detection, and replay window.
    let secret = [0x55; 32];
    let mut sender = SrtpContext::derive(&secret, b"media-dir").unwrap();
    let mut receiver = SrtpContext::derive(&secret, b"media-dir").unwrap();

    let pkt1 = RtpPacket {
        payload_type: 111,
        marker: true,
        sequence_number: 100,
        timestamp: 48_000,
        ssrc: 0xDEAD_BEEF,
        payload: b"opus-audio-frame-100".to_vec(),
    }
    .encode();

    let srtp1 = sender.protect_rtp(&pkt1, 1500).unwrap();
    assert_ne!(&srtp1[12..12 + 20], b"opus-audio-frame-100");

    // Bit-flip in ciphertext must fail auth and must NOT poison replay window.
    let mut tampered_payload = srtp1.clone();
    tampered_payload[14] ^= 0x01;
    assert_eq!(
        receiver.unprotect_rtp(&tampered_payload, 1500),
        Err(SrtpError::AuthFailed)
    );

    // Bit-flip in RTP header (AAD) must also fail auth.
    let mut tampered_header = srtp1.clone();
    tampered_header[7] ^= 0x80;
    assert_eq!(
        receiver.unprotect_rtp(&tampered_header, 1500),
        Err(SrtpError::AuthFailed)
    );

    // Authentic packet still decrypts cleanly after failed tamper attempts.
    let plain1 = receiver.unprotect_rtp(&srtp1, 1500).unwrap();
    assert_eq!(plain1, pkt1);

    // Replay of sequence number 100 is rejected.
    assert_eq!(
        receiver.unprotect_rtp(&srtp1, 1500),
        Err(SrtpError::ReplayDetected { seq: 100 })
    );

    // Out-of-order packet within 64-packet window succeeds once, then rejects replay.
    let pkt_future = RtpPacket {
        payload_type: 111,
        marker: false,
        sequence_number: 105,
        timestamp: 48_960,
        ssrc: 0xDEAD_BEEF,
        payload: b"frame-105".to_vec(),
    }
    .encode();
    let pkt_ooo = RtpPacket {
        payload_type: 111,
        marker: false,
        sequence_number: 103,
        timestamp: 48_480,
        ssrc: 0xDEAD_BEEF,
        payload: b"frame-103".to_vec(),
    }
    .encode();
    let srtp_future = sender.protect_rtp(&pkt_future, 1500).unwrap();
    let srtp_ooo = sender.protect_rtp(&pkt_ooo, 1500).unwrap();
    assert_eq!(
        receiver.unprotect_rtp(&srtp_future, 1500).unwrap(),
        pkt_future
    );
    assert_eq!(receiver.unprotect_rtp(&srtp_ooo, 1500).unwrap(), pkt_ooo);
    assert_eq!(
        receiver.unprotect_rtp(&srtp_ooo, 1500),
        Err(SrtpError::ReplayDetected { seq: 103 })
    );

    // Oversized packet rejected against budget.
    assert!(matches!(
        sender.protect_rtp(&pkt1, 16),
        Err(SrtpError::PacketTooLarge { .. })
    ));
}

// ===========================================================================
// 5. `RtcPeerPair` Loopback DataChannel + SRTP Exchange + Budgets
// ===========================================================================

#[test]
fn rtc_peer_pair_loopback_and_budget_enforcement() {
    let audio = MediaStreamTrack::new(CaptureKind::Audio, "Mic");
    let video = MediaStreamTrack::new(CaptureKind::Video, "Cam");

    let (mut pair, ch_id) = RtcPeerPair::connect_loopback(
        RtcPeerConfig::default(),
        RtcPeerConfig::default(),
        "chat",
        vec![audio, video],
    )
    .unwrap();

    assert_eq!(pair.caller.signaling_state(), SignalingState::Stable);
    assert_eq!(pair.callee.signaling_state(), SignalingState::Stable);
    assert_eq!(
        pair.caller.ice_connection_state(),
        IceConnectionState::Completed
    );
    assert_eq!(
        pair.callee.ice_connection_state(),
        IceConnectionState::Completed
    );
    assert_eq!(
        pair.caller.data_channel(ch_id).unwrap().state(),
        DataChannelState::Open
    );

    // Bidirectional SCTP DataChannel exchange.
    let rx_callee = pair
        .send_data_caller_to_callee(ch_id, b"hello from caller")
        .unwrap();
    assert_eq!(rx_callee, b"hello from caller");

    let rx_caller = pair
        .send_data_callee_to_caller(ch_id, b"hello back from callee")
        .unwrap();
    assert_eq!(rx_caller, b"hello back from callee");

    // SRTP media packet exchange across multiple sequence numbers.
    for seq in 1u16..=5 {
        let rtp = RtpPacket {
            payload_type: 96,
            marker: seq == 5,
            sequence_number: seq,
            timestamp: u32::from(seq) * 3000,
            ssrc: 0x1234_5678,
            payload: format!("vp8-keyframe-{seq}").into_bytes(),
        }
        .encode();
        let received = pair.send_rtp_caller_to_callee(&rtp).unwrap();
        assert_eq!(received, rtp);
    }

    // Budget enforcement on data channels, tracks, and message queues.
    let tight = RtcPeerConfig {
        ice_policy: IcePolicy::All,
        limits: WebRtcLimits {
            max_data_channels: 1,
            max_queued_messages: 1,
            max_queued_bytes: 16,
            max_tracks: 1,
            ..WebRtcLimits::default()
        },
    };
    let (mut tight_pair, tight_ch) = RtcPeerPair::connect_loopback(
        tight,
        tight,
        "limited",
        vec![MediaStreamTrack::new(CaptureKind::Audio, "Mic")],
    )
    .unwrap();

    assert!(matches!(
        tight_pair
            .caller
            .add_track(MediaStreamTrack::new(CaptureKind::Video, "Cam")),
        Err(WebRtcError::TrackLimitExceeded { limit: 1 })
    ));
    assert!(matches!(
        tight_pair
            .caller
            .create_data_channel(RtcDataChannelConfig::new("second")),
        Err(WebRtcError::DataChannelLimitExceeded { limit: 1 })
    ));

    // Queue 1 message on callee without draining; 2nd must hit max_queued_messages.
    let chunk1 = tight_pair.caller.send_data(tight_ch, b"12345678").unwrap();
    let chunk2 = tight_pair.caller.send_data(tight_ch, b"12345678").unwrap();
    tight_pair.callee.receive_sctp_chunk(&chunk1).unwrap();
    assert!(matches!(
        tight_pair.callee.receive_sctp_chunk(&chunk2),
        Err(WebRtcError::QueueLimitExceeded(_))
    ));

    // Oversized payload hits max_queued_bytes.
    assert!(matches!(
        tight_pair.caller.send_data(tight_ch, &[0u8; 32]),
        Err(WebRtcError::QueueLimitExceeded(_))
    ));

    // Malformed SCTP chunk decode rejected.
    assert!(matches!(
        SctpChunk::decode(&[0x00, 0x03], 64),
        Err(WebRtcError::InvalidSctpChunk(_))
    ));
}

// ===========================================================================
// 6. `MediaCaptureManager` Trusted Permissions, Activation & Revocation
// ===========================================================================

#[test]
fn media_capture_permissions_security_activation_and_revocation() {
    let https_origin = origin("https://meet.example");
    let localhost_origin = origin("http://localhost:8080");
    let insecure_origin = origin("http://insecure.example");

    // Default manager denies everything.
    let mut default_mgr = MediaCaptureManager::default_deny();
    let audio_req = CaptureRequest::get_user_media(
        https_origin.clone(),
        Some(MediaTrackConstraints::default()),
        None,
    );
    assert!(matches!(
        default_mgr.request_capture(&audio_req),
        Err(CaptureError::NotAllowedError(_))
    ));

    // Insecure origin & opaque origin rejected with SecurityError before prompting.
    let mut allow_mgr =
        MediaCaptureManager::new(ScriptedPrompt::new(CapturePermissionDecision::AllowOrigin));
    let insecure_req = CaptureRequest::get_user_media(
        insecure_origin,
        Some(MediaTrackConstraints::default()),
        None,
    );
    assert!(matches!(
        allow_mgr.request_capture(&insecure_req),
        Err(CaptureError::SecurityError(_))
    ));
    let opaque_req = CaptureRequest::get_user_media(
        Origin::opaque(),
        Some(MediaTrackConstraints::default()),
        None,
    );
    assert!(matches!(
        allow_mgr.request_capture(&opaque_req),
        Err(CaptureError::SecurityError(_))
    ));

    // Overconstrained min > max rejected.
    let bad_constraints = MediaTrackConstraints {
        width: Some(NumericRange {
            min: Some(1920),
            ideal: None,
            max: Some(640),
        }),
        ..MediaTrackConstraints::default()
    };
    let bad_req = CaptureRequest::get_user_media(https_origin.clone(), None, Some(bad_constraints));
    assert!(matches!(
        allow_mgr.request_capture(&bad_req),
        Err(CaptureError::OverconstrainedError(_))
    ));

    // Display capture without transient user activation rejected.
    let display_no_act = CaptureRequest::get_display_media(
        https_origin.clone(),
        MediaTrackConstraints::default(),
        false,
    );
    assert!(matches!(
        allow_mgr.request_capture(&display_no_act),
        Err(CaptureError::InvalidStateError(_))
    ));

    // Display capture WITH transient user activation succeeds, and is NOT persistently cached.
    let display_act = CaptureRequest::get_display_media(
        https_origin.clone(),
        MediaTrackConstraints::default(),
        true,
    );
    let display_stream = allow_mgr.request_capture(&display_act).unwrap();
    assert!(display_stream.active());
    assert!(!allow_mgr.has_origin_grant(&https_origin, CaptureKind::Display));

    // Audio + Video capture on https and localhost with AllowOrigin caching.
    let av_req = CaptureRequest::get_user_media(
        https_origin.clone(),
        Some(MediaTrackConstraints {
            sample_rate: Some(NumericRange {
                min: Some(44_100),
                ideal: Some(48_000),
                max: Some(48_000),
            }),
            ..MediaTrackConstraints::default()
        }),
        Some(MediaTrackConstraints {
            width: Some(NumericRange {
                min: Some(640),
                ideal: Some(1280),
                max: Some(1920),
            }),
            height: Some(NumericRange {
                min: Some(360),
                ideal: Some(720),
                max: Some(1080),
            }),
            frame_rate: Some(NumericRange {
                min: Some(15),
                ideal: Some(30),
                max: Some(60),
            }),
            sample_rate: None,
        }),
    );
    let stream1 = allow_mgr.request_capture(&av_req).unwrap();
    assert_eq!(stream1.tracks().len(), 2);
    assert!(allow_mgr.has_origin_grant(&https_origin, CaptureKind::Audio));
    assert!(allow_mgr.has_origin_grant(&https_origin, CaptureKind::Video));

    // Clone a track before revocation to verify clones also end on revoke_origin.
    let cloned_track = stream1.tracks()[0].clone_track();
    assert_ne!(cloned_track.id(), stream1.tracks()[0].id());
    assert_eq!(cloned_track.ready_state(), MediaTrackReadyState::Live);

    // Localhost is a secure context.
    let local_req = CaptureRequest::get_user_media(
        localhost_origin.clone(),
        Some(MediaTrackConstraints::default()),
        None,
    );
    let mut local_stream = allow_mgr.request_capture(&local_req).unwrap();
    assert!(local_stream.active());

    // Active indicators reflect both origins.
    let indicators = allow_mgr.active_indicators();
    assert!(
        indicators
            .iter()
            .any(|i| i.origin == https_origin && i.kind == CaptureKind::Audio)
    );
    assert!(
        indicators
            .iter()
            .any(|i| i.origin == https_origin && i.kind == CaptureKind::Display)
    );
    assert!(
        indicators
            .iter()
            .any(|i| i.origin == localhost_origin && i.kind == CaptureKind::Audio)
    );

    // Revoking https_origin immediately ends all live tracks & clones for that origin,
    // without affecting localhost_origin.
    let ended_count = allow_mgr.revoke_origin(&https_origin);
    assert_eq!(ended_count, 3); // 1 display + 1 audio + 1 video
    assert!(!stream1.active());
    assert!(!display_stream.active());
    assert_eq!(cloned_track.ready_state(), MediaTrackReadyState::Ended);
    assert!(!allow_mgr.has_origin_grant(&https_origin, CaptureKind::Audio));
    assert!(local_stream.active());

    // Stopping the remaining localhost track clears all indicators.
    local_stream.stop_all();
    assert!(!local_stream.active());
    assert!(allow_mgr.active_indicators().is_empty());

    // CaptureLimits enforcement.
    let mut limited_mgr = MediaCaptureManager::with_limits(
        ScriptedPrompt::new(CapturePermissionDecision::AllowOnce),
        CaptureLimits {
            max_origins: 1,
            max_tracks_per_origin: 1,
            max_total_tracks: 1,
        },
    )
    .unwrap();
    let _live = limited_mgr.request_capture(&audio_req).unwrap();
    assert!(matches!(
        limited_mgr.request_capture(&audio_req),
        Err(CaptureError::LimitExceeded(_))
    ));
}

// ===========================================================================
// 7. Codec/Container Conformance Matrix (`rustic_codecs` + Media Containers)
// ===========================================================================

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContainerFormat {
    Wav,
    Flac,
    OggOpus,
    IvfVp8,
    IvfVp9,
    IvfAv1,
    WebM,
    Fmp4,
}

fn validate_media_container_header(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<ContainerFormat, &'static str> {
    if bytes.len() > max_bytes {
        return Err("container exceeds byte budget");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Ok(ContainerFormat::Wav);
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"fLaC" {
        return Ok(ContainerFormat::Flac);
    }
    if bytes.len() >= 36 && &bytes[0..4] == b"OggS" && bytes.windows(8).any(|w| w == b"OpusHead") {
        return Ok(ContainerFormat::OggOpus);
    }
    if bytes.len() >= 32 && &bytes[0..4] == b"DKIF" {
        return match &bytes[8..12] {
            b"VP80" => Ok(ContainerFormat::IvfVp8),
            b"VP90" => Ok(ContainerFormat::IvfVp9),
            b"AV01" => Ok(ContainerFormat::IvfAv1),
            _ => Err("unsupported IVF FourCC"),
        };
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Ok(ContainerFormat::WebM);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if box_size < 12 || box_size > bytes.len() {
            return Err("truncated or invalid ISO-BMFF ftyp box");
        }
        return Ok(ContainerFormat::Fmp4);
    }
    Err("unrecognized or truncated media container")
}

#[test]
fn codec_and_container_conformance_matrix() {
    // Minimal valid container headers across WAV, FLAC, Ogg/Opus, IVF/VP8/VP9/AV1, WebM, fMP4.
    let wav = b"RIFF\x24\x00\x00\x00WAVEfmt ";
    let flac = b"fLaC\x80\x00\x00\x22";
    let mut ogg_opus = vec![0u8; 40];
    ogg_opus[0..4].copy_from_slice(b"OggS");
    ogg_opus[28..36].copy_from_slice(b"OpusHead");

    let make_ivf = |fourcc: &[u8; 4]| {
        let mut buf = vec![0u8; 32];
        buf[0..4].copy_from_slice(b"DKIF");
        buf[6..8].copy_from_slice(&32u16.to_le_bytes());
        buf[8..12].copy_from_slice(fourcc);
        buf
    };
    let ivf_vp8 = make_ivf(b"VP80");
    let ivf_vp9 = make_ivf(b"VP90");
    let ivf_av1 = make_ivf(b"AV01");
    let webm = [0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01];
    let fmp4 = b"\x00\x00\x00\x14ftypisom\x00\x00\x02\x00isom";

    assert_eq!(
        validate_media_container_header(wav, 1024),
        Ok(ContainerFormat::Wav)
    );
    assert_eq!(
        validate_media_container_header(flac, 1024),
        Ok(ContainerFormat::Flac)
    );
    assert_eq!(
        validate_media_container_header(&ogg_opus, 1024),
        Ok(ContainerFormat::OggOpus)
    );
    assert_eq!(
        validate_media_container_header(&ivf_vp8, 1024),
        Ok(ContainerFormat::IvfVp8)
    );
    assert_eq!(
        validate_media_container_header(&ivf_vp9, 1024),
        Ok(ContainerFormat::IvfVp9)
    );
    assert_eq!(
        validate_media_container_header(&ivf_av1, 1024),
        Ok(ContainerFormat::IvfAv1)
    );
    assert_eq!(
        validate_media_container_header(&webm, 1024),
        Ok(ContainerFormat::WebM)
    );
    assert_eq!(
        validate_media_container_header(fmp4, 1024),
        Ok(ContainerFormat::Fmp4)
    );

    // Truncated, invalid, and over-budget containers must fail cleanly.
    assert!(validate_media_container_header(b"RIFF\x00\x00", 1024).is_err());
    assert!(validate_media_container_header(&make_ivf(b"XXXX"), 1024).is_err());
    assert!(validate_media_container_header(b"\x00\x00\x00\xFFftypisom", 1024).is_err());
    assert!(validate_media_container_header(fmp4, 8).is_err());

    // Verify `rustic_codecs::media` container sniffing & bounded demux rejection across
    // WAV, FLAC, Ogg/Opus, IVF (VP8/VP9/AV1), WebM, and fMP4/ISO-BMFF.
    let media_limits = MediaLimits::default();
    assert_eq!(sniff_container(wav), Some(CodecContainerFormat::Wav));
    assert_eq!(sniff_container(flac), Some(CodecContainerFormat::Flac));
    assert_eq!(
        sniff_container(&ogg_opus),
        Some(CodecContainerFormat::OggOpus)
    );
    assert_eq!(sniff_container(&ivf_vp8), Some(CodecContainerFormat::Ivf));
    assert_eq!(sniff_container(&ivf_vp9), Some(CodecContainerFormat::Ivf));
    assert_eq!(sniff_container(&ivf_av1), Some(CodecContainerFormat::Ivf));
    assert_eq!(sniff_container(&webm), Some(CodecContainerFormat::WebM));
    assert_eq!(sniff_container(fmp4), Some(CodecContainerFormat::IsoBmff));
    assert_eq!(sniff_container(b"garbage"), None);

    // Truncated / malformed container payloads must fail atomically without panicking.
    assert!(demux_container(b"RIFF\x00\x00", &media_limits).is_err());
    assert!(demux_container(b"fLaC\x00", &media_limits).is_err());
    assert!(demux_container(b"OggS\x00", &media_limits).is_err());
    assert!(demux_container(b"DKIF\x00", &media_limits).is_err());
    assert!(demux_container(&[0x1A, 0x45, 0xDF, 0xA3], &media_limits).is_err());
    assert!(demux_container(b"\x00\x00\x00\xFFftypisom", &media_limits).is_err());

    // Verify `rustic_codecs` bounded image/AVIF decode/reject behavior directly.
    let token = CancellationToken::default();
    let limits = DecodeLimits {
        max_width: 64,
        max_height: 64,
        max_bytes: 16 * 1024,
        max_frames: 4,
    };
    assert_eq!(sniff(b"not-an-image"), None);
    assert_eq!(
        decode_image(b"not-an-image", limits, &token),
        Err(ImageError::Signature)
    );
    assert_eq!(
        decode_image(b"\x89PNG\r\n\x1a\n\x00\x00", limits, &token),
        Err(ImageError::Truncated)
    );
    assert!(parse_avif(b"\x00\x00\x00\x14ftypavif", AvifLimits::default(), &token).is_err());
    assert!(matches!(
        evaluate_image_format(b"image/avif"),
        CodecFormatDecision::Supported { .. }
    ));
    assert!(matches!(
        evaluate_image_format(b"image/jxl"),
        CodecFormatDecision::Declined { .. }
    ));
}
