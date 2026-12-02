//! Integration tests for M11 WebAuthn/Passkeys (`devices.credentials`),
//! Payment Request validation (`devices.payments`), and Notifications/Push/VAPID/Badging
//! (`devices.notifications`).

use rustic_net::webauthn::{
    AuthenticatorData, AuthenticatorProvider, BadgeState, CborError, CborValue, ClientDataJson,
    CoseAlgorithm, CosePublicKey, CurrencyAmount, NotificationError, NotificationPermission,
    PaymentDetails, PaymentError, PaymentHandlerRegistry, PaymentItem, PaymentMethodData,
    PublicKeyCredentialCreationOptions, PublicKeyCredentialRequestOptions, PushSubscriptionKeys,
    UserVerificationRequirement, VapidKey, VirtualAuthenticator, WebAuthnError, WebAuthnLimits,
    base64url_encode, decode_cbor, encode_cbor, rp_id_matches_origin,
    validate_payment_method_identifier, validate_push_endpoint, verify_assertion,
    verify_assertion_with_options, verify_registration, verify_registration_with_options,
};

fn creation_options(
    rp_id: &str,
    challenge: &[u8],
    alg: CoseAlgorithm,
) -> PublicKeyCredentialCreationOptions {
    PublicKeyCredentialCreationOptions {
        rp_id: rp_id.to_owned(),
        rp_name: "Example Corp".to_owned(),
        user_id: b"user-handle-42".to_vec(),
        user_name: "alice@example.com".to_owned(),
        challenge: challenge.to_vec(),
        pub_key_cred_params: vec![alg],
        user_verification: UserVerificationRequirement::Preferred,
        exclude_credentials: Vec::new(),
    }
}

fn request_options(
    rp_id: &str,
    challenge: &[u8],
    cred_id: Vec<u8>,
) -> PublicKeyCredentialRequestOptions {
    PublicKeyCredentialRequestOptions {
        rp_id: rp_id.to_owned(),
        challenge: challenge.to_vec(),
        allow_credentials: vec![cred_id],
        user_verification: UserVerificationRequirement::Preferred,
    }
}

// ---------------------------------------------------------------------------
// WebAuthn End-to-End: ES256 & Ed25519
// ---------------------------------------------------------------------------

#[test]
fn webauthn_es256_registration_and_assertion_end_to_end() {
    let mut auth = VirtualAuthenticator::default();
    let origin = "https://login.example.com";
    let rp_id = "example.com";
    let reg_challenge = b"registration-challenge-es256-0123456789";

    let reg_resp = auth
        .make_credential(
            origin,
            &creation_options(rp_id, reg_challenge, CoseAlgorithm::Es256),
        )
        .expect("ES256 registration should succeed");
    assert_eq!(reg_resp.public_key.algorithm(), CoseAlgorithm::Es256);

    let verified_reg = verify_registration(origin, reg_challenge, rp_id, &reg_resp)
        .expect("ES256 registration verification should succeed");
    let mut stored = verified_reg.credential;
    assert_eq!(stored.rp_id, rp_id);
    assert_eq!(stored.sign_count, 1);

    let auth_challenge = b"assertion-challenge-es256-9876543210";
    let assert_resp = auth
        .get_assertion(
            origin,
            &request_options(rp_id, auth_challenge, stored.credential_id.clone()),
        )
        .expect("ES256 assertion should succeed");

    let verified_assert = verify_assertion(origin, auth_challenge, rp_id, &stored, &assert_resp)
        .expect("ES256 assertion verification should succeed");
    assert_eq!(verified_assert.new_sign_count, 2);
    stored.sign_count = verified_assert.new_sign_count;

    // A second assertion with a fresh challenge must advance signCount to 3.
    let auth_challenge_2 = b"assertion-challenge-es256-second-use";
    let assert_resp_2 = auth
        .get_assertion(
            origin,
            &request_options(rp_id, auth_challenge_2, stored.credential_id.clone()),
        )
        .expect("second ES256 assertion should succeed");
    let verified_assert_2 =
        verify_assertion(origin, auth_challenge_2, rp_id, &stored, &assert_resp_2)
            .expect("second ES256 assertion verification should succeed");
    assert_eq!(verified_assert_2.new_sign_count, 3);
}

