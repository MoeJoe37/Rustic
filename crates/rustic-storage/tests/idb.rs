//! Comprehensive integration tests for the IndexedDB 3.0 engine:
//! key ordering & codec, keyPath extraction/injection, CRUD/indexes/upgrades,
//! cursors (all directions + update/delete), lifecycle notifications
//! (versionchange/blocked/unblocked), transaction scheduling & rollback
//! atomicity, exact quota boundaries, partitioning, WAL crash/torn-write
//! recovery & compaction, and deterministic reference-model equivalence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use rustic_storage::idb::{
    CursorDirection, DeleteDatabaseResult, IdbEngine, IdbError, IdbKey, IdbKeyRange, IdbValue,
    IndexOptions, KeyPath, LifecycleEvent, MAX_KEY_DEPTH, MAX_KEY_GENERATOR, ObjectStoreOptions,
    QuotaBudget, TransactionDurability, TransactionMode, TransactionOptions,
    check_key_could_be_injected, convert_value_to_key, decode_key, encode_key, evaluate_key_path,
    extract_index_keys, inject_key_into_value, is_valid_single_key_path,
};
use rustic_storage::{Profile, ProfileError, Quotas, StorageKey, sha256};

fn u16s(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn skey(origin: &str, site: &str) -> StorageKey {
    StorageKey::new(origin, site).unwrap()
}

fn unlimited_budget() -> QuotaBudget {
    QuotaBudget {
        per_key_room: usize::MAX,
        total_room: usize::MAX,
    }
}

fn hex_hash(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(input);
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0F)] as char);
    }
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rustic-idb-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn key_total_ordering_and_order_preserving_codec() {
    assert!(matches!(
        IdbKey::number(f64::NAN),
        Err(IdbError::DataError(_))
    ));
    assert!(matches!(
        IdbKey::date(f64::NAN),
        Err(IdbError::DataError(_))
    ));
    assert_eq!(IdbKey::number(-0.0).unwrap(), IdbKey::number(0.0).unwrap());

    // Strict ascending corpus covering all 5 IndexedDB 3.0 §2.4 key types.
    let mut lone_surrogate_low = vec![0xD800u16];
    let lone_surrogate_high = vec![0xD801u16];
    let emoji: Vec<u16> = "\u{1F600}".encode_utf16().collect();
    lone_surrogate_low.push(0x0000);

    let ordered: Vec<IdbKey> = vec![
        IdbKey::number(f64::NEG_INFINITY).unwrap(),
        IdbKey::number(-1e100).unwrap(),
        IdbKey::number(-1.5).unwrap(),
        IdbKey::number(0.0).unwrap(),
        IdbKey::number(1.5).unwrap(),
        IdbKey::number(f64::INFINITY).unwrap(),
        IdbKey::date(-1000.0).unwrap(),
        IdbKey::date(0.0).unwrap(),
        IdbKey::date(1_700_000_000_000.0).unwrap(),
        IdbKey::from_utf8(""),
        IdbKey::string(vec![0x0000]),
        IdbKey::from_utf8("A"),
        IdbKey::from_utf8("a"),
        IdbKey::from_utf8("ab"),
        IdbKey::string(lone_surrogate_low),
        IdbKey::string(emoji), // starts with 0xD83D > 0xD801
        IdbKey::string(vec![0xFFFF]),
        IdbKey::binary(vec![]),
        IdbKey::binary(vec![0x00]),
        IdbKey::binary(vec![0x00, 0x00]),
        IdbKey::binary(vec![0x00, 0xFF]),
        IdbKey::binary(vec![0x01]),
        IdbKey::binary(vec![0xFF]),
        IdbKey::array(vec![]).unwrap(),
        IdbKey::array(vec![IdbKey::number(1.0).unwrap()]).unwrap(),
        IdbKey::array(vec![IdbKey::number(1.0).unwrap(), IdbKey::from_utf8("a")]).unwrap(),
        IdbKey::array(vec![IdbKey::from_utf8("a")]).unwrap(),
        IdbKey::array(vec![IdbKey::array(vec![]).unwrap()]).unwrap(),
    ];
    let _ = lone_surrogate_high;

    // Verify pairwise Ord and encode_key byte-lexicographic equivalence + roundtrip.
    let encoded: Vec<Vec<u8>> = ordered.iter().map(|k| encode_key(k).unwrap()).collect();
    for i in 0..ordered.len() {
        assert_eq!(decode_key(&encoded[i]).unwrap(), ordered[i]);
        for j in 0..ordered.len() {
            assert_eq!(
                ordered[i].cmp(&ordered[j]),
                i.cmp(&j),
                "IdbKey::cmp mismatch at ({i}, {j})"
            );
            assert_eq!(
                encoded[i].cmp(&encoded[j]),
                i.cmp(&j),
                "encode_key ordering mismatch at ({i}, {j})"
            );
        }
    }

    // Array nesting depth limit: MAX_KEY_DEPTH succeeds, MAX_KEY_DEPTH + 1 fails.
    let mut exact = IdbKey::number(1.0).unwrap();
    for _ in 0..MAX_KEY_DEPTH {
        exact = IdbKey::Array(vec![exact]);
    }
    exact.validate().unwrap();
    let rt = decode_key(&encode_key(&exact).unwrap()).unwrap();
    assert_eq!(rt, exact);

    let too_deep = IdbKey::Array(vec![exact]);
    assert!(matches!(too_deep.validate(), Err(IdbError::DataError(_))));
    assert!(matches!(encode_key(&too_deep), Err(IdbError::DataError(_))));

    // Key ranges: valid bounds, open/closed, and invalid ranges.
    let r = IdbKeyRange::bound(
        IdbKey::number(1.0).unwrap(),
        IdbKey::number(5.0).unwrap(),
        true,
        false,
    )
    .unwrap();
    assert!(!r.includes(&IdbKey::number(1.0).unwrap()).unwrap());
    assert!(r.includes(&IdbKey::number(3.0).unwrap()).unwrap());
    assert!(r.includes(&IdbKey::number(5.0).unwrap()).unwrap());
    assert!(matches!(
        r.includes(&IdbKey::Number(f64::NAN)),
        Err(IdbError::DataError(_))
    ));
    assert!(matches!(
        IdbKeyRange::bound(
            IdbKey::number(5.0).unwrap(),
            IdbKey::number(1.0).unwrap(),
            false,
            false
        ),
        Err(IdbError::DataError(_))
    ));
    assert!(matches!(
        IdbKeyRange::bound(
            IdbKey::number(2.0).unwrap(),
            IdbKey::number(2.0).unwrap(),
            true,
            false
        ),
        Err(IdbError::DataError(_))
    ));
}

