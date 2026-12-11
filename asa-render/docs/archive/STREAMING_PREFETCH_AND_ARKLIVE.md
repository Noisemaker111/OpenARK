# Streaming readahead and ark-live hardening

Two pieces of work that landed together on 2026-12-10: a predictive block prefetcher in
`client-stream` (the thin-client IoStore proxy), and signing, rollback and health for `ark-modsync`
(Product 5, `ark-live`). Every number below was measured. The commands that reproduce them are
listed with each one.

## 1. client-stream predictive readahead

### What the game actually reads

UE 5.8's FIoDispatcher asks the proxy for 256 KiB-aligned windows of compressed `.ucas` bytes.
`pakchunk99-Windows.utoc` has 1,991,003 compression blocks (64 KiB each) across 27,570 chunks. Block
slots tile the file at 16-byte alignment, so the last block of a window usually straddles into the
next one.

The trace is the real session's `lru_index.json`: entries sorted by `last_used_gen`, mapped to
`offset / 256 KiB`, with consecutive duplicates removed. That gives about 15.7k reads. The trace file
is still growing while a sibling session runs.

- About 63% of reads continue a sequential run; about 37% jump somewhere unpredictable.
- The chance that a run continues depends on how long it already is. A learned run-length hazard
  table predicts this well.
- Measured and rejected as predictors: chunk companions, package import lists, and position within
  a chunk entry. On this trace each one gave under 25% usefulness and made stalls worse.

### Design

| Part | What it does |
| --- | --- |
| Predictor (`readahead.rs`) | Online run-length hazard table: 8 buckets, a (3,4) prior, forgetting at 4096. It looks ahead `n` windows while the product of continue-probabilities stays at or above θ = 0.6, tops up on every read, and persists to `<cache>/readahead_hazard.json`. |
| Exact window mapping | `ContainerLayout::windows_after` maps "the next n windows" to the exact last block, using the real block offsets, so the straddling tail block is never missed. |
| Single flight | One `Flight` registry (`Mutex` + `Condvar`) shared by demand reads and prefetches. A demand read never re-fetches a block that is already in flight. Lock order is inflight → cache → readahead. |
| Demand priority | At most 2 prefetch requests on the wire while a demand fetch is in flight (3 when idle). Prefetch ranges are split at 512 KiB with no gap coalescing. |
| Ledger | Each prediction ends as useful, late, wasted or cancelled. `/stats` → `"prefetch"` shows hit/useful/wasted/bytes and the continue-probability per run length. |
| Safety-net throttle | Accuracy over the last 256 predictions: below 40% the prefetch cap halves, above 60% it doubles (bounded 256 KiB to 16 MiB). On the real trace this never needed to fire. |
| Index flush | `PersistentDiskLru` now flushes its bin index every 250 ms and its JSON every 5 s. It used to rewrite a 19 MB JSON about 10 times a second while holding the cache lock, which was the real cause of the p95 penalty on jump reads. |

`client-stream proxy` turns readahead on by default; `--no-readahead` opts out.

### Results

Reproduce with `client-stream bench-readahead --rtt-ms 25 --segments 4 --segment-reads 60` (release
build). The test `real_trace_25ms_rtt_cold_traversal_readahead_cuts_demand_stall` asserts the same
numbers.

Setup: real trace, a stratified sample of 4 × 60 reads, and a hazard table trained on held-out data.
The simulated origin adds 25 ms RTT and shares bandwidth fairly at min(18.17 MB/s per stream,
70.4 MB/s link ÷ active flows); both bandwidth figures were measured from the Steam CDN. Every byte
returned is checked.

| Metric | Cold (no readahead) | Readahead | Change |
| --- | --- | --- | --- |
| p50 demand stall | 41.5 ms | 21.0–22.5 ms | −47% |
| Mean demand stall | 41.0 ms | 22.8–23.1 ms | −44% |
| Sequential-read p50 | 40.9 ms | 0.4–1.4 ms | ~−97% |
| Jump-read p50 | ~43 ms | ~43 ms | unpredictable by construction |
| p95 demand stall | 44.6 ms | 46.7–47.5 ms | +5% (jump reads) |
| Reads that stalled | 236 / 240 | 149 / 240 | −37% |
| Origin bytes | 64.7 MB | 81.7 MB | +26% |
| Duplicate origin bytes | 0 | 0 | single-flight holds |

- Usefulness is 83.3% settled (useful ÷ (useful + wasted)) and 67.4% by the conservative count,
  which treats every still-pending block as wasted.
- With a tight 24 MiB LRU cap, used bytes stayed at 25.1 MB (the cap plus in-flight bytes), eviction
  ran, and the on-disk file stayed within cap + 20%.
- Replaying the full session offline in about 30 ms: 55.5% of reads covered and 74.6% of predictions
  useful.

θ sweep, offline on the full session:

| θ | Reads covered | Useful |
| --- | --- | --- |
| 0.5 | 65.8% | 69.0% |
| 0.55 | 62.5% | 70.9% |
| **0.6** | **55.5%** | **74.6%** |
| 0.7 | 46.0% | 75.1% |

### Floors

- A cold read cannot finish faster than one RTT plus 256 KiB at the per-stream rate:
  25 ms + 14.4 ms = **39.4 ms**. Measured cold p50 is 41.5 ms, so cold reads already sit at the
  floor.