#[test]
fn webauthn_ed25519_registration_and_assertion_end_to_end() {
    let mut auth = VirtualAuthenticator::default();
    let origin = "http://localhost:8080";
    let rp_id = "localhost";
    let reg_challenge = b"registration-challenge-ed25519-abcdef";

    let reg_resp = auth
        .make_credential(
            origin,
            &creation_options(rp_id, reg_challenge, CoseAlgorithm::EdDsa),
        )
        .expect("Ed25519 registration should succeed on http://localhost");
    assert_eq!(reg_resp.public_key.algorithm(), CoseAlgorithm::EdDsa);

    let verified_reg = verify_registration(origin, reg_challenge, rp_id, &reg_resp)
        .expect("Ed25519 registration verification should succeed");
    let stored = verified_reg.credential;
    assert!(matches!(stored.public_key, CosePublicKey::Ed25519 { .. }));

    let auth_challenge = b"assertion-challenge-ed25519-xyz123";
    let assert_resp = auth
        .get_assertion(
            origin,
            &request_options(rp_id, auth_challenge, stored.credential_id.clone()),
        )
        .expect("Ed25519 assertion should succeed");

    let verified_assert = verify_assertion(origin, auth_challenge, rp_id, &stored, &assert_resp)
        .expect("Ed25519 assertion verification should succeed");
    assert_eq!(verified_assert.new_sign_count, 2);
}

// ---------------------------------------------------------------------------
// WebAuthn Negative & Security Tests
// ---------------------------------------------------------------------------

#[test]
fn rp_id_validation_rejects_spoofing_insecure_origins_and_invalid_hosts() {
    // Valid cases
    assert!(rp_id_matches_origin("example.com", "https://example.com").is_ok());
    assert!(rp_id_matches_origin("example.com", "https://sub.login.example.com:8443").is_ok());
    assert!(rp_id_matches_origin("localhost", "http://localhost:3000").is_ok());

    // Spoofing / unrelated domain
    assert_eq!(
        rp_id_matches_origin("example.com", "https://evil.com"),
        Err(WebAuthnError::RpIdMismatch)
    );
    assert_eq!(
        rp_id_matches_origin("example.com", "https://notexample.com"),
        Err(WebAuthnError::RpIdMismatch)
    );
    // Public suffix cannot be used as RP ID
    assert_eq!(
        rp_id_matches_origin("com", "https://example.com"),
        Err(WebAuthnError::RpIdMismatch)
    );
    assert_eq!(
        rp_id_matches_origin("co.uk", "https://shop.co.uk"),
        Err(WebAuthnError::RpIdMismatch)
    );

    // Insecure origin
    assert_eq!(
        rp_id_matches_origin("example.com", "http://example.com"),
        Err(WebAuthnError::InsecureOrigin)
    );

    // IP literals, ports, trailing dots, invalid labels
    assert!(matches!(
        rp_id_matches_origin("127.0.0.1", "https://127.0.0.1"),
        Err(WebAuthnError::InvalidOrigin(_))
    ));
    assert!(matches!(
        rp_id_matches_origin("127.0.0.1", "https://example.com"),
        Err(WebAuthnError::InvalidRpId(_))
    ));
    assert!(matches!(
        rp_id_matches_origin("example.com:443", "https://example.com"),
        Err(WebAuthnError::InvalidRpId(_))
    ));
    assert!(matches!(
        rp_id_matches_origin("example.com.", "https://example.com"),
        Err(WebAuthnError::InvalidRpId(_))
    ));
    assert!(matches!(
        rp_id_matches_origin("-bad.example.com", "https://example.com"),
        Err(WebAuthnError::InvalidRpId(_))
    ));
}