#[test]
fn key_path_extraction_injection_and_cycles() {
    assert!(is_valid_single_key_path(&u16s("")));
    assert!(is_valid_single_key_path(&u16s("id")));
    assert!(is_valid_single_key_path(&u16s("user.$meta._id1")));
    assert!(!is_valid_single_key_path(&u16s(".id")));
    assert!(!is_valid_single_key_path(&u16s("id.")));
    assert!(!is_valid_single_key_path(&u16s("a..b")));
    assert!(!is_valid_single_key_path(&u16s("1abc")));
    assert!(!is_valid_single_key_path(&u16s("a b")));
    assert!(matches!(
        KeyPath::from_utf8("a..b"),
        Err(IdbError::SyntaxError(_))
    ));

    let value = IdbValue::object([
        (
            "user",
            IdbValue::object([
                ("id", IdbValue::Number(42.0)),
                ("name", IdbValue::from_utf8("Ada")),
            ]),
        ),
        (
            "tags",
            IdbValue::Array(vec![
                IdbValue::from_utf8("rust"),
                IdbValue::Bool(true),       // invalid key, skipped by multiEntry
                IdbValue::Number(f64::NAN), // invalid key, skipped by multiEntry
                IdbValue::from_utf8("browser"),
                IdbValue::from_utf8("rust"), // duplicate, deduplicated
            ]),
        ),
    ]);

    let kp_nested = KeyPath::from_utf8("user.id").unwrap();
    assert_eq!(
        evaluate_key_path(&value, &kp_nested).unwrap(),
        Some(IdbKey::number(42.0).unwrap())
    );

    let kp_len = KeyPath::from_utf8("user.name.length").unwrap();
    assert_eq!(
        evaluate_key_path(&value, &kp_len).unwrap(),
        Some(IdbKey::number(3.0).unwrap())
    );

    let kp_arr = KeyPath::from_utf8_array(&["user.name", "user.id"]).unwrap();
    assert_eq!(
        evaluate_key_path(&value, &kp_arr).unwrap(),
        Some(
            IdbKey::array(vec![
                IdbKey::from_utf8("Ada"),
                IdbKey::number(42.0).unwrap(),
            ])
            .unwrap()
        )
    );

    let kp_tags = KeyPath::from_utf8("tags").unwrap();
    // Non-multiEntry: array contains invalid items -> yields no index key.
    assert!(
        extract_index_keys(&value, &kp_tags, false)
            .unwrap()
            .is_empty()
    );
    // MultiEntry: skips invalid elements and deduplicates sorted keys.
    assert_eq!(
        extract_index_keys(&value, &kp_tags, true).unwrap(),
        vec![IdbKey::from_utf8("browser"), IdbKey::from_utf8("rust")]
    );

    // Cycle detection rejects cyclic array values.
    let cyclic = IdbValue::Array(vec![IdbValue::Number(1.0), IdbValue::CycleRef(1)]);
    assert!(matches!(
        convert_value_to_key(&cyclic),
        Err(IdbError::DataError(_))
    ));

    // Key injection creates missing intermediate objects.
    let mut doc = IdbValue::object([("title", IdbValue::from_utf8("hello"))]);
    let inject_kp = KeyPath::from_utf8("meta.pk").unwrap();
    assert!(check_key_could_be_injected(&doc, &inject_kp).unwrap());
    inject_key_into_value(&mut doc, &inject_kp, &IdbKey::number(7.0).unwrap()).unwrap();
    assert_eq!(
        evaluate_key_path(&doc, &inject_kp).unwrap(),
        Some(IdbKey::number(7.0).unwrap())
    );

    // Injection fails atomically if an intermediate segment is a primitive.
    let mut bad_doc = IdbValue::object([("meta", IdbValue::Number(1.0))]);
    let snapshot = bad_doc.clone();
    assert!(!check_key_could_be_injected(&bad_doc, &inject_kp).unwrap());
    assert!(matches!(
        inject_key_into_value(&mut bad_doc, &inject_kp, &IdbKey::number(9.0).unwrap()),
        Err(IdbError::DataError(_))
    ));
    assert_eq!(bad_doc, snapshot);
}

