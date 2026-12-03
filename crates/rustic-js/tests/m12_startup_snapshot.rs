//! M12 `perf.startup` (PERF-12) integration tests:
//! `RUSTICSS` v1 StartupSnapshot & `RUSTICBC` v1 BytecodeCache round-trip,
//! warm-cache hit skip-compile, compiler version mismatch invalidation,
//! CRC32/truncated/oversize/bad-magic rejection, and bounded LRU eviction.

use rustic_js::runtime::Agent;
use rustic_js::vm::fast_path::{
    FastPathLimits, FastRuntime, FastValue, QuickenedOp, QuickenedProgram, QuickenedVm,
};
use rustic_js::vm::snapshot::{
    BYTECODE_CACHE_HEADER_BYTES, BYTECODE_CACHE_MAGIC, BytecodeCache, BytecodeCacheKey,
    BytecodeCacheLimits, CachedBytecode, DEFAULT_COMPILER_VERSION, GlobalBootstrapBinding,
    STARTUP_SNAPSHOT_HEADER_BYTES, STARTUP_SNAPSHOT_MAGIC, SnapshotConstant, SnapshotError,
    SnapshotLimits, StartupSnapshot, crc32_ieee, sha256,
};

fn sample_quickened_program() -> QuickenedProgram {
    QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadConst {
                dst: 0,
                const_idx: 0,
            },
            QuickenedOp::LoadLocalAddConst {
                dst: 1,
                local: 0,
                imm: 10,
            },
            QuickenedOp::Add {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![
            FastValue::Int32(32),
            FastValue::Float64(-0.0),
            FastValue::Str(String::from("rustic-🚀-utf16")),
        ],
        registers: 3,
        locals: 1,
        property_ic_sites: 0,
        call_ic_sites: 0,
    }
}

#[test]
fn sha256_and_crc32_match_standard_test_vectors() {
    // FIPS 180-4 SHA-256("")
    let empty_digest = sha256(b"");
    assert_eq!(
        empty_digest,
        [
            0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
            0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
            0x78, 0x52, 0xb8, 0x55,
        ]
    );
    // FIPS 180-4 SHA-256("abc")
    let abc_digest = sha256(b"abc");
    assert_eq!(
        abc_digest,
        [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ]
    );
    // Standard IEEE 802.3 CRC32("123456789") == 0xCBF43926
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
}

#[test]
fn startup_snapshot_and_bytecode_cache_roundtrip_and_execution() {
    let limits = SnapshotLimits::default();
    let prog = sample_quickened_program();
    let source = "function compute(x) { return 32 + (x + 10); }";

    let entry = CachedBytecode::from_quickened_program(
        source,
        "compute.js",
        DEFAULT_COMPILER_VERSION,
        true,
        &prog,
    )
    .expect("build cached bytecode");

    // 1. RUSTICBC v1 round-trip
    let bc_bytes = entry.encode(&limits).expect("encode RUSTICBC");
    assert_eq!(&bc_bytes[0..8], BYTECODE_CACHE_MAGIC);
    let decoded_entry = CachedBytecode::decode(&bc_bytes, &limits).expect("decode RUSTICBC");
    assert_eq!(decoded_entry, entry);

    // 2. RUSTICSS v1 StartupSnapshot round-trip (with intrinsics + UTF-16 + -0.0)
    let mut snapshot = StartupSnapshot::new(DEFAULT_COMPILER_VERSION);
    snapshot.flags = 0x0000_0003;
    snapshot.intrinsics.realm_flags = 0x01;
    let obj_id = snapshot.intern_str("Object").expect("intern Object");
    let arr_id = snapshot.intern_str("Array").expect("intern Array");
    let neg_zero_const = snapshot
        .intern_constant(SnapshotConstant::from_f64(-0.0))
        .expect("intern -0.0");
    snapshot.intrinsics.intrinsic_name_ids.push(obj_id);
    snapshot.intrinsics.intrinsic_name_ids.push(arr_id);
    snapshot
        .intrinsics
        .global_bindings
        .push(GlobalBootstrapBinding {
            name_id: obj_id,
            kind: 3,
            const_id: Some(neg_zero_const),
        });
    snapshot
        .add_cached_bytecode(&entry)
        .expect("add chunk to snapshot");

    let ss_bytes = snapshot.encode(&limits).expect("encode RUSTICSS");
    assert_eq!(&ss_bytes[0..8], STARTUP_SNAPSHOT_MAGIC);
    let decoded_ss = StartupSnapshot::decode(&ss_bytes, &limits).expect("decode RUSTICSS");
    assert_eq!(decoded_ss, snapshot);

    // 3. Hydrate fresh tab's BytecodeCache from StartupSnapshot and execute hydrated program
    let mut cold_cache =
        BytecodeCache::new(BytecodeCacheLimits::default(), DEFAULT_COMPILER_VERSION);
    let seeded = decoded_ss
        .hydrate_cache(&mut cold_cache, &limits)
        .expect("hydrate");
    assert_eq!(seeded, 1);

    let mut compile_invocations = 0usize;
    let (hydrated_entry, was_hit) = cold_cache
        .get_or_compile(source, true, &limits, |_| {
            compile_invocations += 1;
            unreachable!("warm hydrated cache must skip compilation")
        })
        .expect("warm hit");
    assert!(was_hit);
    assert_eq!(compile_invocations, 0);
    assert_eq!(cold_cache.metrics().compile_skips, 1);

    let mut hydrated_prog = hydrated_entry
        .to_quickened_program()
        .expect("to quickened program");
    let mut runtime = FastRuntime::new();
    let mut vm = QuickenedVm::new(0, 0, FastPathLimits::default()).expect("vm");
    let result = vm
        .execute(
            &mut hydrated_prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Int32(5)],
        )
        .expect("execute hydrated");
    assert!(result.bit_eq(&FastValue::Int32(47)));
    assert_eq!(
        hydrated_prog.constants[1].canonical_number_bits(),
        Some((-0.0_f64).to_bits())
    );
    assert_eq!(
        hydrated_prog.constants[2],
        FastValue::Str(String::from("rustic-🚀-utf16"))
    );
}