#[test]
fn webauthn_rejects_challenge_mismatch_tampered_signature_and_cloned_counter() {
    let mut auth = VirtualAuthenticator::default();
    let origin = "https://example.com";
    let rp_id = "example.com";
    let reg_challenge = b"reg-challenge-1111111111111111";

    let reg_resp = auth
        .make_credential(
            origin,
            &creation_options(rp_id, reg_challenge, CoseAlgorithm::Es256),
        )
        .expect("registration should succeed");

    // Wrong challenge during registration verification
    assert_eq!(
        verify_registration(origin, b"wrong-challenge-2222222222", rp_id, &reg_resp),
        Err(WebAuthnError::ChallengeMismatch)
    );

    let mut stored = verify_registration(origin, reg_challenge, rp_id, &reg_resp)
        .expect("registration verification should succeed")
        .credential;

    let auth_challenge = b"auth-challenge-3333333333333333";
    let assert_resp = auth
        .get_assertion(
            origin,
            &request_options(rp_id, auth_challenge, stored.credential_id.clone()),
        )
        .expect("assertion should succeed");

    // Challenge mismatch on assertion
    assert_eq!(
        verify_assertion(
            origin,
            b"wrong-auth-challenge",
            rp_id,
            &stored,
            &assert_resp
        ),
        Err(WebAuthnError::ChallengeMismatch)
    );

    // Tampered signature must fail cryptographic verification
    let mut tampered = assert_resp.clone();
    if let Some(last) = tampered.signature.last_mut() {
        *last ^= 0xff;
    }
    assert_eq!(
        verify_assertion(origin, auth_challenge, rp_id, &stored, &tampered),
        Err(WebAuthnError::InvalidSignature)
    );

    // Accept valid assertion and advance stored signCount to 2
    let verified = verify_assertion(origin, auth_challenge, rp_id, &stored, &assert_resp)
        .expect("valid assertion should succeed");
    stored.sign_count = verified.new_sign_count;
    assert_eq!(stored.sign_count, 2);

    // Simulate cloned authenticator: counter does not increment (stays at 2)
    auth.set_sign_count_increment(0);
    let replay_challenge = b"replay-challenge-44444444444444";
    let cloned_resp = auth
        .get_assertion(
            origin,
            &request_options(rp_id, replay_challenge, stored.credential_id.clone()),
        )
        .expect("virtual authenticator signs with frozen counter");
    assert_eq!(
        verify_assertion(origin, replay_challenge, rp_id, &stored, &cloned_resp),
        Err(WebAuthnError::ClonedAuthenticator {
            stored: 2,
            received: 2,
        })
    );
}

#[test]
fn webauthn_enforces_uv_credential_limits_and_exclude_list() {
    let limits = WebAuthnLimits {
        max_credentials_per_rp: 1,
        ..WebAuthnLimits::default()
    };
    let mut auth = VirtualAuthenticator::new(limits);
    auth.set_user_verified(false);

    let origin = "https://example.com";
    let rp_id = "example.com";
    let challenge = b"uv-test-challenge-1234567890";

    // UV required fails when authenticator cannot verify user (and does not store credential).
    let mut uv_opts = creation_options(rp_id, challenge, CoseAlgorithm::EdDsa);
    uv_opts.user_verification = UserVerificationRequirement::Required;
    assert_eq!(
        auth.make_credential(origin, &uv_opts),
        Err(WebAuthnError::UserVerificationRequired)
    );
    assert_eq!(auth.credential_count(rp_id), 0);

    // UV discouraged succeeds, but RP requiring UV rejects it.
    let mut no_uv_opts = creation_options(rp_id, challenge, CoseAlgorithm::EdDsa);
    no_uv_opts.user_verification = UserVerificationRequirement::Discouraged;
    let reg = auth
        .make_credential(origin, &no_uv_opts)
        .expect("discouraged UV registration should succeed");
    assert_eq!(
        verify_registration_with_options(origin, challenge, rp_id, &reg, true, &limits),
        Err(WebAuthnError::UserVerificationRequired)
    );
    let stored = verify_registration_with_options(origin, challenge, rp_id, &reg, false, &limits)
        .expect("non-UV verification should succeed")
        .credential;

    // Excluded credential is rejected before limit check.
    let mut exclude_opts = creation_options(rp_id, challenge, CoseAlgorithm::EdDsa);
    exclude_opts.exclude_credentials = vec![stored.credential_id.clone()];
    assert_eq!(
        auth.make_credential(origin, &exclude_opts),
        Err(WebAuthnError::CredentialAlreadyExists)
    );

    // Second credential for same RP hits max_credentials_per_rp = 1.
    assert_eq!(
        auth.make_credential(origin, &no_uv_opts),
        Err(WebAuthnError::CredentialLimitExceeded)
    );
    assert_eq!(auth.credential_count(rp_id), 1);

    // Verify assertion also enforces require_uv = true.
    let assert_resp = auth
        .get_assertion(
            origin,
            &PublicKeyCredentialRequestOptions {
                rp_id: rp_id.to_owned(),
                challenge: challenge.to_vec(),
                allow_credentials: vec![stored.credential_id.clone()],
                user_verification: UserVerificationRequirement::Discouraged,
            },
        )
        .expect("discouraged UV assertion should succeed");
    assert_eq!(
        verify_assertion_with_options(
            origin,
            challenge,
            rp_id,
            &stored,
            &assert_resp,
            true,
            &limits
        ),
        Err(WebAuthnError::UserVerificationRequired)
    );
}