- p95 is set by the roughly 37% of reads that jump. No predictor that only sees the access stream
  can hide those. Making them cheaper needs a different signal, such as asset-level intent from the
  game or a bulk prewarm of the level's chunk set. Neither is in this change.

## 2. ark-live: signed manifests, rollback, health

### Keys and signing

- `ark-modsync keygen --out <dir> [--force]` writes `ark-live.key` (32-byte Ed25519 seed from the OS
  CSPRNG: `RtlGenRandom` on Windows, `/dev/urandom` elsewhere) and `ark-live.pub`. It will not
  overwrite an existing key without `--force`.
- `serve --sign-key <file|hex>` signs the manifest. `sync --verify-pubkey <file|hex>` pins the key.
  The old `--signing-key-hex` / `--public-key-hex` flags are removed.
- Manifest schema v2 adds a per-mod SHA-256 over its sorted `path:sha256` lines. The signature covers
  `ark-modsync-manifest-v2:` followed by the canonical manifest JSON (every field, generation
  included, signature removed).
- With a pinned key, the client refuses all of these before any blob is fetched: unsigned
  manifests, garbage or stripped signatures, edited fields, a swapped file hash or mod digest, a
  manifest validly signed by another key, and any generation older than (or forking from) its
  last-known-good.
- Unsigned (v1-style) sync still works for clients without a key, so the clients already pointed at
  the live server keep working.
- The server persists `.ark-modsync-generation.json` inside the mods dir. A restart keeps the same
  generation when content is unchanged and bumps it when files changed while the server was down.
  A signed client therefore never sees the generation go backwards.

### Post-sync verification and rollback

After every blob passes SHA-256 in the CAS and `active/` is materialized, the client checks again:

- every file is present at its manifest size;
- every changed file is re-hashed;
- every `.dll` / `.so` / `.dylib` starts with a native image header (PE, ELF or Mach-O);
- the optional `--post-verify-cmd "<prog> [args]"` runs with `ARK_MODSYNC_ACTIVE_DIR`,
  `ARK_MODSYNC_GENERATION` and `ARK_MODSYNC_MANIFEST_SHA256`. A non-zero exit means a bad push.

If any check fails:

- the push's manifest digest is quarantined;
- the whole last-known-good generation is restored from the CAS snapshot in
  `<out>/.ark-modsync/generations/` with no network, which covers every mod and removes mods that
  were added;
- the restore is verified;
- a `rolled_back` JSONL event is emitted, and the reload trigger is **not** fired.

A re-offer of the same bad manifest is refused with no download. The next fixed push applies
normally. A client whose very first sync fails has nothing to fall back to, so it unmounts rather
than leave unverified files live. `sync --watch` keeps watching after a rejected or rolled-back push
instead of exiting.

### Health

`ark-modsync status --out <dir> [--server <url>] [--deep]` (alias `--health`) prints one JSON report
covering:

- ready, generation, mods, files and bytes;
- whether every last-known-good file is present at the right size (`--deep` re-hashes them);
- signer key, last error, last rollback and quarantine list;
- with `--server`, whether the server's current manifest is the one mounted, checked with a 1.5 s
  hard deadline.

It exits 0 only when ready and 2 when not.

### Proofs

| Proof | Result |
| --- | --- |
| `CARGO_TARGET_DIR=target/track-stream-live cargo test -p ark-hotreload -p ark-modsync` | 18/18 pass, 0 warnings (8 hotreload, 4 modsync, 6 signing/rollback) |
| `cargo test --manifest-path client-stream/Cargo.toml` | 17/17 pass, 0 warnings |
| `bun test tools/pack-live.test.ts client-seed/on-demand-cdn.test.ts` | 8/8 pass |
| `bun tools/pack-live.ts --skip-build` (packages `dist/ark-live`, then drives the packaged exe) | checksums OK; signed sync 54 ms; wrong key refused ("manifest Ed25519 signature rejected"); gen 2 (HTML page posing as `beta.dll`) rolled back to gen 1 bit-exact, extra mod removed, no reload trigger; quarantined re-push refused; fixed gen 3 applied; `status` 0.38–0.46 ms in-process, 12–13 ms wall for the whole process |
| `status` over 80 files, debug build | 2.85 ms best of 5 (bar: 20 ms) |

The Rust test `keygen_signed_sync_and_every_forgery_fails_closed` covers six forgeries one by one,
and each must leave `active/` untouched. `bad_dll_push_rolls_back_every_mod_then_quarantine_then_fixed_push_applies`
checks that a three-mod push with one bad DLL reverts all three to the newest good generation
(gen 2, not gen 1).

### Behaviour changes to know about

- `client-stream proxy` prefetches by default (`--no-readahead` turns it off).
- The `client-stream` LRU index flushes on time (bin every 250 ms, JSON every 5 s) instead of by
  operation count.
- `ark-modsync` drops `--signing-key-hex` / `--public-key-hex`. Nothing else in the repo used them.
- Manifests are schema v2 (an extra per-mod `sha256` field). Older clients ignore it.
- A `.dll` / `.so` / `.dylib` that is not a native image is now treated as a bad push and rolled
  back, even in unsigned mode.