#[test]
fn warm_cache_skips_reparse_and_recompile_with_real_js_agent() {
    let limits = SnapshotLimits::default();
    let mut agent = Agent::new().expect("agent");

    let script_a = "let total = 0; for (let i = 0; i < 10; i++) { total += i; } total;";
    let script_b = "function add(a, b) { return a + b; } add(20, 22);";

    // Capture startup snapshot directly from real JS scripts compiled by Agent.
    let snapshot = StartupSnapshot::capture_from_agent(
        &mut agent,
        &[(script_a, false), (script_b, true)],
        DEFAULT_COMPILER_VERSION,
        &limits,
    )
    .expect("capture from agent");
    assert_eq!(snapshot.chunks.len(), 2);
    assert!(!snapshot.intrinsics.intrinsic_name_ids.is_empty());

    let encoded = snapshot.encode(&limits).expect("encode snapshot");
    let decoded = StartupSnapshot::decode(&encoded, &limits).expect("decode snapshot");

    // Simulate new tab: hydrate a fresh BytecodeCache from decoded snapshot.
    let mut tab_cache =
        BytecodeCache::new(BytecodeCacheLimits::default(), DEFAULT_COMPILER_VERSION);
    let seeded = decoded
        .hydrate_cache(&mut tab_cache, &limits)
        .expect("hydrate tab cache");
    assert_eq!(seeded, 2);

    // Warm lookups must hit and skip parsing/compiling.
    let mut fresh_agent = Agent::new().expect("fresh agent");
    let codes_before = fresh_agent.heap.code_count();
    let (_, hit_a) = tab_cache
        .get_or_compile_js(&mut fresh_agent, script_a, false, &limits)
        .expect("hit script_a");
    let (_, hit_b) = tab_cache
        .get_or_compile_js(&mut fresh_agent, script_b, true, &limits)
        .expect("hit script_b");
    assert!(hit_a);
    assert!(hit_b);
    assert_eq!(fresh_agent.heap.code_count(), codes_before);
    assert_eq!(tab_cache.metrics().compile_skips, 2);

    // Strict mode flag isolation: script_a in strict mode must miss and compile cleanly.
    let (_, hit_a_strict) = tab_cache
        .get_or_compile_js(&mut fresh_agent, script_a, true, &limits)
        .expect("miss strict script_a");
    assert!(!hit_a_strict);
    assert!(fresh_agent.heap.code_count() > codes_before);
    assert_eq!(tab_cache.metrics().misses, 1);
}

