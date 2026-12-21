// What `openark parity` can A/B, and what is on by default today. Defaults are read from the code
// that sets them (arkfix's mask, the panel's launch config, the client opt registry), never copied.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

export const ROOT = resolve(import.meta.dir, "../..");
const src = (p: string) => readFileSync(resolve(ROOT, p), "utf8");

export const ARKFIX_LIB = "ark-render/crates/arkfix/src/lib.rs";
export const PANEL_CONFIG = "ark-render/crates/panel/src/config.rs";
export const OPT_REGISTRY = "ark-render/crates/ark-render/src/opt_registry.rs";
/** What measures and judges: a change here re-opens every record. */
const PROBE_FILES = ["ark-render/crates/livemods/src/parity_probe.rs", "ark-render/crates/livemods/src/parity_probe", "tools/parity/probe.ts", "tools/parity/diff.ts"];
const ARKFIX_FILES = ["ark-render/crates/arkfix", "ark-render/crates/arkhook", "games/evolved/ark-server-abi"];
const RUST_SERVER_FILES = [
  "games/evolved/ark-server",
  "games/evolved/ark-handover",
  "games/evolved/ark-world",
  "games/evolved/ark-ai",
  "games/evolved/ark-movement",
  "games/evolved/ark-physics",
  "games/evolved/ark-gameplay",
  "games/evolved/ark-bpvm",
  "games/evolved/ark-bp-thunks",
  "games/evolved/ark-mods-runtime",
  "games/evolved/ark-save",
  "games/evolved/ark-package",
  "games/evolved/ue-archive",
  "tools/parity/rust-engine.ts",
];

const U64 = (1n << 64n) - 1n;

/** `shortcuts`: fixes that change behavior (off, the harness must fail them). `measuring`: same-work
 *  speedups off by default until their `<bit>-vs-defaults` case passes (Stage 107). */
export interface ArkfixBits { bits: Map<string, number>; shortcuts: string[]; measuring: string[] }

/** `pub(crate) const BIT_X: u64 = 1 << N;` and the `BEHAVIOR_SHORTCUTS` and `MEASURING` lists from arkfix's lib.rs. */
export function arkfixBits(raw = src(ARKFIX_LIB)): ArkfixBits {
  // Comments first: a `;` or a BIT_ name in a DEAD-END note must not end or join the list.
  const text = raw.replace(/\/\/[^\n]*/g, "");
  const bits = new Map<string, number>();
  for (const m of text.matchAll(/const (BIT_[A-Z0-9_]+): u64 = 1 << (\d+);/g)) bits.set(m[1]!, Number(m[2]));
  const expr = /const BEHAVIOR_SHORTCUTS: u64 =([^;]+);/.exec(text)?.[1];
  if (!expr || !bits.size) throw new Error(`${ARKFIX_LIB}: BIT_* constants or BEHAVIOR_SHORTCUTS not found`);
  const shortcuts = [...expr.matchAll(/BIT_[A-Z0-9_]+/g)].map((m) => m[0]);
  for (const s of shortcuts) if (!bits.has(s)) throw new Error(`${ARKFIX_LIB}: BEHAVIOR_SHORTCUTS names unknown ${s}`);
  const measuringExpr = /const MEASURING: u64 =([^;]+);/.exec(text)?.[1];
  if (measuringExpr === undefined) throw new Error(`${ARKFIX_LIB}: MEASURING not found`);
  const measuring = [...measuringExpr.matchAll(/BIT_[A-Z0-9_]+/g)].map((m) => m[0]);
  for (const s of measuring) {
    if (!bits.has(s)) throw new Error(`${ARKFIX_LIB}: MEASURING names unknown ${s}`);
    if (shortcuts.includes(s)) throw new Error(`${ARKFIX_LIB}: ${s} is in both BEHAVIOR_SHORTCUTS and MEASURING`);
  }
  if (!/arkfix_mask: AtomicU64 = AtomicU64::new\(u64::MAX & !BEHAVIOR_SHORTCUTS & !MEASURING\)/.test(text)) {
    throw new Error(`${ARKFIX_LIB}: the default mask is no longer u64::MAX & !BEHAVIOR_SHORTCUTS & !MEASURING; teach tools/parity/cases.ts the new rule`);
  }
  return { bits, shortcuts, measuring };
}

export const maskOf = (names: string[], b: ArkfixBits) => names.reduce((m, n) => m | (1n << BigInt(b.bits.get(n)!)), 0n);

