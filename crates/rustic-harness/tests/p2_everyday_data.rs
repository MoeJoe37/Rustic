//! Integration tests for P2 Wave 2 everyday browser data & tools:
//! - `features.downloads` (progress, pause/resume Range headers, download folder
//!   config, dangerous file quarantine hold + confirm/discard, pays TD-301)
//! - `features.passwords` (PBKDF2+CTR+HMAC encrypted vault, lock/unlock,
//!   exact-origin security, save/update prompts, password generator, CSV I/O)
//! - `features.autofill` (addresses, Luhn-validated payment cards, HTTPS-only
//!   card fill, autocomplete matching)
//! - `features.profiles` (isolated per-profile directories, create/rename/
//!   switch/delete, text round-trip)
//! - `features.spellcheck` (dictionary, inflections, custom words,
//!   Damerau-Levenshtein suggestions, URL/email skipping, replacement)
//! - `ui.app_icon` (vector SVG, multi-res RGBA, X11 _NET_WM_ICON, Windows ICO,
//!   Linux desktop entry)

use rustic_harness::app_icon::{
    APP_ICON_SVG, DESKTOP_ENTRY, STANDARD_ICON_SIZES, encode_net_wm_icon, encode_windows_ico,
    render_app_icon_rgba,
};
use rustic_harness::autofill::{
    AddressProfile, AutofillStore, CardNetwork, FillAssignment, luhn_valid,
};
use rustic_harness::downloads::{
    Danger, DownloadFolderConfig, DownloadManager, DownloadResumeHeaders, DownloadState,
};
use rustic_harness::passwords::{PasswordPolicy, PasswordVault, SavePromptAction, VaultError};
use rustic_harness::profiles::ProfileRegistry;
use rustic_harness::spellcheck::{SpellChecker, html_spellcheck_enabled};

#[test]
fn downloads_support_progress_pause_resume_folder_and_danger_hold() {
    let mut mgr = DownloadManager::new(DownloadFolderConfig {
        directory: "/home/user/Downloads".to_owned(),
        ask_where: false,
    });
    assert_eq!(mgr.config().directory, "/home/user/Downloads");

    // 1. Safe PDF: progress -> pause -> resume Range headers -> complete.
    let pdf = mgr.start(
        "../../report.pdf",
        "https://docs.example/report.pdf",
        Some(1000),
        Some("\"v1-etag\"".to_owned()),
        None,
        10,
    );
    assert_eq!(mgr.get(pdf).unwrap().name, "report.pdf");
    assert_eq!(mgr.get(pdf).unwrap().danger, Danger::Safe);
    assert!(mgr.advance_progress(pdf, 400));
    assert!((mgr.get(pdf).unwrap().progress_fraction().unwrap() - 0.4).abs() < 1e-6);

    assert!(mgr.pause(pdf));
    let headers = mgr.resume(pdf).expect("resume headers");
    assert_eq!(
        headers,
        DownloadResumeHeaders {
            range: "bytes=400-".to_owned(),
            if_range: Some("\"v1-etag\"".to_owned()),
        }
    );
    assert!(mgr.advance_progress(pdf, 600));
    let done = mgr.finish_transfer(pdf, 20).unwrap();
    assert_eq!(
        done,
        DownloadState::Completed {
            path: "/home/user/Downloads/report.pdf".to_owned(),
            bytes: 1000,
        }
    );
    assert_eq!(mgr.history().list().len(), 1);

    // 2. Dangerous executable: held in quarantine until confirmed or discarded.
    let exe = mgr.start(
        "installer.exe",
        "https://downloads.example/installer.exe",
        Some(500),
        None,
        None,
        30,
    );
    assert_eq!(mgr.get(exe).unwrap().danger, Danger::Dangerous);
    mgr.advance_progress(exe, 500);
    let held = mgr.finish_transfer(exe, 35).unwrap();
    assert!(matches!(
        held,
        DownloadState::AwaitingDangerConfirmation {
            ref staged_path,
            ref target_path,
            bytes: 500
        } if staged_path.ends_with(".rusticquarantine") && target_path.ends_with("/installer.exe")
    ));
    // Confirm keep moves it to Completed & records history.
    let kept = mgr.confirm_keep(exe, 40).expect("confirm keep");
    assert_eq!(kept, "/home/user/Downloads/installer.exe");
    assert_eq!(mgr.history().list().len(), 2);

    // 3. Dangerous script discarded by user.
    let sh = mgr.start(
        "install.sh",
        "https://bad.example/install.sh",
        None,
        None,
        None,
        50,
    );
    mgr.advance_progress(sh, 128);
    mgr.finish_transfer(sh, 51);
    assert!(mgr.discard(sh, 52));
    assert_eq!(mgr.get(sh).unwrap().state, DownloadState::Cancelled);
}