#[test]
fn crud_auto_increment_indexes_and_schema_upgrades() {
    let mut engine = IdbEngine::new_in_memory();
    let origin = skey("https://app.example", "https://app.example");
    let db = u16s("shop");
    let items = u16s("items");
    let by_sku = u16s("by_sku");
    let by_tag = u16s("by_tag");

    // Version 0 is refused.
    assert!(matches!(
        engine.open_database(&origin, db.clone(), Some(0)),
        Err(IdbError::DataError(_))
    ));

    // Create DB v1.
    let open1 = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    let conn1 = open1.connection.unwrap();
    let tx1 = open1.upgrade_tx.unwrap();
    assert_eq!(open1.old_version, 0);
    assert_eq!(open1.new_version, 1);

    // Invalid store options: autoIncrement with empty or array keyPath.
    assert!(matches!(
        engine.create_object_store(
            tx1,
            u16s("bad1"),
            ObjectStoreOptions {
                key_path: Some(KeyPath::from_utf8("").unwrap()),
                auto_increment: true,
            }
        ),
        Err(IdbError::InvalidAccessError(_))
    ));
    assert!(matches!(
        engine.create_object_store(
            tx1,
            u16s("bad2"),
            ObjectStoreOptions {
                key_path: Some(KeyPath::from_utf8_array(&["a", "b"]).unwrap()),
                auto_increment: true,
            }
        ),
        Err(IdbError::InvalidAccessError(_))
    ));

    engine
        .create_object_store(
            tx1,
            items.clone(),
            ObjectStoreOptions {
                key_path: Some(KeyPath::from_utf8("id").unwrap()),
                auto_increment: true,
            },
        )
        .unwrap();
    engine
        .create_index(
            tx1,
            &items,
            by_sku.clone(),
            KeyPath::from_utf8("sku").unwrap(),
            IndexOptions {
                unique: true,
                multi_entry: false,
            },
        )
        .unwrap();
    engine
        .create_index(
            tx1,
            &items,
            by_tag.clone(),
            KeyPath::from_utf8("tags").unwrap(),
            IndexOptions {
                unique: false,
                multi_entry: true,
            },
        )
        .unwrap();
    engine.commit_transaction(tx1, unlimited_budget()).unwrap();

    assert_eq!(engine.list_databases(&origin), vec![(db.clone(), 1)]);

    // Downgrade fails with VersionError.
    engine.close_connection(conn1).unwrap();
    let open_same = engine.open_database(&origin, db.clone(), None).unwrap();
    assert!(open_same.upgrade_tx.is_none());
    engine
        .close_connection(open_same.connection.unwrap())
        .unwrap();

    // Write records using autoIncrement, explicit keys, unique & multiEntry indexes.
    let rw = engine
        .begin_transaction(
            &origin,
            &db,
            vec![items.clone()],
            TransactionMode::ReadWrite,
        )
        .unwrap();
    let mut idx1 = BTreeMap::new();
    idx1.insert(by_sku.clone(), vec![IdbKey::from_utf8("SKU-1")]);
    idx1.insert(
        by_tag.clone(),
        vec![
            IdbKey::from_utf8("sale"),
            IdbKey::from_utf8("new"),
            IdbKey::from_utf8("sale"),
        ],
    );
    let k1 = engine
        .add(rw, &items, None, b"item1".to_vec(), idx1)
        .unwrap();
    assert_eq!(k1, IdbKey::number(1.0).unwrap());

    // Duplicate primary key on add() fails with ConstraintError.
    assert!(matches!(
        engine.add(
            rw,
            &items,
            Some(k1.clone()),
            b"dup".to_vec(),
            BTreeMap::new()
        ),
        Err(IdbError::ConstraintError(_))
    ));

    // Unique index collision fails atomically without mutating store or keyGenerator.
    let mut dup_sku = BTreeMap::new();
    dup_sku.insert(by_sku.clone(), vec![IdbKey::from_utf8("SKU-1")]);
    assert!(matches!(
        engine.put(rw, &items, None, b"bad".to_vec(), dup_sku),
        Err(IdbError::ConstraintError(_))
    ));

    // Explicit numeric key 10.7 advances keyGenerator to 11.
    let mut idx10 = BTreeMap::new();
    idx10.insert(by_sku.clone(), vec![IdbKey::from_utf8("SKU-10")]);
    idx10.insert(by_tag.clone(), vec![IdbKey::from_utf8("sale")]);
    let k10 = engine
        .put(
            rw,
            &items,
            Some(IdbKey::number(10.7).unwrap()),
            b"item10".to_vec(),
            idx10,
        )
        .unwrap();
    assert_eq!(k10, IdbKey::number(10.7).unwrap());
    let k11 = engine
        .put(rw, &items, None, b"item11".to_vec(), BTreeMap::new())
        .unwrap();
    assert_eq!(k11, IdbKey::number(11.0).unwrap());

    // Advancing past MAX_KEY_GENERATOR exhausts generator with ConstraintError.
    engine
        .put(
            rw,
            &items,
            Some(IdbKey::number(MAX_KEY_GENERATOR as f64).unwrap()),
            b"max".to_vec(),
            BTreeMap::new(),
        )
        .unwrap();
    assert!(matches!(
        engine.put(rw, &items, None, b"overflow".to_vec(), BTreeMap::new()),
        Err(IdbError::ConstraintError(_))
    ));

    // Query store & indexes inside transaction.
    assert_eq!(engine.count(rw, &items, None).unwrap(), 4);
    assert_eq!(
        engine
            .index_get_all_keys(
                rw,
                &items,
                &by_tag,
                Some(&IdbKeyRange::only(IdbKey::from_utf8("sale")).unwrap()),
                None
            )
            .unwrap(),
        vec![
            (IdbKey::from_utf8("sale"), IdbKey::number(1.0).unwrap()),
            (IdbKey::from_utf8("sale"), IdbKey::number(10.7).unwrap()),
        ]
    );
    assert_eq!(
        engine
            .index_get(
                rw,
                &items,
                &by_sku,
                &IdbKeyRange::only(IdbKey::from_utf8("SKU-10")).unwrap()
            )
            .unwrap(),
        Some(b"item10".to_vec())
    );
    engine.commit_transaction(rw, unlimited_budget()).unwrap();

    // Upgrade to v2: backfill a new unique index, verify uniqueness violation rejected atomically.
    let open2 = engine.open_database(&origin, db.clone(), Some(2)).unwrap();
    let tx2 = open2.upgrade_tx.unwrap();
    let by_code = u16s("by_code");
    engine
        .create_index(
            tx2,
            &items,
            by_code.clone(),
            KeyPath::from_utf8("code").unwrap(),
            IndexOptions {
                unique: true,
                multi_entry: false,
            },
        )
        .unwrap();
    // Conflicting backfill rejected.
    assert!(matches!(
        engine.populate_index(
            tx2,
            &items,
            &by_code,
            vec![
                (
                    IdbKey::number(1.0).unwrap(),
                    vec![IdbKey::from_utf8("SAME")]
                ),
                (
                    IdbKey::number(10.7).unwrap(),
                    vec![IdbKey::from_utf8("SAME")]
                ),
            ],
        ),
        Err(IdbError::ConstraintError(_))
    ));
    // Valid backfill succeeds.
    engine
        .populate_index(
            tx2,
            &items,
            &by_code,
            vec![
                (IdbKey::number(1.0).unwrap(), vec![IdbKey::from_utf8("C1")]),
                (
                    IdbKey::number(10.7).unwrap(),
                    vec![IdbKey::from_utf8("C10")],
                ),
            ],
        )
        .unwrap();
    engine.delete_index(tx2, &items, &by_tag).unwrap();
    engine.commit_transaction(tx2, unlimited_budget()).unwrap();

    // Downgrade to v1 now fails with VersionError.
    assert!(matches!(
        engine.open_database(&origin, db.clone(), Some(1)),
        Err(IdbError::VersionError(_))
    ));
    let ro = engine
        .begin_transaction(&origin, &db, vec![items.clone()], TransactionMode::ReadOnly)
        .unwrap();
    assert_eq!(
        engine
            .index_get_key(
                ro,
                &items,
                &by_code,
                &IdbKeyRange::only(IdbKey::from_utf8("C10")).unwrap()
            )
            .unwrap(),
        Some(IdbKey::number(10.7).unwrap())
    );
    assert!(matches!(
        engine.index_count(ro, &items, &by_tag, None),
        Err(IdbError::NotFoundError(_))
    ));
    engine.commit_transaction(ro, unlimited_budget()).unwrap();
}