/** Default bits that make a faster-ticking server run stock's frame-counted rules at stock's 30 Hz
 *  pace (arkfix stock_cadence.rs). Against stock at the same fast tick they differ on purpose, so
 *  `tick-vs-stock-30` judges them and `arkfix-defaults` (same tick both sides) leaves them out. */
export const TICK_COMPANIONS = ["BIT_STOCK_CADENCE"];

/** Default bits judged at one tick rate against stock (`arkfix-defaults`). */
export function sameTickBits(b = arkfixBits()): string[] {
  for (const n of TICK_COMPANIONS) if (!b.bits.has(n)) throw new Error(`${ARKFIX_LIB}: ${n} not found; update TICK_COMPANIONS in tools/parity/cases.ts`);
  return defaultArkfixBits(b).filter((n) => !TICK_COMPANIONS.includes(n));
}

/** Bits a server runs with by default: every defined bit except the behavior shortcuts and the ones still measuring. */
export function defaultArkfixBits(b = arkfixBits()): string[] {
  return [...b.bits.keys()].filter((n) => !b.shortcuts.includes(n) && !b.measuring.includes(n)).sort();
}

/** The panel's default `NetServerMaxTickRate` for maps (`fn default_tick_rate() -> u32 { N }`). */
export function panelTickRate(text = src(PANEL_CONFIG)): number {
  const m = /fn default_tick_rate\(\) -> u32 \{\s*(\d+)\s*\}/.exec(text);
  if (!m) throw new Error(`${PANEL_CONFIG}: default_tick_rate not found`);
  return Number(m[1]);
}

/** Stock ARK's `NetServerMaxTickRate`, the rate frame-counted stock rules were tuned at. */
export const STOCK_TICK = 30;

/** `low_tick_when_empty: true|false` in the panel's `Default for` the map launch config. */
export function lowTickDefault(text = src(PANEL_CONFIG)): boolean {
  const m = /low_tick_when_empty: (true|false),/.exec(text);
  if (!m) throw new Error(`${PANEL_CONFIG}: low_tick_when_empty default not found`);
  return m[1] === "true";
}

/** `kind`: `perf` claims the same game faster (the parity gate gates it); `feature` changes the game on
 *  purpose (`OptDescriptor::feature`, `OptKind` in the registry), which no stock A/B can prove equal. */
export interface ClientOpt { id: string; kind: "perf" | "feature"; tier: string; on: boolean; tags: string[] }

/** Every `OptDescriptor::new|feature(ids::X, OptTier::T, ..., default)` in the client opt registry; the
 *  row count must match the array length Rust declares, so a row this misses fails here. */
export function clientOpts(text = src(OPT_REGISTRY)): ClientOpt[] {
  const ids = new Map([...text.matchAll(/pub const ([A-Z0-9_]+): &str = "([^"]+)";/g)].map((m) => [m[1]!, m[2]!]));
  const head = /pub static OPT_REGISTRY: \[OptDescriptor; (\d+)\] = \[([\s\S]*?)\n\];/.exec(text);
  const table = head?.[2];
  if (!table) throw new Error(`${OPT_REGISTRY}: OPT_REGISTRY table not found`);
  const out: ClientOpt[] = [];
  for (const m of table.matchAll(/OptDescriptor::(new|feature)\(ids::([A-Z0-9_]+), OptTier::(\w+), ReloadScope::\w+, &\[([^\]]*)\],[^\n]*?, (true|false)\),/g)) {
    const tags = [...m[4]!.matchAll(/"([^"]+)"/g)].map((t) => t[1]!);
    out.push({ id: ids.get(m[2]!) ?? m[2]!, kind: m[1] === "feature" ? "feature" : "perf", tier: m[3]!, on: m[5] === "true", tags });
  }
  if (out.length !== Number(head![1])) throw new Error(`${OPT_REGISTRY}: read ${out.length} OptDescriptor rows, Rust declares ${head![1]}; teach clientOpts the new row shape`);
  return out;
}

/** One side of an A/B: the arkfix mask, the empty-map 3 Hz switch and, when set, the
 *  `NetServerMaxTickRate` for the run (unset: the testmap's own, the live maps' rate). `freezeWild`:
 *  the probe stops wild AI near the route on this side (the `wild-frozen` negative control).
 *  `engine`: `"cpp"` (stock C++ ShooterGameServer, default) or `"rust"` (native Rust `ark-server`). */
export interface Side { mask: bigint; idle: 0 | 1; tick?: number; freezeWild?: true; engine?: "cpp" | "rust" }

