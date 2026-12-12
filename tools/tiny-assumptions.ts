// ---- explicit model assumptions (see also emitted JSON "assumptions") ----
// Runtime truth this mirrors (ark-render/crates/ark-stream):
// - Origin blocks are 64 KiB raw (ORIGIN_BLOCK_SIZE, origin.rs); the client
//   BlockLruCache keeps decompressed raw blocks in L1 RAM and wire (Zstd)
//   blocks in a single-file L2 ring (ark-stream-l2.bin) with a hard byte cap.
// - Measured ASE Zstd ratio is 2.56x (ASE_MEASURED_ZSTD_RATIO, maps.rs), so
//   wire bytes = raw bytes / 2.56. L1 stores raw, L2 stores wire — the
//   simulator keeps those units separate (hits are raw bytes served,
//   downloads/disk-ring occupancy are wire bytes).
// - New launcher defaults (oa5 handoff; passed as -arkstreamcachemb /
//   -arkstreamrammb, overriding ark-stream's own 3072/256 fallbacks):
//   128 MiB L2 disk, 512 MiB L1 RAM; optional larger L2 disks are 512/3072.
export const ASSUMPTIONS = {
  /** Tiny Streaming wire bytes per raw footprint byte (Zstd, measured 2.56x). */
  wireRatio: 1 / 2.56,
  /** Fraction of a map footprint fetched on first travel arrival. */
  travelFraction: 0.16,
  /** Additional disjoint fraction fetched while roaming the home base area. */
  baseFraction: 0.05,
  /** Shared engine/menu/first-load raw working set touched at every startup. */
  startupWorkingSetMiB: 480,
  /** Real origin block size: 64 KiB raw (ORIGIN_BLOCK_SIZE). */
  blockMiB: 64 / 1024,
  originBlockKiB: 64,
  /** Simulation accounting superblock = 16 origin blocks (1 MiB raw). Scoring
   *  the tour at 64 KiB granularity would need ~10^6 block touches and large
   *  id arrays for no material accuracy gain at GiB scale; 1 MiB superblocks
   *  keep memory/time bounded while capacities are still applied in bytes. */
  accountingBlockMiB: 1,
  /** Useful-throughput factor applied to nominal bandwidth presets. */
  efficiency: 0.85,
  /** Measured Tiny starter footprint on disk, bytes. This replaces the old
   *  0.54 GiB estimate. It is installed bytes on disk, NOT a measurement of
   *  actual Steam/origin wire-transfer bytes (which may differ). */
  tinyCoreBytes: 324138512,
  /** Default persistent L2 disk (ring) cache: new launcher default, MiB wire. */
  defaultCacheMiB: 128,
  /** L1 RAM cache: new launcher default, MiB raw decompressed (not on disk). */
  ramCacheMiB: 512,
  /** Optional larger L2 disk sizes offered by the new launcher, MiB wire. */
  optionalCacheMiB: [512, 3072],
  /** Cache sizes used for the sensitivity table: default + optional disks. */
  sensitivityCacheMiB: [128, 512, 3072],
  /** Maps whose measured footprint is below this share of the median are
   *  treated as shared-pool maps and estimated at the median (bulk lives in
   *  the shared PrimalEarth pools, not in a per-map folder). */
  sharedPoolThresholdShare: 0.25,
  seed: 20261212,
} as const;