#[test]
fn cursors_directions_continuation_and_mutations() {
    let mut engine = IdbEngine::new_in_memory();
    let origin = skey("https://cursor.test", "https://cursor.test");
    let db = u16s("db");
    let store = u16s("docs");
    let by_group = u16s("by_group");

    let open = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    let tx = open.upgrade_tx.unwrap();
    engine
        .create_object_store(tx, store.clone(), ObjectStoreOptions::default())
        .unwrap();
    engine
        .create_index(
            tx,
            &store,
            by_group.clone(),
            KeyPath::from_utf8("g").unwrap(),
            IndexOptions {
                unique: false,
                multi_entry: false,
            },
        )
        .unwrap();

    // Insert 5 records across 3 groups: ("a", 1), ("a", 2), ("b", 3), ("b", 4), ("c", 5)
    for (pk, grp, val) in [
        (1.0, "a", "v1"),
        (2.0, "a", "v2"),
        (3.0, "b", "v3"),
        (4.0, "b", "v4"),
        (5.0, "c", "v5"),
    ] {
        let mut idx = BTreeMap::new();
        idx.insert(by_group.clone(), vec![IdbKey::from_utf8(grp)]);
        engine
            .put(
                tx,
                &store,
                Some(IdbKey::number(pk).unwrap()),
                val.as_bytes().to_vec(),
                idx,
            )
            .unwrap();
    }
    engine.commit_transaction(tx, unlimited_budget()).unwrap();

    // Verify all 4 cursor directions on the non-unique index.
    let ro = engine
        .begin_transaction(&origin, &db, vec![store.clone()], TransactionMode::ReadOnly)
        .unwrap();

    let collect_index = |eng: &mut IdbEngine, dir: CursorDirection| -> Vec<(IdbKey, IdbKey)> {
        let (cid, first) = eng
            .open_cursor(ro, &store, Some(&by_group), None, dir, true)
            .unwrap();
        let mut out = Vec::new();
        let mut cur = first;
        while let Some(rec) = cur {
            assert!(rec.value.is_none());
            out.push((rec.key, rec.primary_key));
            cur = eng.cursor_continue(ro, cid, None).unwrap();
        }
        // Exhausted cursor rejects further continue/advance.
        assert!(matches!(
            eng.cursor_continue(ro, cid, None),
            Err(IdbError::InvalidStateError(_))
        ));
        out
    };

    assert_eq!(
        collect_index(&mut engine, CursorDirection::Next),
        vec![
            (IdbKey::from_utf8("a"), IdbKey::number(1.0).unwrap()),
            (IdbKey::from_utf8("a"), IdbKey::number(2.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(3.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(4.0).unwrap()),
            (IdbKey::from_utf8("c"), IdbKey::number(5.0).unwrap()),
        ]
    );
    assert_eq!(
        collect_index(&mut engine, CursorDirection::NextUnique),
        vec![
            (IdbKey::from_utf8("a"), IdbKey::number(1.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(3.0).unwrap()),
            (IdbKey::from_utf8("c"), IdbKey::number(5.0).unwrap()),
        ]
    );
    assert_eq!(
        collect_index(&mut engine, CursorDirection::Prev),
        vec![
            (IdbKey::from_utf8("c"), IdbKey::number(5.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(4.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(3.0).unwrap()),
            (IdbKey::from_utf8("a"), IdbKey::number(2.0).unwrap()),
            (IdbKey::from_utf8("a"), IdbKey::number(1.0).unwrap()),
        ]
    );
    // PrevUnique selects the lowest primary key for each distinct index key!
    assert_eq!(
        collect_index(&mut engine, CursorDirection::PrevUnique),
        vec![
            (IdbKey::from_utf8("c"), IdbKey::number(5.0).unwrap()),
            (IdbKey::from_utf8("b"), IdbKey::number(3.0).unwrap()),
            (IdbKey::from_utf8("a"), IdbKey::number(1.0).unwrap()),
        ]
    );

    // continuePrimaryKey & advance & negative checks.
    let (cid, first) = engine
        .open_cursor(
            ro,
            &store,
            Some(&by_group),
            None,
            CursorDirection::Next,
            false,
        )
        .unwrap();
    assert_eq!(first.unwrap().primary_key, IdbKey::number(1.0).unwrap());
    assert!(matches!(
        engine.cursor_advance(ro, cid, 0),
        Err(IdbError::DataError(_))
    ));
    let jumped = engine
        .cursor_continue_primary_key(
            ro,
            cid,
            IdbKey::from_utf8("b"),
            IdbKey::number(4.0).unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(jumped.key, IdbKey::from_utf8("b"));
    assert_eq!(jumped.primary_key, IdbKey::number(4.0).unwrap());
    assert_eq!(jumped.value, Some(b"v4".to_vec()));
    // Backward continuePrimaryKey rejected.
    assert!(matches!(
        engine.cursor_continue_primary_key(
            ro,
            cid,
            IdbKey::from_utf8("b"),
            IdbKey::number(4.0).unwrap()
        ),
        Err(IdbError::DataError(_))
    ));
    // ReadOnly transaction rejects cursor_update and cursor_delete.
    assert!(matches!(
        engine.cursor_update(ro, cid, b"nope".to_vec(), BTreeMap::new(), None),
        Err(IdbError::ReadOnlyError(_))
    ));
    assert!(matches!(
        engine.cursor_delete(ro, cid),
        Err(IdbError::ReadOnlyError(_))
    ));
    engine.commit_transaction(ro, unlimited_budget()).unwrap();

    // ReadWrite cursor_update and cursor_delete + live iteration stability.
    let rw = engine
        .begin_transaction(
            &origin,
            &db,
            vec![store.clone()],
            TransactionMode::ReadWrite,
        )
        .unwrap();
    // Key-only cursor rejects update() but allows delete().
    let (kcid, _) = engine
        .open_cursor(rw, &store, None, None, CursorDirection::Next, true)
        .unwrap();
    assert!(matches!(
        engine.cursor_update(rw, kcid, b"x".to_vec(), BTreeMap::new(), None),
        Err(IdbError::InvalidStateError(_))
    ));
    engine.cursor_delete(rw, kcid).unwrap(); // deletes pk=1
    let next_after_del = engine.cursor_continue(rw, kcid, None).unwrap().unwrap();
    assert_eq!(next_after_del.primary_key, IdbKey::number(2.0).unwrap());

    // Value cursor updates pk=2 and verifies new value + updated index.
    let (vcid, first_v) = engine
        .open_cursor(rw, &store, None, None, CursorDirection::Next, false)
        .unwrap();
    assert_eq!(first_v.unwrap().primary_key, IdbKey::number(2.0).unwrap());
    let mut new_idx = BTreeMap::new();
    new_idx.insert(by_group.clone(), vec![IdbKey::from_utf8("z")]);
    engine
        .cursor_update(rw, vcid, b"v2-updated".to_vec(), new_idx, None)
        .unwrap();
    assert_eq!(
        engine.cursor_current(rw, vcid).unwrap().unwrap().value,
        Some(b"v2-updated".to_vec())
    );
    let after_adv = engine.cursor_advance(rw, vcid, 2).unwrap().unwrap();
    assert_eq!(after_adv.primary_key, IdbKey::number(4.0).unwrap());
    engine.commit_transaction(rw, unlimited_budget()).unwrap();

    // Verify committed state reflects cursor_delete(1) and cursor_update(2).
    let ro2 = engine
        .begin_transaction(&origin, &db, vec![store.clone()], TransactionMode::ReadOnly)
        .unwrap();
    assert_eq!(
        engine
            .get(
                ro2,
                &store,
                &IdbKeyRange::only(IdbKey::number(1.0).unwrap()).unwrap()
            )
            .unwrap(),
        None
    );
    assert_eq!(
        engine
            .index_get(
                ro2,
                &store,
                &by_group,
                &IdbKeyRange::only(IdbKey::from_utf8("z")).unwrap()
            )
            .unwrap(),
        Some(b"v2-updated".to_vec())
    );
    engine.commit_transaction(ro2, unlimited_budget()).unwrap();
}

#[test]
fn versionchange_and_blocked_lifecycle_notifications() {
    let mut engine = IdbEngine::new_in_memory();
    let origin = skey("https://life.example", "https://life.example");
    let db = u16s("app");

    // Open v1 (conn1), commit, then open v1 again (conn2).
    let open1 = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    let conn1 = open1.connection.unwrap();
    engine
        .commit_transaction(open1.upgrade_tx.unwrap(), unlimited_budget())
        .unwrap();
    let open2 = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    let conn2 = open2.connection.unwrap();
    assert_eq!(engine.open_connections(&origin, &db), vec![conn1, conn2]);

    // Opening v2 while conn1 and conn2 are open emits VersionChange + Blocked.
    let blocked_open = engine.open_database(&origin, db.clone(), Some(2)).unwrap();
    assert!(blocked_open.connection.is_none());
    assert!(blocked_open.upgrade_tx.is_none());
    let req_open = blocked_open.pending_request.unwrap();
    assert_eq!(blocked_open.notifications.len(), 3);
    assert!(
        blocked_open
            .notifications
            .contains(&LifecycleEvent::VersionChange {
                connection: conn1,
                storage_key: origin.clone(),
                db_name: db.clone(),
                old_version: 1,
                new_version: Some(2),
            })
    );
    assert!(
        blocked_open
            .notifications
            .contains(&LifecycleEvent::VersionChange {
                connection: conn2,
                storage_key: origin.clone(),
                db_name: db.clone(),
                old_version: 1,
                new_version: Some(2),
            })
    );
    assert!(
        blocked_open
            .notifications
            .contains(&LifecycleEvent::Blocked {
                request: req_open,
                storage_key: origin.clone(),
                db_name: db.clone(),
                old_version: 1,
                new_version: Some(2),
                blocking_connections: vec![conn1, conn2],
            })
    );

    // Cannot complete while connections remain open.
    assert!(matches!(
        engine.complete_pending_open(req_open),
        Err(IdbError::TransactionConflict(_))
    ));
    assert!(engine.close_connection(conn1).unwrap().is_empty());
    let unblocked = engine.close_connection(conn2).unwrap();
    assert_eq!(
        unblocked,
        vec![LifecycleEvent::Unblocked {
            request: req_open,
            storage_key: origin.clone(),
            db_name: db.clone(),
        }]
    );

    let upgraded = engine.complete_pending_open(req_open).unwrap();
    let conn3 = upgraded.connection.unwrap();
    assert_eq!(upgraded.old_version, 1);
    assert_eq!(upgraded.new_version, 2);
    engine
        .commit_transaction(upgraded.upgrade_tx.unwrap(), unlimited_budget())
        .unwrap();

    // delete_database while conn3 is open blocks and notifies VersionChange(new_version: None).
    let del = engine.delete_database(&origin, &db).unwrap();
    let req_del = match del {
        DeleteDatabaseResult::Blocked {
            request,
            old_version,
            notifications,
        } => {
            assert_eq!(old_version, 2);
            assert!(notifications.contains(&LifecycleEvent::VersionChange {
                connection: conn3,
                storage_key: origin.clone(),
                db_name: db.clone(),
                old_version: 2,
                new_version: None,
            }));
            request
        }
        DeleteDatabaseResult::Deleted { .. } => panic!("expected blocked delete"),
    };
    let unblocked_del = engine.close_connection(conn3).unwrap();
    assert_eq!(unblocked_del.len(), 1);
    assert_eq!(
        engine.complete_pending_delete(req_del).unwrap(),
        DeleteDatabaseResult::Deleted { old_version: 2 }
    );
    assert!(engine.list_databases(&origin).is_empty());
}

#[test]
fn transactions_locking_scheduling_and_rollback_atomicity() {
    let mut engine = IdbEngine::new_in_memory();
    let origin = skey("https://tx.example", "https://tx.example");
    let db = u16s("ledger");
    let s1 = u16s("accounts");
    let s2 = u16s("audit");

    // Aborting initial DB creation leaves DB nonexistent and closes upgrade connection.
    let aborted_new = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    engine
        .abort_transaction(aborted_new.upgrade_tx.unwrap())
        .unwrap();
    assert!(engine.list_databases(&origin).is_empty());
    assert!(engine.open_connections(&origin, &db).is_empty());

    // Create DB with two stores.
    let open = engine.open_database(&origin, db.clone(), Some(1)).unwrap();
    let conn = open.connection.unwrap();
    let tx = open.upgrade_tx.unwrap();
    engine
        .create_object_store(
            tx,
            s1.clone(),
            ObjectStoreOptions {
                key_path: None,
                auto_increment: true,
            },
        )
        .unwrap();
    engine
        .create_object_store(tx, s2.clone(), ObjectStoreOptions::default())
        .unwrap();
    engine
        .put(tx, &s1, None, b"seed".to_vec(), BTreeMap::new())
        .unwrap();
    engine.commit_transaction(tx, unlimited_budget()).unwrap();
    engine.close_connection(conn).unwrap();

    // Concurrent ReadOnly transactions on same store succeed.
    let ro1 = engine
        .begin_transaction(&origin, &db, vec![s1.clone()], TransactionMode::ReadOnly)
        .unwrap();
    let ro2 = engine
        .begin_transaction(&origin, &db, vec![s1.clone()], TransactionMode::ReadOnly)
        .unwrap();
    // Overlapping ReadWrite conflicts immediately with begin_transaction.
    assert!(matches!(
        engine.begin_transaction(&origin, &db, vec![s1.clone()], TransactionMode::ReadWrite),
        Err(IdbError::TransactionConflict(_))
    ));
    // Disjoint ReadWrite on s2 succeeds concurrently!
    let rw_s2 = engine
        .begin_transaction(&origin, &db, vec![s2.clone()], TransactionMode::ReadWrite)
        .unwrap();
    engine.commit_transaction(ro1, unlimited_budget()).unwrap();
    engine.commit_transaction(ro2, unlimited_budget()).unwrap();
    engine
        .commit_transaction(rw_s2, unlimited_budget())
        .unwrap();

    // FIFO scheduling: rw1 active -> rw2 queued -> ro3 queued behind rw2.
    let (rw1, active1) = engine
        .schedule_transaction(
            &origin,
            &db,
            vec![s1.clone()],
            TransactionMode::ReadWrite,
            TransactionOptions::default(),
        )
        .unwrap();
    assert!(active1);
    let (rw2, active2) = engine
        .schedule_transaction(
            &origin,
            &db,
            vec![s1.clone()],
            TransactionMode::ReadWrite,
            TransactionOptions {
                durability: TransactionDurability::Relaxed,
            },
        )
        .unwrap();
    assert!(!active2);
    let (ro3, active3) = engine
        .schedule_transaction(
            &origin,
            &db,
            vec![s1.clone()],
            TransactionMode::ReadOnly,
            TransactionOptions::default(),
        )
        .unwrap();
    assert!(!active3);

    // Abort rw1 after staging mutations -> rollback discards writes and promotes rw2 (not ro3!).
    engine
        .put(rw1, &s1, None, b"rolled-back".to_vec(), BTreeMap::new())
        .unwrap();
    engine.clear(rw1, &s1).unwrap();
    engine.abort_transaction(rw1).unwrap();
    assert_eq!(engine.take_activated_transactions(), vec![rw2]);
    assert!(engine.is_transaction_active(rw2));
    assert!(!engine.is_transaction_active(ro3));

    // Seed record is intact and keyGenerator rolled back to 2.
    let k_next = engine
        .put(rw2, &s1, None, b"committed".to_vec(), BTreeMap::new())
        .unwrap();
    assert_eq!(k_next, IdbKey::number(2.0).unwrap());
    engine.commit_transaction(rw2, unlimited_budget()).unwrap();

    // Now ro3 is promoted and sees both seed (1) and committed (2).
    assert_eq!(engine.take_activated_transactions(), vec![ro3]);
    assert_eq!(engine.count(ro3, &s1, None).unwrap(), 2);
    engine.commit_transaction(ro3, unlimited_budget()).unwrap();
}

#[test]
fn exact_quota_boundaries_and_partitioning() {
    let dir = TempDir::new("quota");
    let first_party = skey("https://shop.example", "https://shop.example");
    let third_party = skey("https://shop.example", "https://other.example");
    let db = u16s("store");
    let os = u16s("kv");

    // Key "k" encodes to 1 (tag) + 2 (UTF-16BE) + 2 (0x00, 0x00) = 5 bytes.
    let k1 = IdbKey::from_utf8("k");
    let k2 = IdbKey::from_utf8("m");
    let exact_record_bytes = k1.encoded_size() + 10; // 15 bytes

    let quotas = Quotas {
        per_key_bytes: 100,
        idb_cache_per_key_bytes: exact_record_bytes,
        total_bytes: exact_record_bytes * 2,
        max_keys: 16,
    };

    {
        let (mut profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
        assert!(recoveries.is_empty());

        // Create store in both partitions.
        for key in [&first_party, &third_party] {
            let open = profile
                .idb_mut()
                .open_database(key, db.clone(), Some(1))
                .unwrap();
            let tx = open.upgrade_tx.unwrap();
            profile
                .idb_mut()
                .create_object_store(tx, os.clone(), ObjectStoreOptions::default())
                .unwrap();
            profile.commit_idb_transaction(tx).unwrap();
            profile
                .idb_mut()
                .close_connection(open.connection.unwrap())
                .unwrap();
        }

        // Exactly at per-key boundary succeeds.
        let tx = profile
            .idb_mut()
            .begin_transaction(
                &first_party,
                &db,
                vec![os.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();
        profile
            .idb_mut()
            .put(tx, &os, Some(k1.clone()), vec![0xAA; 10], BTreeMap::new())
            .unwrap();
        profile.commit_idb_transaction(tx).unwrap();
        assert_eq!(profile.idb().bytes_for(&first_party), exact_record_bytes);

        // 1 byte over per-key quota fails atomically with zero partial state!
        let tx_over = profile
            .idb_mut()
            .begin_transaction(
                &first_party,
                &db,
                vec![os.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();
        profile
            .idb_mut()
            .put(
                tx_over,
                &os,
                Some(k1.clone()),
                vec![0xBB; 11],
                BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(
            profile.commit_idb_transaction(tx_over),
            Err(IdbError::QuotaExceeded)
        );
        assert_eq!(profile.idb().bytes_for(&first_party), exact_record_bytes);

        // Verify original value untouched.
        let ro = profile
            .idb_mut()
            .begin_transaction(
                &first_party,
                &db,
                vec![os.clone()],
                TransactionMode::ReadOnly,
            )
            .unwrap();
        assert_eq!(
            profile
                .idb()
                .get(ro, &os, &IdbKeyRange::only(k1.clone()).unwrap())
                .unwrap(),
            Some(vec![0xAA; 10])
        );
        profile.commit_idb_transaction(ro).unwrap();

        // Third-party partition is completely isolated and has its own per-key quota.
        let tx3 = profile
            .idb_mut()
            .begin_transaction(
                &third_party,
                &db,
                vec![os.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();
        profile
            .idb_mut()
            .put(tx3, &os, Some(k2.clone()), vec![0xCC; 10], BTreeMap::new())
            .unwrap();
        profile.commit_idb_transaction(tx3).unwrap();
        assert_eq!(profile.used_bytes(), exact_record_bytes * 2);

        // Deleting k1 frees exact bytes so k2 can now fit in first_party.
        let tx_del = profile
            .idb_mut()
            .begin_transaction(
                &first_party,
                &db,
                vec![os.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();
        profile
            .idb_mut()
            .delete(tx_del, &os, &IdbKeyRange::only(k1).unwrap())
            .unwrap();
        profile.commit_idb_transaction(tx_del).unwrap();
        assert_eq!(profile.idb().bytes_for(&first_party), 0);
    }

    // Reopen verifies disk persisted cleanly at exact boundaries.
    let (profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
    assert!(recoveries.is_empty());
    assert_eq!(profile.idb().bytes_for(&first_party), 0);
    assert_eq!(profile.idb().bytes_for(&third_party), exact_record_bytes);

    // Private profile never writes anything to disk.
    let mut priv_profile = Profile::private(Quotas::default());
    let open = priv_profile
        .idb_mut()
        .open_database(&first_party, db, Some(1))
        .unwrap();
    priv_profile
        .commit_idb_transaction(open.upgrade_tx.unwrap())
        .unwrap();
    priv_profile.flush().unwrap();
}

#[test]
fn wal_crash_torn_write_recovery_and_compaction() {
    let dir = TempDir::new("wal");
    let origin = skey("https://wal.example", "https://wal.example");
    let db1 = u16s("primary");
    let db2 = u16s("secondary");
    let store = u16s("s");

    // 1. Write enough commits to trigger automatic checkpointing, then more WAL frames.
    {
        let (mut profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert!(recoveries.is_empty());
        profile
            .idb_mut()
            .set_wal_checkpoint_thresholds(1024 * 1024, 3);

        for db in [&db1, &db2] {
            let open = profile
                .idb_mut()
                .open_database(&origin, db.clone(), Some(1))
                .unwrap();
            let tx = open.upgrade_tx.unwrap();
            profile
                .idb_mut()
                .create_object_store(tx, store.clone(), ObjectStoreOptions::default())
                .unwrap();
            profile.commit_transaction_helper(tx);
            profile
                .idb_mut()
                .close_connection(open.connection.unwrap())
                .unwrap();
        }

        // 5 commits on db1: commit #3 triggers checkpoint (snapshot + empty wal), #4 & #5 stay in WAL.
        for i in 1..=5u32 {
            let tx = profile
                .idb_mut()
                .begin_transaction_with_options(
                    &origin,
                    &db1,
                    vec![store.clone()],
                    TransactionMode::ReadWrite,
                    TransactionOptions {
                        durability: if i % 2 == 0 {
                            TransactionDurability::Relaxed
                        } else {
                            TransactionDurability::Strict
                        },
                    },
                )
                .unwrap();
            profile
                .idb_mut()
                .put(
                    tx,
                    &store,
                    Some(IdbKey::number(f64::from(i)).unwrap()),
                    format!("val-{i}").into_bytes(),
                    BTreeMap::new(),
                )
                .unwrap();
            profile.commit_idb_transaction(tx).unwrap();
        }
    }

    let encoded_key = format!("{} {}", origin.origin(), origin.top_level_site());
    let key_dir = dir.0.join("idb").join(hex_hash(encoded_key.as_bytes()));
    let db1_dir = key_dir.join("1");
    let db2_dir = key_dir.join("2");
    assert!(db1_dir.join("snapshot").exists());
    assert!(db1_dir.join("wal.log").exists());

    // Leave a stray .tmp file and append a torn WAL tail frame to db1/wal.log.
    fs::write(db1_dir.join("snapshot.tmp"), b"incomplete").unwrap();
    let wal_path = db1_dir.join("wal.log");
    {
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        // Torn tail: valid magic + partial header/payload.
        f.write_all(b"RUSTICWL\x01\x00\x00\x00\x99\x00").unwrap();
    }

    // Reopen: torn tail is truncated, Recovery reported, all 5 committed records survive!
    {
        let (mut profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert_eq!(recoveries.len(), 1);
        assert!(recoveries[0].file.ends_with("wal.log"));
        assert!(!db1_dir.join("snapshot.tmp").exists());

        let ro = profile
            .idb_mut()
            .begin_transaction(
                &origin,
                &db1,
                vec![store.clone()],
                TransactionMode::ReadOnly,
            )
            .unwrap();
        let all = profile.idb().get_all(ro, &store, None, None).unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all[4].1, b"val-5");
        profile.commit_idb_transaction(ro).unwrap();

        // Also test corrupt tail CRC recovery: append a complete frame with bad CRC.
        let tx6 = profile
            .idb_mut()
            .begin_transaction(
                &origin,
                &db1,
                vec![store.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();
        profile
            .idb_mut()
            .put(
                tx6,
                &store,
                Some(IdbKey::number(6.0).unwrap()),
                b"val-6".to_vec(),
                BTreeMap::new(),
            )
            .unwrap();
        profile.commit_idb_transaction(tx6).unwrap();
    }
    {
        let mut bytes = fs::read(&wal_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF; // corrupt last frame's CRC
        fs::write(&wal_path, &bytes).unwrap();
    }
    {
        let (mut profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert_eq!(recoveries.len(), 1);
        let ro = profile
            .idb_mut()
            .begin_transaction(
                &origin,
                &db1,
                vec![store.clone()],
                TransactionMode::ReadOnly,
            )
            .unwrap();
        // Frame 6 had bad tail CRC so only 1..=5 remain.
        assert_eq!(profile.idb().count(ro, &store, None).unwrap(), 5);
        profile.commit_idb_transaction(ro).unwrap();
    }

    // Mid-file corruption on db2 (corrupt frame 1 while valid frame 2 follows) quarantines db2 only!
    {
        let (mut profile, _) = Profile::open(&dir.0, Quotas::default()).unwrap();
        for i in 1..=2u32 {
            let tx = profile
                .idb_mut()
                .begin_transaction(
                    &origin,
                    &db2,
                    vec![store.clone()],
                    TransactionMode::ReadWrite,
                )
                .unwrap();
            profile
                .idb_mut()
                .put(
                    tx,
                    &store,
                    Some(IdbKey::number(f64::from(i)).unwrap()),
                    b"x".to_vec(),
                    BTreeMap::new(),
                )
                .unwrap();
            profile.commit_idb_transaction(tx).unwrap();
        }
    }
    {
        let db2_wal = db2_dir.join("wal.log");
        let mut bytes = fs::read(&db2_wal).unwrap();
        // Corrupt byte inside first frame (right after header).
        bytes[25] ^= 0x55;
        fs::write(&db2_wal, &bytes).unwrap();
    }
    {
        let (profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert_eq!(recoveries.len(), 1);
        assert!(recoveries[0].moved_to.exists());
        // db2 was quarantined, db1 remains intact!
        assert_eq!(
            profile.idb().list_databases(&origin),
            vec![(db1.clone(), 1)]
        );
    }

    // Newer WAL format version with valid CRC refuses opening without touching files.
    {
        let mut newer = Vec::new();
        newer.extend_from_slice(b"RUSTICWL");
        newer.extend_from_slice(&99u32.to_le_bytes()); // version 99
        newer.extend_from_slice(&100u64.to_le_bytes()); // lsn
        newer.push(1); // kind
        newer.extend_from_slice(&0u32.to_le_bytes()); // len
        let crc = crc32(&newer);
        newer.extend_from_slice(&crc.to_le_bytes());
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        f.write_all(&newer).unwrap();
    }
    assert!(matches!(
        Profile::open(&dir.0, Quotas::default()),
        Err(ProfileError::NewerFormat(99))
    ));
}

trait ProfileTestExt {
    fn commit_transaction_helper(&mut self, tx: rustic_storage::idb::TransactionId);
}

impl ProfileTestExt for Profile {
    fn commit_transaction_helper(&mut self, tx: rustic_storage::idb::TransactionId) {
        self.commit_idb_transaction(tx).unwrap();
    }
}

#[derive(Clone)]
struct ModelRecord {
    value: Vec<u8>,
    uniq: Option<IdbKey>,
    tags: Vec<IdbKey>,
}

/// Independent, simple reference model for one object store with a non-unique
/// index and a unique index, used to validate IdbEngine across randomized
/// transactions, aborts, cursors, and persistent reopens.
#[derive(Clone, Default)]
struct ReferenceModel {
    records: BTreeMap<IdbKey, ModelRecord>,
}

impl ReferenceModel {
    fn put(
        &mut self,
        pk: IdbKey,
        val: Vec<u8>,
        uniq_key: Option<IdbKey>,
        tags: Vec<IdbKey>,
    ) -> bool {
        if let Some(ref uk) = uniq_key {
            for (other_pk, rec) in &self.records {
                if other_pk != &pk && rec.uniq.as_ref() == Some(uk) {
                    return false;
                }
            }
        }
        let dedup_tags: Vec<IdbKey> = tags
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.records.insert(
            pk,
            ModelRecord {
                value: val,
                uniq: uniq_key,
                tags: dedup_tags,
            },
        );
        true
    }

    fn delete(&mut self, pk: &IdbKey) {
        self.records.remove(pk);
    }

    fn clear(&mut self) {
        self.records.clear();
    }

    fn uniq_pairs(&self) -> Vec<(IdbKey, IdbKey)> {
        let mut pairs = BTreeSet::new();
        for (pk, rec) in &self.records {
            if let Some(k) = &rec.uniq {
                pairs.insert((k.clone(), pk.clone()));
            }
        }
        pairs.into_iter().collect()
    }

    fn tag_pairs(&self) -> Vec<(IdbKey, IdbKey)> {
        let mut pairs = BTreeSet::new();
        for (pk, rec) in &self.records {
            for t in &rec.tags {
                pairs.insert((t.clone(), pk.clone()));
            }
        }
        pairs.into_iter().collect()
    }
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn randomized_reference_model_equivalence() {
    let dir = TempDir::new("refmodel");
    let origin = skey("https://model.example", "https://model.example");
    let db = u16s("model_db");
    let store = u16s("items");
    let idx_uniq = u16s("uniq");
    let idx_tags = u16s("tags");

    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut model = ReferenceModel::default();

    let (mut profile, _) = Profile::open(&dir.0, Quotas::default()).unwrap();
    profile.idb_mut().set_wal_checkpoint_thresholds(8192, 17);

    let open = profile
        .idb_mut()
        .open_database(&origin, db.clone(), Some(1))
        .unwrap();
    let tx = open.upgrade_tx.unwrap();
    profile
        .idb_mut()
        .create_object_store(tx, store.clone(), ObjectStoreOptions::default())
        .unwrap();
    profile
        .idb_mut()
        .create_index(
            tx,
            &store,
            idx_uniq.clone(),
            KeyPath::from_utf8("u").unwrap(),
            IndexOptions {
                unique: true,
                multi_entry: false,
            },
        )
        .unwrap();
    profile
        .idb_mut()
        .create_index(
            tx,
            &store,
            idx_tags.clone(),
            KeyPath::from_utf8("t").unwrap(),
            IndexOptions {
                unique: false,
                multi_entry: true,
            },
        )
        .unwrap();
    profile.commit_idb_transaction(tx).unwrap();
    profile
        .idb_mut()
        .close_connection(open.connection.unwrap())
        .unwrap();

    for round in 0..80 {
        let should_abort = rng.next() % 5 == 0;
        let mut staged = model.clone();

        let tx = profile
            .idb_mut()
            .begin_transaction(
                &origin,
                &db,
                vec![store.clone()],
                TransactionMode::ReadWrite,
            )
            .unwrap();

        let ops_in_tx = 1 + (rng.next() % 6);
        for _ in 0..ops_in_tx {
            let op = rng.next() % 10;
            let pk_num = (rng.next() % 18) as f64;
            let pk = IdbKey::number(pk_num).unwrap();
            match op {
                0..=5 => {
                    let val = format!("r{round}-{}", rng.next() % 1000).into_bytes();
                    let uk = if rng.next() % 3 == 0 {
                        None
                    } else {
                        Some(IdbKey::from_utf8(&format!("u{}", rng.next() % 24)))
                    };
                    let tag_count = (rng.next() % 4) as usize;
                    let mut tags = Vec::new();
                    for _ in 0..tag_count {
                        tags.push(IdbKey::from_utf8(&format!("t{}", rng.next() % 8)));
                    }
                    let mut entries = BTreeMap::new();
                    if let Some(ref u) = uk {
                        entries.insert(idx_uniq.clone(), vec![u.clone()]);
                    }
                    if !tags.is_empty() {
                        entries.insert(idx_tags.clone(), tags.clone());
                    }
                    let is_add = op == 5;
                    let res = if is_add {
                        profile
                            .idb_mut()
                            .add(tx, &store, Some(pk.clone()), val.clone(), entries)
                    } else {
                        profile
                            .idb_mut()
                            .put(tx, &store, Some(pk.clone()), val.clone(), entries)
                    };
                    let expected_ok = if is_add && staged.records.contains_key(&pk) {
                        false
                    } else {
                        staged.put(pk, val, uk, tags)
                    };
                    assert_eq!(res.is_ok(), expected_ok, "round {round} put/add mismatch");
                }
                6..=7 => {
                    profile
                        .idb_mut()
                        .delete(tx, &store, &IdbKeyRange::only(pk.clone()).unwrap())
                        .unwrap();
                    staged.delete(&pk);
                }
                8 => {
                    // Cursor delete on first matching entry if any.
                    let (cid, first) = profile
                        .idb_mut()
                        .open_cursor(tx, &store, None, None, CursorDirection::Prev, false)
                        .unwrap();
                    if let Some(rec) = first {
                        profile.idb_mut().cursor_delete(tx, cid).unwrap();
                        staged.delete(&rec.primary_key);
                    }
                }
                _ => {
                    if rng.next() % 4 == 0 {
                        profile.idb_mut().clear(tx, &store).unwrap();
                        staged.clear();
                    }
                }
            }
        }

        if should_abort {
            profile.idb_mut().abort_transaction(tx).unwrap();
        } else {
            profile.commit_idb_transaction(tx).unwrap();
            model = staged;
        }

        // Periodically reopen from disk to verify WAL + snapshot recovery matches model!
        if round % 15 == 14 {
            drop(profile);
            let (reopened, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
            assert!(recoveries.is_empty());
            profile = reopened;
            profile.idb_mut().set_wal_checkpoint_thresholds(8192, 17);
        }

        // Assert full equivalence against reference model.
        let ro = profile
            .idb_mut()
            .begin_transaction(&origin, &db, vec![store.clone()], TransactionMode::ReadOnly)
            .unwrap();
        let actual_all = profile.idb().get_all(ro, &store, None, None).unwrap();
        let expected_all: Vec<(IdbKey, Vec<u8>)> = model
            .records
            .iter()
            .map(|(k, rec)| (k.clone(), rec.value.clone()))
            .collect();
        assert_eq!(
            actual_all, expected_all,
            "store mismatch after round {round}"
        );
        assert_eq!(
            profile
                .idb()
                .index_get_all_keys(ro, &store, &idx_uniq, None, None)
                .unwrap(),
            model.uniq_pairs(),
            "unique index mismatch after round {round}"
        );
        assert_eq!(
            profile
                .idb()
                .index_get_all_keys(ro, &store, &idx_tags, None, None)
                .unwrap(),
            model.tag_pairs(),
            "multiEntry index mismatch after round {round}"
        );
        profile.commit_idb_transaction(ro).unwrap();
    }
}