export const sameSide = (x: Side, y: Side) =>
  x.mask === y.mask &&
  x.idle === y.idle &&
  x.tick === y.tick &&
  !x.freezeWild === !y.freezeWild &&
  (x.engine ?? "cpp") === (y.engine ?? "cpp");

export interface Case {
  id: string;
  says: string;
  a: Side;
  b: Side;
  /** What a correct harness must say: shortcuts must fail, defaults must pass. */
  expect: "pass" | "fail" | "measure";
  /** Files whose content the record is keyed by (the change, plus the probe that measured it). */
  covers: string[];
  /** arkfix bits on in B beyond A, for the gate. */
  bits?: string[];
}

export function cases(b = arkfixBits()): Case[] {
  const defaults = defaultArkfixBits(b);
  const sameTick = sameTickBits(b);
  const stock: Side = { mask: 0n, idle: 1 };
  // A common 120 Hz cap let stock run 50 frames/s and the optimized
  // server 87. Stock visits one zone per frame, so this alone changed
  // hive counts by 12. Keep that experiment, and isolate the bits at 30.
  const native = { ...stock, tick: STOCK_TICK };
  const list: Case[] = [
    {
      id: "stock-vs-stock",
      says: "noise floor: two stock runs from one save; every tolerance must hold here",
      a: stock,
      b: stock,
      expect: "pass",
      covers: PROBE_FILES,
    },
    {
      id: "stock-vs-stock-30",
      says: "measure native spawn noise alongside the 30 Hz arkfix control on the same route",
      a: native,
      b: native,
      expect: "pass",
      covers: PROBE_FILES,
    },
    {
      id: "low-tick-when-empty",
      says: "the server's own -nitradotest2: an empty map drops to 3 Hz (panel default on)",
      a: { mask: 0n, idle: 0 },
      b: { mask: 0n, idle: 1 },
      expect: "pass",
      covers: [...PROBE_FILES, PANEL_CONFIG],
    },
    {
      id: "arkfix-defaults",
      says: "default arkfix bits except tick companions against stock with both capped at stock's 30 Hz",
      a: native,
      b: { ...native, mask: maskOf(sameTick, b) },
      expect: "pass",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: sameTick,
    },
    {
      // The noise floor of the arkfix side itself: two arkfix maps from one save in one wave. With
      // `stock-vs-stock-30` it measures the band `arkfix-defaults` is judged by (tools/parity/noise.ts).
      id: "arkfix-vs-arkfix-30",
      says: "noise floor of the arkfix side: the same default bits as arkfix-defaults on both sides at stock's 30 Hz",
      a: { ...native, mask: maskOf(sameTick, b) },
      b: { ...native, mask: maskOf(sameTick, b) },
      expect: "measure",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: sameTick,
    },
    {
      id: "arkfix-defaults-fast",
      says: "both at the testmap cap without tick companions, exposing differences in achieved frame rate",
      a: stock,
      b: { mask: maskOf(sameTick, b), idle: 1 },
      expect: "measure",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: sameTick,
    },
    {
      // Stage 96 (Jon 12/14: "I just wanted shit to be quicker. I didn't necessarily want shit to
      // spawn more"): live maps tick at the panel's rate, stock ARK at 30, and stock rules that
      // count frames (zone refill, stuck-in-floor) must run per world second as stock's do.
      id: "tick-vs-stock-30",
      says: `every default arkfix bit at the panel's tick rate against stock ARK at its own ${STOCK_TICK} Hz`,
      a: { ...stock, tick: STOCK_TICK },
      b: { mask: maskOf(defaults, b), idle: 1, tick: panelTickRate() },
      expect: "pass",
      covers: [...PROBE_FILES, ...ARKFIX_FILES, PANEL_CONFIG],
      bits: defaults,
    },
    {
      id: "stock-tick-vs-stock-30",
      says: `stock at the panel's tick rate against stock at ${STOCK_TICK} Hz: what frame-counted rules do at a faster tick`,
      a: { ...stock, tick: STOCK_TICK },
      b: { ...stock, tick: panelTickRate() },
      expect: "measure",
      covers: [...PROBE_FILES, PANEL_CONFIG],
    },
    {
      // Stage 105: the route's stand-in wakes wild AI, so a side whose wild dinos near the route stop
      // ticking their AI and movement must FAIL; a pass means the harness is blind to frozen dinos.
      id: "wild-frozen",
      says: "negative control: wild AI near the route stops ticking on B; the harness must fail it",
      a: stock,
      b: { ...stock, freezeWild: true },
      expect: "fail",
      covers: PROBE_FILES,
    },
    {
      id: "behavior-shortcuts",
      says: "the fixes that froze dinos and supply drops (Jon 12/13); the harness must fail them",
      a: stock,
      b: { mask: maskOf(b.shortcuts, b), idle: 1 },
      expect: "fail",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: [...b.shortcuts].sort(),
    },
    {
      // Stage 88.18: real side-by-side Stock C++ ShooterGameServer (Side A) vs Native Rust
      // ark-server (Side B) at stock 30 Hz on the exact same save copy; `expect: "measure"`
      // keeps it outside the blocking arkfix `parity gate` / `openark land` gate.
      id: "rust-vs-stock",
      says: `native Rust ark-server (Side B) against stock C++ ShooterGameServer (Side A) at ${STOCK_TICK} Hz on one save`,
      a: { mask: 0n, idle: 0, tick: STOCK_TICK, engine: "cpp" },
      b: { mask: 0n, idle: 0, tick: STOCK_TICK, engine: "rust" },
      expect: "measure",
      covers: [...PROBE_FILES, ...RUST_SERVER_FILES],
    },
  ];
  // Stage 107: a same-work speedup still measuring, on top of the defaults at one tick rate. Both
  // sides run the live maps' empty-map setting (full tick, `low_tick_when_empty` off), so the
  // empty phase runs the changed code too; one run gives the bit's own CPU, A vs B.
  for (const name of b.measuring) {
    list.push({
      id: `${name.slice(4).toLowerCase().replace(/_/g, "-")}-vs-defaults`,
      says: `arkfix ${name} on top of the defaults, against the defaults (empty map at full tick on both sides)`,
      a: { mask: maskOf(sameTick, b), idle: 0 },
      b: { mask: maskOf([...sameTick, name], b), idle: 0 },
      expect: "pass",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: [name],
    });
  }
  // Bisect halves for when arkfix-defaults fails and the culprit is a combination, not a single bit.
  const byBit = [...sameTick].sort((x, y) => b.bits.get(x)! - b.bits.get(y)!);
  const mid = Math.ceil(byBit.length / 2);
  for (const [id, half] of [
    ["arkfix-defaults-lo", byBit.slice(0, mid)],
    ["arkfix-defaults-hi", byBit.slice(mid)],
  ] as const) {
    list.push({
      id,
      says: `default bits ${half[0]}..${half.at(-1)} together (bisect half of arkfix-defaults)`,
      a: native,
      b: { ...native, mask: maskOf(half, b) },
      expect: "measure",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: half,
    });
  }
  const waves = defaults.filter((n) => n.startsWith("BIT_WAVE"));
  if (waves.length) {
    list.push({
      id: "arkfix-waves",
      says: "the WAVE-family default bits together (bisect half of arkfix-defaults)",
      a: stock,
      b: { mask: maskOf(waves, b), idle: 1 },
      expect: "measure",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: waves,
    });
  }
  for (const [name, bit] of [...b.bits].sort((x, y) => x[1] - y[1])) {
    list.push({
      id: `arkfix-${name.slice(4).toLowerCase().replace(/_/g, "-")}`,
      says: `arkfix ${name} (bit ${bit}) alone against all fixes off`,
      a: stock,
      b: { mask: 1n << BigInt(bit), idle: 1 },
      expect: b.shortcuts.includes(name) ? "fail" : "measure",
      covers: [...PROBE_FILES, ...ARKFIX_FILES],
      bits: [name],
    });
  }
  return list;
}

/** `arkfix-mask-<hex>`: any set of arkfix bits against stock, for bisecting a failing set in one parallel run. */
export function maskCase(id: string, b = arkfixBits()): Case | undefined {
  const m = /^arkfix-mask-([0-9a-f]+)$/.exec(id);
  if (!m) return undefined;
  const mask = BigInt(`0x${m[1]}`);
  const bits = [...b.bits].filter(([, n]) => (mask >> BigInt(n)) & 1n).sort((x, y) => x[1] - y[1]).map(([n]) => n);
  if (maskOf(bits, b) !== mask) throw new Error(`${id}: mask names bits arkfix does not define`);
  return { id, says: `arkfix ${bits.join(" ")} against all fixes off`, a: { mask: 0n, idle: 1 }, b: { mask, idle: 1 }, expect: "measure", covers: [...PROBE_FILES, ...ARKFIX_FILES], bits };
}

export function findCase(id: string): Case {
  const c = cases().find((x) => x.id === id) ?? maskCase(id);
  if (!c) throw new Error(`no parity case '${id}' (openark parity list)`);
  return c;
}

export const hex = (m: bigint) => m.toString(16);