#[test]
fn compiler_version_mismatch_invalidates_cached_bytecode_and_snapshots() {
    let limits = SnapshotLimits::default();
    let prog = sample_quickened_program();
    let source = "const answer = 42;";

    let entry_v1 =
        CachedBytecode::from_quickened_program(source, "v1.js", 1, true, &prog).expect("v1");
    let encoded_v1 = entry_v1.encode(&limits).expect("encode v1");

    // Direct decode_for_compiler rejects v1 when engine expects v2.
    assert_eq!(
        CachedBytecode::decode_for_compiler(&encoded_v1, 2, &limits),
        Err(SnapshotError::CompilerVersionMismatch {
            found: 1,
            expected: 2,
        })
    );

    // StartupSnapshot decode_for_compiler also rejects version mismatch.
    let mut ss_v1 = StartupSnapshot::new(1);
    ss_v1.add_cached_bytecode(&entry_v1).expect("add");
    let ss_bytes = ss_v1.encode(&limits).expect("encode ss v1");
    assert_eq!(
        StartupSnapshot::decode_for_compiler(&ss_bytes, 2, &limits),
        Err(SnapshotError::CompilerVersionMismatch {
            found: 1,
            expected: 2,
        })
    );

    // Cache v2 rejects v1 wire blob and counts version_mismatches.
    let mut cache = BytecodeCache::new(BytecodeCacheLimits::default(), 1);
    cache.insert(entry_v1.clone(), &limits).expect("insert v1");
    assert_eq!(cache.len(), 1);

    // Upgrade compiler version from 1 -> 2: cache invalidates old entries and records mismatch on lookup.
    cache.bump_compiler_version(2);
    assert!(cache.is_empty());
    let key_v2 = BytecodeCacheKey::from_source(source, 2, true);
    assert!(cache.get(&key_v2).is_none());
    assert_eq!(cache.metrics().version_mismatches, 1);

    // Inserting stale v1 wire bytes into v2 cache fails atomically.
    assert_eq!(
        cache.insert_encoded(&encoded_v1, &limits),
        Err(SnapshotError::CompilerVersionMismatch {
            found: 1,
            expected: 2,
        })
    );
    assert_eq!(cache.metrics().version_mismatches, 2);
}

#[test]
fn strict_decode_rejects_bad_magic_version_truncation_crc_and_oversize() {
    let limits = SnapshotLimits::default();
    let prog = sample_quickened_program();
    let entry =
        CachedBytecode::from_quickened_program("x + 1", "bad.js", 1, false, &prog).expect("entry");
    let mut ss = StartupSnapshot::new(1);
    ss.add_cached_bytecode(&entry).expect("add");
    let valid_ss = ss.encode(&limits).expect("encode ss");
    let valid_bc = entry.encode(&limits).expect("encode bc");

    // 1. Bad magic
    let mut bad_magic = valid_ss.clone();
    bad_magic[0..8].copy_from_slice(b"BADMAGIC");
    assert_eq!(
        StartupSnapshot::decode(&bad_magic, &limits),
        Err(SnapshotError::InvalidMagic)
    );
    let mut bad_bc_magic = valid_bc.clone();
    bad_bc_magic[0..8].copy_from_slice(b"NOPE0000");
    assert_eq!(
        CachedBytecode::decode(&bad_bc_magic, &limits),
        Err(SnapshotError::InvalidMagic)
    );

    // 2. Unsupported format version
    let mut bad_ver = valid_ss.clone();
    bad_ver[8..12].copy_from_slice(&99u32.to_le_bytes());
    assert_eq!(
        StartupSnapshot::decode(&bad_ver, &limits),
        Err(SnapshotError::UnsupportedVersion {
            found: 99,
            expected: 1,
        })
    );

    // 3. Truncated header and truncated payload
    assert_eq!(
        StartupSnapshot::decode(&valid_ss[..STARTUP_SNAPSHOT_HEADER_BYTES - 1], &limits),
        Err(SnapshotError::TruncatedBuffer)
    );
    assert_eq!(
        StartupSnapshot::decode(&valid_ss[..valid_ss.len() - 1], &limits),
        Err(SnapshotError::TruncatedBuffer)
    );
    assert_eq!(
        CachedBytecode::decode(&valid_bc[..BYTECODE_CACHE_HEADER_BYTES - 1], &limits),
        Err(SnapshotError::TruncatedBuffer)
    );

    // 4. Trailing garbage bytes
    let mut trailing = valid_ss.clone();
    trailing.push(0xAA);
    assert_eq!(
        StartupSnapshot::decode(&trailing, &limits),
        Err(SnapshotError::TrailingBytes { count: 1 })
    );

    // 5. Corrupted CRC32 (single flipped bit in payload)
    let mut corrupted = valid_ss.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0x01;
    assert!(matches!(
        StartupSnapshot::decode(&corrupted, &limits),
        Err(SnapshotError::ChecksumMismatch { .. })
    ));

    let mut corrupted_bc = valid_bc.clone();
    let bc_last = corrupted_bc.len() - 1;
    corrupted_bc[bc_last] ^= 0x80;
    assert!(matches!(
        CachedBytecode::decode(&corrupted_bc, &limits),
        Err(SnapshotError::ChecksumMismatch { .. })
    ));

    // 6. Oversize buffer rejected before decode
    let tiny_limits = SnapshotLimits {
        max_encoded_bytes: 32,
        ..SnapshotLimits::default()
    };
    assert!(matches!(
        StartupSnapshot::decode(&valid_ss, &tiny_limits),
        Err(SnapshotError::LimitExceeded {
            what: "encoded_bytes",
            ..
        })
    ));

    // 7. Crafted huge allocation count (0xFFFF_FFFF intrinsic names) with valid CRC32
    // must be rejected BEFORE allocation!
    let mut crafted_payload = Vec::new();
    crafted_payload.extend_from_slice(&0u32.to_le_bytes()); // realm_flags
    crafted_payload.extend_from_slice(&u32::MAX.to_le_bytes()); // intrinsic_name_ids count = u32::MAX!
    let crafted_crc = crc32_ieee(&crafted_payload);
    let mut crafted = Vec::new();
    crafted.extend_from_slice(STARTUP_SNAPSHOT_MAGIC);
    crafted.extend_from_slice(&1u32.to_le_bytes());
    crafted.extend_from_slice(&1u32.to_le_bytes());
    crafted.extend_from_slice(&0u32.to_le_bytes());
    crafted.extend_from_slice(&(crafted_payload.len() as u32).to_le_bytes());
    crafted.extend_from_slice(&crafted_crc.to_le_bytes());
    crafted.extend_from_slice(&crafted_payload);
    assert!(matches!(
        StartupSnapshot::decode(&crafted, &limits),
        Err(SnapshotError::LimitExceeded {
            what: "intrinsic_names",
            ..
        })
    ));
}