// ---------------------------------------------------------------------------
// Bounded CBOR & AuthenticatorData Tests
// ---------------------------------------------------------------------------

#[test]
fn cbor_round_trip_and_limit_enforcement() {
    let limits = WebAuthnLimits::default();
    let sample = CborValue::Map(vec![
        (CborValue::Unsigned(1), CborValue::Unsigned(2)),
        (CborValue::Negative(-7), CborValue::Bool(true)),
        (
            CborValue::Text("nested".into()),
            CborValue::Array(vec![
                CborValue::Bytes(vec![1, 2, 3, 4]),
                CborValue::Bool(false),
                CborValue::Negative(-1000),
            ]),
        ),
    ]);
    let encoded = encode_cbor(&sample, &limits).expect("CBOR encode should succeed");
    let decoded = decode_cbor(&encoded, &limits).expect("CBOR decode should succeed");
    assert_eq!(decoded, sample);

    // Trailing byte rejection
    let mut with_trailing = encoded.clone();
    with_trailing.push(0x00);
    assert_eq!(
        decode_cbor(&with_trailing, &limits),
        Err(CborError::TrailingBytes)
    );

    // Depth limit rejection (build nested arrays exceeding max_cbor_depth = 4)
    let tight = WebAuthnLimits {
        max_cbor_depth: 4,
        max_cbor_bytes: 64,
        max_cbor_items: 20,
        ..WebAuthnLimits::default()
    };
    let mut deep_bytes = vec![0x81; 6]; // 6 nested 1-element arrays
    deep_bytes.push(0x00);
    assert_eq!(
        decode_cbor(&deep_bytes, &tight),
        Err(CborError::DepthLimitExceeded)
    );

    // Size limit rejection
    let oversized = vec![0x00; 65];
    assert_eq!(
        decode_cbor(&oversized, &tight),
        Err(CborError::SizeLimitExceeded)
    );

    // Item count limit rejection
    let mut too_many_items = vec![0x98, 25]; // array of 25 items (> max_cbor_items = 20)
    too_many_items.extend(std::iter::repeat_n(0x00u8, 25));
    assert_eq!(
        decode_cbor(&too_many_items, &tight),
        Err(CborError::ItemLimitExceeded)
    );

    // ClientDataJson round-trip + AuthenticatorData truncated check
    let cdj = ClientDataJson::build(
        "webauthn.get",
        b"abc",
        "https://example.com",
        false,
        &limits,
    )
    .expect("clientDataJSON build should succeed");
    let parsed =
        ClientDataJson::verify(&cdj, "webauthn.get", b"abc", "https://example.com", &limits)
            .expect("clientDataJSON verify should succeed");
    assert_eq!(parsed.challenge, base64url_encode(b"abc"));
    assert!(AuthenticatorData::decode(&[0u8; 10], &limits).is_err());
}