#[test]
fn password_vault_encrypts_enforces_exact_origin_generates_and_imports_csv() {
    let salt = [0x42u8; 16];
    let nonce = [0x99u8; 16];
    let mut vault = PasswordVault::create("master-passphrase-2026!", salt);
    assert!(vault.is_unlocked());

    assert_eq!(
        vault
            .detect_save_or_update("https://bank.example/login", "alice", "s3cr3t!")
            .unwrap(),
        SavePromptAction::OfferSave
    );
    vault
        .save("https://bank.example/login", "alice", "s3cr3t!", 100)
        .unwrap();
    assert_eq!(
        vault
            .detect_save_or_update("https://bank.example", "alice", "s3cr3t!")
            .unwrap(),
        SavePromptAction::NoPrompt
    );
    assert_eq!(
        vault
            .detect_save_or_update("https://bank.example", "alice", "new-pass!")
            .unwrap(),
        SavePromptAction::OfferUpdate
    );

    // Exact-origin autofill rejects HTTP downgrade and cross-origin hosts.
    assert_eq!(
        vault
            .matches_for_origin("https://bank.example")
            .unwrap()
            .len(),
        1
    );
    assert!(
        vault
            .matches_for_origin("http://bank.example")
            .unwrap()
            .is_empty()
    );
    assert!(
        vault
            .matches_for_origin("https://evil.example")
            .unwrap()
            .is_empty()
    );

    // Never-save list suppresses prompts.
    vault.add_never_save("https://kiosk.example").unwrap();
    assert_eq!(
        vault
            .detect_save_or_update("https://kiosk.example", "bob", "pw")
            .unwrap(),
        SavePromptAction::NoPrompt
    );

    // Seal, lock (refusing access), tamper detection, wrong password rejection, and valid unlock.
    let sealed = vault.seal(nonce).unwrap();
    assert!(!sealed.windows(7).any(|w| w == b"s3cr3t!"));
    vault.lock();
    assert!(!vault.is_unlocked());
    assert_eq!(
        vault.matches_for_origin("https://bank.example"),
        Err(VaultError::Locked)
    );

    assert!(PasswordVault::unlock_from_sealed("wrong-pass", &sealed).is_err());
    let mut tampered = sealed.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0xff;
    assert!(PasswordVault::unlock_from_sealed("master-passphrase-2026!", &tampered).is_err());

    let reopened = PasswordVault::unlock_from_sealed("master-passphrase-2026!", &sealed)
        .expect("unlock valid vault");
    let creds = reopened.matches_for_origin("https://bank.example").unwrap();
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0].username, "alice");
    assert_eq!(creds[0].password, "s3cr3t!");

    // CSV export/import round-trip.
    let csv = reopened.export_csv().unwrap();
    let mut fresh = PasswordVault::create("other", [1u8; 16]);
    let (imported, skipped) = fresh.import_csv(&csv, 200).unwrap();
    assert_eq!((imported, skipped), (1, 0));

    // Password generator honors length & all character classes.
    let pw = PasswordVault::generate_password(
        PasswordPolicy::default(),
        b"rustic-entropy-seed-0123456789abcdef",
    );
    assert_eq!(pw.len(), 20);
    assert!(pw.chars().any(|c| c.is_ascii_uppercase()));
    assert!(pw.chars().any(|c| c.is_ascii_lowercase()));
    assert!(pw.chars().any(|c| c.is_ascii_digit()));
    assert!(pw.chars().any(|c| "!@#$%^&*-_=+?".contains(c)));
}

#[test]
fn autofill_fills_addresses_validates_luhn_and_blocks_http_cards() {
    let mut store = AutofillStore::new();
    let addr_id = store
        .add_address(AddressProfile {
            id: 0,
            full_name: "Ada Lovelace".to_owned(),
            organization: "Analytical Engine Co".to_owned(),
            street_address: "10 St James Sq".to_owned(),
            city: "London".to_owned(),
            region: "Greater London".to_owned(),
            postal_code: "SW1Y 4LE".to_owned(),
            country: "GB".to_owned(),
            email: "ada@example.org".to_owned(),
            phone: "+44 20 7946 0123".to_owned(),
        })
        .unwrap();

    let preview = store
        .preview_address_fill(
            addr_id,
            &[
                ("f_name", "shipping given-name"),
                ("l_name", "shipping family-name"),
                ("city", "address-level2"),
                ("mail", "email"),
            ],
        )
        .unwrap();
    assert_eq!(
        preview,
        vec![
            FillAssignment {
                field_id: "f_name".into(),
                value: "Ada".into()
            },
            FillAssignment {
                field_id: "l_name".into(),
                value: "Lovelace".into()
            },
            FillAssignment {
                field_id: "city".into(),
                value: "London".into()
            },
            FillAssignment {
                field_id: "mail".into(),
                value: "ada@example.org".into()
            },
        ]
    );

    // Luhn check rejects invalid numbers, accepts standard test Visa 4111...1111.
    assert!(!luhn_valid("4111111111111112"));
    assert!(
        store
            .add_card("Bad", "Ada", "4111 1111 1111 1112", 12, 2029)
            .is_err()
    );

    let card_id = store
        .add_card("Primary", "Ada Lovelace", "4111 1111 1111 1111", 5, 2029)
        .unwrap();
    assert_eq!(store.cards()[0].network, CardNetwork::Visa);
    assert_eq!(store.cards()[0].masked_number(), "•••• 1111");

    // Non-HTTPS card fill is strictly refused.
    assert!(
        store
            .preview_card_fill(card_id, "http://shop.example", &[("cc", "cc-number")])
            .is_err()
    );
    let card_fill = store
        .preview_card_fill(
            card_id,
            "https://shop.example",
            &[
                ("cc_name", "cc-name"),
                ("cc_num", "cc-number"),
                ("cc_exp", "cc-exp"),
            ],
        )
        .unwrap();
    assert_eq!(card_fill.len(), 3);
    assert_eq!(card_fill[2].value, "05/29");
}

