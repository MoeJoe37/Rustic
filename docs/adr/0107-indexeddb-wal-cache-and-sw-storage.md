# ADR 0107 — Profile storage format, IndexedDB WAL, Cache API and Service Worker store

Date: 2026-11-30
Status: Accepted for M9

## Context

NET-06 introduced `rustic-storage` with `StorageKey` partitioning (origin +
top-level site) and the `RUSTICPF` version 1 file envelope (8-byte magic,
u32 LE version, u64 LE length, payload, IEEE CRC-32) for `local-storage` and
`records` without a dedicated ADR (tracked in `docs/adr/README.md` as needing
a record before the next on-disk format extension).

M9 adds IndexedDB 3.0 (`storage.indexeddb`), Cache API and Service Worker
registration persistence (`storage.offline`), and unified quota estimation,
persistence grants and best-effort LRU eviction (`storage.conformance`) in
`rustic-storage` without adding external storage dependencies (no SQLite,
RocksDB, or LMDB) and keeping `#![forbid(unsafe_code)]`.

## Decision

1. **Reuse `RUSTICPF` v1 for all whole-file snapshots and metadata**, written
   atomically via `<name>.tmp` + `sync_all()` + atomic `rename` + directory
   sync:
   - `LOCK`: exclusive profile lock file.
   - `local-storage`, `records`: existing NET-06 files (unchanged).
   - `quota-meta`: logical LRU clock (`next_seq: u64`) and per-`StorageKey`
     `(persisted: bool, last_access_seq: u64)`.
   - `idb/<hex16(sha256(storage_key))>/manifest`: `StorageKey`, `next_db_id`,
     UTF-16 database name to `db_id` table.
   - `idb/<hex16(sha256(storage_key))>/<db_id>/snapshot`: `last_lsn: u64`,
     `DatabaseSchema`, per-store records and extracted index keys.
   - `cache/<hex16(sha256(storage_key))>/caches`: creation-ordered named caches
     of owned `(CacheRequest, CacheResponse)` records.
   - `sw/<hex16(sha256(storage_key))>/registrations`: normalized scope URL to
     `ServiceWorkerRegistration` records.

2. **Add `RUSTICWL` v1 append-only write-ahead log (`wal.log`) per IndexedDB
   database** so transactions commit without rewriting the whole database:
   - Header (25 bytes): `magic = b"RUSTICWL"`, `version: u32 LE = 1`,
     `lsn: u64 LE`, `kind: u8` (`1 = TxCommit`, `2 = DeleteDb`),
     `payload_len: u32 LE`.
   - Body: `TxDelta` (`kind = 1`) or empty (`kind = 2`).
   - Trailer (4 bytes): IEEE CRC-32 over header + body.
   - Durability: `Default` and `Strict` transactions `sync_all()` on commit;
     `Relaxed` buffers until checkpoint or flush. Automatic and manual
     checkpoints atomically replace `snapshot` before truncating and syncing
     `wal.log`.

3. **Explicit corruption and forward-compatibility rules:**
   - Torn or corrupt tail frame in `wal.log` (truncated header/body or tail CRC
     mismatch with no following `RUSTICWL` magic): truncate `wal.log` to the
     last valid frame offset, sync, and emit a `Recovery` report.
   - Mid-file WAL corruption or corrupt `snapshot`/`manifest`/`caches`/
     `registrations`/`quota-meta`: quarantine only the damaged directory or
     file as `<name>.corrupt-N` and emit `Recovery`, keeping sibling databases
     and storage keys intact.
   - Valid-CRC file with `version > 1`: fail `Profile::open` with
     `ProfileError::NewerFormat(v)` without touching disk.
   - Orphan `<db_id>` directories and leftover `*.tmp` files are swept on open.
   - `ProfileKind::Private` and in-memory profiles write nothing to disk and
     refuse `persist()`.

4. **Partitioning and unified quota boundaries:**
   - Every subsystem keys data by `StorageKey` (origin + top-level site) and
     rejects opaque origins.
   - `Profile::used_bytes()` and `estimate(key)` aggregate `localStorage`,
     `records`, IndexedDB, Cache API and Service Workers against explicit
     budgets (`Quotas::per_key_bytes`, `idb_cache_per_key_bytes`,
     `total_bytes`).
   - `evict_under_pressure` evicts whole storage keys atomically in
     deterministic logical-clock LRU order, never evicting `Persistent` keys,
     the active `protected_key`, or keys with active/queued IndexedDB
     transactions.

## Alternatives considered

- **Embedding SQLite or LMDB**: adds a large C/unsafe dependency, complicates
  cross-compilation across the five target platforms, and bypasses Rustic's
  explicit per-key budget and quarantine semantics.
- **Whole-snapshot rewrite per IDB transaction**: simple, but O(database size)
  per commit and unsuitable for large IndexedDB stores.

## Consequences

- Zero new external dependencies and `#![forbid(unsafe_code)]` preserved.
- Deterministic, testable crash/torn-write recovery and cross-subsystem quota
  accounting under the broker's profile authority.
- Large databases still load into memory per active database; disk-backed
  B-tree paging is deferred if real workloads exceed the per-key memory budget.

## Validation

- `crates/rustic-storage/tests/idb.rs`: key ordering/codec, keyPath/injection,
  CRUD/indexes/upgrades, cursors, lifecycle notifications, transaction locking
  and rollback atomicity, exact quota boundaries, WAL crash/torn-write
  recovery and compaction, and randomized equivalence against an in-memory
  reference model.
- `crates/rustic-storage/tests/cache_and_sw.rs`: Cache API partitioning,
  `Vary` and query options, `put` validation, Service Worker scope
  normalization and longest-prefix matching, 6-state lifecycle persistence,
  unified quota estimation, LRU eviction, and `Clear-Site-Data`.

## Revisit trigger

Revisit when migrating on-disk files to format version 2, adding disk-paged
object stores for multi-gigabyte databases, or exposing raw Origin Private File
System handles (`storage.filesystem`, M11).