// ---------------------------------------------------------------------------
// Payment Request Validation Tests (`devices.payments`)
// ---------------------------------------------------------------------------

#[test]
fn payment_request_validates_currency_amounts_negative_total_and_methods() {
    // Valid currency and amounts (including negative discount line item)
    let total_amt = CurrencyAmount::new("USD", "19.99").expect("valid USD amount");
    let discount_amt = CurrencyAmount::new("USD", "-5.00").expect("valid discount amount");
    assert!(!total_amt.is_negative());
    assert!(discount_amt.is_negative());

    let total_item = PaymentItem::new("Total", total_amt, false).expect("valid total item");
    let discount_item =
        PaymentItem::new("Promo Discount", discount_amt, false).expect("valid discount item");
    let details = PaymentDetails::new(Some("order-1".into()), total_item, vec![discount_item])
        .expect("valid PaymentDetails");
    assert_eq!(details.display_items().len(), 1);

    // Invalid currencies
    assert!(matches!(
        CurrencyAmount::new("usd", "10.00"),
        Err(PaymentError::InvalidCurrency(_))
    ));
    assert!(matches!(
        CurrencyAmount::new("US", "10.00"),
        Err(PaymentError::InvalidCurrency(_))
    ));
    assert!(matches!(
        CurrencyAmount::new("US1", "10.00"),
        Err(PaymentError::InvalidCurrency(_))
    ));

    // Invalid amounts
    for bad in ["", "-", ".50", "10.", "+10.00", "1e4", "10.00.1", " 10.00"] {
        assert!(
            matches!(
                CurrencyAmount::new("EUR", bad),
                Err(PaymentError::InvalidAmount(_))
            ),
            "expected InvalidAmount for {bad:?}"
        );
    }

    // Negative total must be rejected (including -0.00 per W3C Payment Request §5.1)
    let neg_total = PaymentItem::new(
        "Total",
        CurrencyAmount::new("USD", "-0.01").expect("valid negative amount"),
        false,
    )
    .expect("valid item");
    assert_eq!(
        PaymentDetails::new(None, neg_total, Vec::new()),
        Err(PaymentError::NegativeTotal)
    );
    let neg_zero_total = PaymentItem::new(
        "Total",
        CurrencyAmount::new("USD", "-0.00").expect("valid -0.00"),
        false,
    )
    .expect("valid item");
    assert_eq!(
        PaymentDetails::new(None, neg_zero_total, Vec::new()),
        Err(PaymentError::NegativeTotal)
    );

    // Payment method identifier validation
    assert!(validate_payment_method_identifier("https://pay.example.com/method").is_ok());
    assert!(validate_payment_method_identifier("basic-card").is_ok());
    assert!(validate_payment_method_identifier("secure-payment-confirmation").is_ok());
    assert!(validate_payment_method_identifier("http://pay.example.com/method").is_err());
    assert!(
        validate_payment_method_identifier("https://user:pass@pay.example.com/method").is_err()
    );
    assert!(validate_payment_method_identifier("Basic-Card").is_err());
    assert!(validate_payment_method_identifier("bad--name").is_err());

    // Registry checks: secure context, user activation, duplicates, supported match
    let mut registry = PaymentHandlerRegistry::new();
    registry
        .register("https://pay.example.com/v1")
        .expect("register URL method");
    registry
        .register("basic-card")
        .expect("register short method");

    let method = PaymentMethodData::new("https://pay.example.com/v1", None).expect("valid method");
    assert_eq!(
        registry.validate_request(
            "http://shop.example.com",
            true,
            std::slice::from_ref(&method),
            &details
        ),
        Err(PaymentError::InsecureContext)
    );
    assert_eq!(
        registry.validate_request(
            "https://shop.example.com",
            false,
            std::slice::from_ref(&method),
            &details
        ),
        Err(PaymentError::UserActivationRequired)
    );
    assert_eq!(
        registry.validate_request(
            "https://shop.example.com",
            true,
            &[method.clone(), method.clone()],
            &details
        ),
        Err(PaymentError::DuplicateMethodIdentifier(
            "https://pay.example.com/v1".into()
        ))
    );
    assert_eq!(
        registry.validate_request("https://shop.example.com", true, &[method], &details),
        Ok("https://pay.example.com/v1".into())
    );
}