#[test]
fn multi_profile_registry_isolates_directories_and_persists() {
    let mut reg = ProfileRegistry::new(100);
    assert_eq!(reg.list().len(), 1);
    assert!(reg.delete("default").is_err());

    let work = reg
        .create("Work & Ops", "#2563eb", "briefcase", 200)
        .unwrap();
    assert_ne!(
        reg.active().paths("/data").cookies,
        work.paths("/data").cookies
    );
    assert!(!work.directory.contains('/'));
    assert!(!work.directory.contains(".."));

    reg.switch_to(&work.id, 300).unwrap();
    assert_eq!(reg.active().id, work.id);
    reg.rename(&work.id, "Engineering").unwrap();
    assert_eq!(reg.active().name, "Engineering");

    let serialized = reg.to_text();
    let restored = ProfileRegistry::from_text(&serialized);
    assert_eq!(restored, reg);

    reg.delete(&work.id).unwrap();
    assert_eq!(reg.list().len(), 1);
    assert_eq!(reg.active().id, "default");
}

#[test]
fn spellchecker_detects_misspellings_suggests_fixes_and_supports_custom_words() {
    assert!(!html_spellcheck_enabled(Some("false"), true));
    assert!(html_spellcheck_enabled(Some("true"), false));
    assert!(html_spellcheck_enabled(None, true));

    let mut sc = SpellChecker::new();
    let text = "The browzer opened https://exmple.test and wrtoe helo world.";
    let issues = sc.check_text(text);
    let words: Vec<&str> = issues.iter().map(|m| m.word.as_str()).collect();
    assert_eq!(words, vec!["browzer", "wrtoe", "helo"]);
    assert!(issues[0].suggestions.contains(&"browser".to_owned()));
    assert!(issues[1].suggestions.contains(&"wrote".to_owned()));
    assert!(issues[2].suggestions.contains(&"hello".to_owned()));

    let fixed = SpellChecker::replace_misspelling(text, &issues[0], "browser").unwrap();
    assert!(fixed.starts_with("The browser opened "));

    // Adding a custom word clears it from misspellings.
    sc.add_word("RusticEngine");
    assert!(sc.is_correct("RusticEngine"));
    assert!(sc.check_text("RusticEngine runs smoothly.").is_empty());
}

#[test]
fn app_icon_assets_rasterize_and_encode_for_x11_windows_and_linux_desktop() {
    assert!(APP_ICON_SVG.contains("<svg") && APP_ICON_SVG.contains("viewBox=\"0 0 256 256\""));
    assert!(
        DESKTOP_ENTRY.contains("Icon=rustic")
            && DESKTOP_ENTRY.contains("Categories=Network;WebBrowser;")
    );
    assert!(STANDARD_ICON_SIZES.contains(&32) && STANDARD_ICON_SIZES.contains(&256));

    let icon32 = render_app_icon_rgba(32);
    assert_eq!(icon32.rgba.len(), 32 * 32 * 4);
    // Center pixel is opaque pivot dot; corner pixel (0,0) is transparent outside rounded badge.
    assert_eq!(icon32.rgba[3], 0);
    let center = (16 * 32 + 16) * 4;
    assert_eq!(icon32.rgba[center + 3], 255);

    let net_wm = encode_net_wm_icon(&icon32);
    assert_eq!(net_wm[0], 32);
    assert_eq!(net_wm[1], 32);
    assert_eq!(net_wm.len(), 2 + 32 * 32);

    let ico = encode_windows_ico(&[16, 32, 48]);
    assert_eq!(&ico[0..6], &[0, 0, 1, 0, 3, 0]);
    assert!(ico.len() > 6 + 3 * 16);
}