#[test]
fn bytecode_cache_enforces_lru_eviction_for_entry_count_and_byte_budget() {
    let snap_limits = SnapshotLimits::default();
    let prog = sample_quickened_program();

    let e1 =
        CachedBytecode::from_quickened_program("script_1", "s1.js", 1, false, &prog).expect("e1");
    let e2 =
        CachedBytecode::from_quickened_program("script_2", "s2.js", 1, false, &prog).expect("e2");
    let e3 =
        CachedBytecode::from_quickened_program("script_3", "s3.js", 1, false, &prog).expect("e3");

    let k1 = e1.chunk.key;
    let k2 = e2.chunk.key;
    let k3 = e3.chunk.key;
    let single_size = e1.encode(&snap_limits).expect("size").len();

    // 1. Entry-count LRU eviction (max_entries = 2)
    let mut cache = BytecodeCache::new(
        BytecodeCacheLimits {
            max_entries: 2,
            max_total_bytes: single_size * 10,
            max_entry_bytes: single_size * 2,
        },
        1,
    );
    cache.insert(e1.clone(), &snap_limits).expect("insert e1");
    cache.insert(e2.clone(), &snap_limits).expect("insert e2");
    // Access k1 so k2 becomes least-recently-used.
    assert!(cache.get(&k1).is_some());
    // Insert e3 -> must evict k2, keeping k1 and k3!
    cache.insert(e3.clone(), &snap_limits).expect("insert e3");
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.metrics().evictions, 1);
    assert!(cache.get(&k1).is_some());
    assert!(cache.get(&k3).is_some());
    assert!(cache.get(&k2).is_none());

    // 2. Total-byte cap LRU eviction (fits at most 1 entry by byte budget)
    let mut byte_cache = BytecodeCache::new(
        BytecodeCacheLimits {
            max_entries: 10,
            max_total_bytes: single_size + (single_size / 2),
            max_entry_bytes: single_size + 16,
        },
        1,
    );
    byte_cache.insert(e1, &snap_limits).expect("ins 1");
    byte_cache.insert(e2, &snap_limits).expect("ins 2");
    assert_eq!(byte_cache.len(), 1);
    assert!(byte_cache.total_bytes() <= byte_cache.limits().max_total_bytes);
    assert_eq!(byte_cache.metrics().evictions, 1);
    assert!(byte_cache.get(&k2).is_some());
    assert!(byte_cache.get(&k1).is_none());

    // 3. Oversize single entry rejected atomically without evicting existing entry.
    let mut tiny_entry_cache = BytecodeCache::new(
        BytecodeCacheLimits {
            max_entries: 4,
            max_total_bytes: single_size * 2,
            max_entry_bytes: single_size - 1,
        },
        1,
    );
    assert!(matches!(
        tiny_entry_cache.insert(e3, &snap_limits),
        Err(SnapshotError::EntryTooLarge { .. })
    ));
    assert_eq!(tiny_entry_cache.metrics().rejected_oversize, 1);
    assert!(tiny_entry_cache.is_empty());
}