// ---------------------------------------------------------------------------
// Notifications, Push, VAPID & Badging Tests (`devices.notifications`)
// ---------------------------------------------------------------------------

#[test]
fn notifications_push_vapid_and_badge_validation() {
    // NotificationPermission
    assert_eq!(NotificationPermission::Default.as_str(), "default");
    assert!(!NotificationPermission::Default.can_show());
    assert_eq!(NotificationPermission::Granted.as_str(), "granted");
    assert!(NotificationPermission::Granted.can_show());
    assert_eq!(NotificationPermission::Denied.as_str(), "denied");
    assert!(!NotificationPermission::Denied.can_show());

    // PushSubscriptionKeys: valid 65-byte uncompressed P-256 + 16-byte auth
    let mut valid_p256 = [0x11u8; 65];
    valid_p256[0] = 0x04;
    let valid_auth = [0x22u8; 16];

    let keys = PushSubscriptionKeys::from_slices(&valid_p256, &valid_auth)
        .expect("valid push keys should succeed");
    let round_tripped =
        PushSubscriptionKeys::from_base64url(&keys.p256dh_base64url(), &keys.auth_base64url())
            .expect("base64url round-trip should succeed");
    assert_eq!(round_tripped, keys);

    // Invalid p256dh length & format
    assert_eq!(
        PushSubscriptionKeys::from_slices(&[0x04; 64], &valid_auth),
        Err(NotificationError::InvalidP256dhKeyLength(64))
    );
    let mut compressed_p256 = [0x11u8; 65];
    compressed_p256[0] = 0x02;
    assert_eq!(
        PushSubscriptionKeys::from_slices(&compressed_p256, &valid_auth),
        Err(NotificationError::InvalidP256dhKeyFormat)
    );
    let mut zero_point = [0u8; 65];
    zero_point[0] = 0x04;
    assert_eq!(
        PushSubscriptionKeys::from_slices(&zero_point, &valid_auth),
        Err(NotificationError::InvalidP256dhKeyFormat)
    );

    // Invalid auth secret length
    assert_eq!(
        PushSubscriptionKeys::from_slices(&valid_p256, &[0x22; 15]),
        Err(NotificationError::InvalidAuthSecretLength(15))
    );

    // VAPID key & subject validation
    let vapid = VapidKey::from_bytes(&valid_p256).expect("valid VAPID key");
    let vapid_rt =
        VapidKey::from_base64url(&vapid.to_base64url()).expect("valid base64url VAPID key");
    assert_eq!(vapid_rt, vapid);
    assert!(matches!(
        VapidKey::from_bytes(&[0x04; 32]),
        Err(NotificationError::InvalidVapidKey(_))
    ));
    assert!(VapidKey::validate_subject("mailto:ops@example.com").is_ok());
    assert!(VapidKey::validate_subject("https://push.example.com").is_ok());
    assert!(VapidKey::validate_subject("http://push.example.com").is_err());
    assert!(VapidKey::validate_subject("mailto:not-an-email").is_err());

    // Push endpoint validation
    assert!(validate_push_endpoint("https://fcm.googleapis.com/fcm/send/abc").is_ok());
    assert!(validate_push_endpoint("http://push.example.com/send").is_err());

    // BadgeState transitions (W3C Badging API §4)
    let mut badge = BadgeState::new();
    assert_eq!(badge, BadgeState::Cleared);
    badge.set(None);
    assert_eq!(badge, BadgeState::Flag);
    badge.set(Some(5));
    assert_eq!(badge, BadgeState::Count(5));
    badge.set(Some(0));
    assert_eq!(badge, BadgeState::Cleared);
    badge.set(Some(42));
    assert_eq!(badge, BadgeState::Count(42));
    badge.clear();
    assert_eq!(badge, BadgeState::Cleared);
}
