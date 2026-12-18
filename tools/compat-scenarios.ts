// compat-scenarios.ts — ASE stock-vs-Rust compatibility scenario library.
//
// Maps each player outcome (join, inventory, building, combat/taming, riding,
// save/reload, transfer) to (a) existing automated tests that run bounded on
// this PC and (b) the recorded proof a stock-compare capture must carry
// before anyone may call that outcome proven. A passing unit/integration
// test is NOT recorded proof, and a wire capture with gaps is never upgraded
// to a match: evaluation follows tools/stock-compare.ts semantics
// (observed-match only when there are no gaps, no relevant differences and
// the required decoded actions are present on BOTH sides).
//
//   bun tools/compat-scenarios.ts list
//   bun tools/compat-scenarios.ts show <scenario-id>
//   bun tools/compat-scenarios.ts capture <report.json> [--json]
//   bun tools/compat-scenarios.ts run [<scenario-id>...] [--json]
//
// `capture` reads a report.json produced by `openark stock-compare` at
// runtime (private evidence stays under ignored target/; nothing private is
// committed). Exit codes mirror stock-compare: 0 = every evaluated scenario
// observed-match, 1 = a scenario differs, 2 = inconclusive/missing proof.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
const root = resolve(import.meta.dir, "..");

export const COMPAT_SCENARIO_IDS = [
  "join",
  "inventory",
  "building",
  "combat-taming",
  "riding",
  "save-reload",
  "transfer",
] as const;
export type CompatScenarioId = (typeof COMPAT_SCENARIO_IDS)[number];

export type CompatVerdict =
  | "observed-match"
  | "different"
  | "inconclusive"
  | "missing-proof";

export interface BoundedTest {
  label: string;
  /** argv[0] "bun" or "cargo" is resolved by the runner for this OS. */
  argv: string[];
  bounded: boolean;
}

export interface CompatScenario {
  id: CompatScenarioId;
  title: string;
  playerOutcome: string;
  /**
   * "wire-provable": a stock-compare capture can prove it when complete.
   * "not-wire-provable": a wire capture never proves it (save fidelity);
   * automated save tests plus a reload capture are the proof route.
   */
  support: "wire-provable" | "not-wire-provable";
  /** Each group is any-of regexes; every group must match a C2S action name on both sides. */
  requiredActionGroups: string[][];
  /** Regexes that must appear in the union of replicated field names (decoded traces), if any. */
  requiredFieldPatterns: string[];
  /** Regexes matched against difference/transition name+identity to scope a scenario. */
  relevantPatterns: string[];
  automatedTests: BoundedTest[];
  recordedProof: string[];
  liveRoute?: string;
  unsupportedNote?: string;
}

const bunTest = (path: string, label: string): BoundedTest => ({
  label,
  argv: ["bun", "test", path],
  bounded: true,
});
const cargoTest = (manifest: string, label: string, ...rest: string[]): BoundedTest => ({
  label,
  argv: ["cargo", "test", "--manifest-path", manifest, "--profile", "fast", ...rest],
  bounded: true,
});
const NET = "games/evolved/ark-server-net/Cargo.toml";
const SERVER = "games/evolved/ark-server/Cargo.toml";
const GAMEPLAY = "games/evolved/ark-gameplay/Cargo.toml";

export const COMPAT_SCENARIOS: readonly CompatScenario[] = [
  {
    id: "join",
    title: "Join and first replication",
    playerOutcome:
      "A stock ASE client connects, possesses its pawn, and receives the world (spawns, HUD, player state) identically from stock and Rust servers.",
    support: "wire-provable",
    requiredActionGroups: [
      ["^ServerReceivedPlayerControllerAck$", "^ServerAcknowledgePossession$"],
      ["^ServerMove$", "^ServerMoveDual$"],
    ],
    requiredFieldPatterns: [],
    relevantPatterns: ["ClientSetHUD", "ClientRestart", "ClientSetViewTarget", "PlayerController", "UniqueID"],
    automatedTests: [
      bunTest("tools/stock-compare.test.ts", "stock-compare evidence verdicts (match cannot hide gaps)"),
      cargoTest(NET, "post-join full sequence cross-decodes in ark-net and net-diff", "--test", "post_join_replication", "post_join_full_sequence_cross_decodes_cleanly_in_ark_net_and_net_diff"),
      cargoTest(NET, "end-to-end handshake, replication, RPCs and packet-loss recovery", "--test", "end_to_end", "end_to_end_handshake_replication_rpcs_and_packet_loss_recovery"),
    ],
    recordedProof: [
      "report.status is observed-match with gaps [] on both sides (any undecoded event makes it inconclusive)",
      "receipt.complete is true: the Rust server received every sent request exactly once, in order, from one peer",
      "decodedRequests > 0 and spawns/fields > 0 on both sides; matchingPrefix covers the required join actions",
      "no firstResponseMismatch (e.g. HUD/possession order) and zero join-relevant differences",
    ],
    liveRoute: "bun tools/play-proof.ts <host:qport> --scenario basic, or openark stock-compare --clone <backup.ark>",
  },
  {
    id: "inventory",
    title: "Inventory open, items and use",
    playerOutcome:
      "Opening own/remote inventory, listing items, using and equipping items replicates the same item identities and fields from stock and Rust.",
    support: "wire-provable",
    requiredActionGroups: [
      ["^ServerRequestActorItems$"],
      ["^ServerSetViewingInventory$", "^ServerRequestInventoryUseItem$"],
    ],
    requiredFieldPatterns: [],
    relevantPatterns: ["ClientAddActorItem", "ClientRemoveActorItem", "ClientStartReceivingActorItems", "CurrentItemCount", "Inventory"],
    automatedTests: [
      cargoTest(GAMEPLAY, "remote inventory transfer partial/filtered (inventory_full_parity)", "--test", "inventory_full_parity", "transfer_to_from_remote_partial_and_filtered"),
      cargoTest(SERVER, "RPC transfer-all-out emits item-removed for an emptied stack", "--lib", "rpc_transfer_all_out_emits_item_removed_for_emptied_stack"),
      bunTest("tools/stock-compare.test.ts", "transient inventory field changes cannot cancel out"),
    ],
    recordedProof: [
      "ServerRequestActorItems (and viewing/use actions) decoded on both sides, not just sent",
      "itemEvidence has no different.* entries and no rustOnly/stockOnly items beyond explained identity noise",
      "zero ClientAddActorItem/ItemCount differences and zero inventory field-history transitions",
      "no CustomItemDatas (or other) decoder gaps: gaps [] makes inventory claims inconclusive until decoded",
    ],
    liveRoute: "bun tools/play-proof.ts <host:qport> --scenario full-play (own + remote inventory gates)",
  },
  {
    id: "building",
    title: "Building placement and structure replication",
    playerOutcome:
      "Placing a structure consumes the item, spawns the structure with stable StructureID/links, and replicates it identically; rejected placements change nothing.",
    support: "wire-provable",
    requiredActionGroups: [["^ServerRequestPlaceStructure$"]],
    requiredFieldPatterns: [],
    relevantPatterns: ["StructureID", "LinkedStructuresID", "PlacedOnFloorStructure", "Structure"],
    automatedTests: [
      cargoTest(GAMEPLAY, "structure snapping, support, cascade and decay (gameplay_suite)", "--test", "gameplay_suite", "structures_tribes_snapping_support_cascade_and_decay"),
      cargoTest(SERVER, "place/PIN/unlock/turret-config RPC flow", "--lib", "place_pin_unlock_and_turret_config_flow"),
      cargoTest(SERVER, "placement validation rejects enemy radius/unsupported wall without consuming the item", "--lib", "placement_validation_rejects_enemy_radius_and_unsupported_wall_without_consuming_item"),
    ],
    recordedProof: [
      "a scripted placement is in the capture: ServerRequestPlaceStructure decoded on both sides (initial world spawns alone do not prove placing)",
      "the placed structure's StructureID and LinkedStructuresID resolve to the same neighbours on both sides (shared-site ambiguity resolved)",
      "zero structure-relevant differences/transitions and gaps [] (a missing RepLayout for the placed class is inconclusive, not a pass)",
    ],
    liveRoute: "openark sim run structure-stack --testmap <name> --json covers stacking on stock; the Rust placement flow is the cargo tests above",
    unsupportedNote:
      "The recorded run-bWyLH7 capture contains only the pre-existing world, no placement request, so building is missing-proof there regardless of unit-test results.",
  },
  {
    id: "combat-taming",
    title: "Combat fire and taming feed",
    playerOutcome:
      "Firing a weapon (start/stop, ammo, durability) and knocking out/feeding a wild dino progress torpor/affinity and tame identically.",
    support: "wire-provable",
    requiredActionGroups: [
      ["^ServerStartFire$", "^ServerStartAltFire$"],
      ["^ServerStopFire$", "^ServerStopAltFire$"],
    ],
    requiredFieldPatterns: ["Torpor|Taming|tamed"],
    relevantPatterns: ["ClientPlayAnimation", "ReplicatedCurrentHealth", "ReplicatedMaxTorpor", "Torpor", "Tamed"],
    automatedTests: [
      cargoTest(GAMEPLAY, "hitscan pellets, ammo, reload and durability (combat_full_parity)", "--test", "combat_full_parity", "hitscan_pellets_ammo_reload_and_durability"),
      cargoTest(GAMEPLAY, "passive taming cooldown/proximity/damage reset (dinos_breeding_cluster_parity)", "--test", "dinos_breeding_cluster_parity", "passive_taming_respects_cooldown_proximity_and_damage_reset"),
      cargoTest(SERVER, "tranq crossbow knockout, feed, tame, saddle, mount, ride, dismount e2e", "--test", "survival_loop_craft_build_e2e", "tranq_crossbow_knockout_feed_tame_saddle_mount_ride_dismount_e2e"),
    ],
    recordedProof: [
      "ServerStartFire/Mount-of-fire decoded on both sides (ServerStopFire alone proves only releasing a trigger)",
      "taming evidence in the same capture: torpor/health replicated-field histories match through knockout and feeding, ending tamed on both sides",
      "zero combat/taming-relevant differences and gaps [] (undecoded weapon/dino RPCs make it inconclusive)",
    ],
    liveRoute: "openark sim run tame-orders --testmap <name> --json (stock orders); Rust knockout-to-tame is the survival_loop e2e above",
    unsupportedNote:
      "No StartFire and no taming feed appear in run-bWyLH7, so combat/taming is missing-proof there even though the Rust logic tests pass.",
  },
  {
    id: "riding",
    title: "Mount, ride and dismount",
    playerOutcome:
      "Mounting a tamed dino sets Rider/MountedDino, seated movement replicates, and dismount clears it — identical on stock and Rust.",
    support: "wire-provable",
    requiredActionGroups: [],
    requiredFieldPatterns: ["^Rider$", "^MountedDino$"],
    relevantPatterns: ["Rider", "MountedDino", "AttachParent", "Seated"],
    automatedTests: [
      cargoTest(SERVER, "mount rules: tamed+saddle rides, wild/grappled refused", "--lib", "rides_tamed_with_saddle"),
      cargoTest(SERVER, "tranq-to-tame-to-mount-to-ride-to-dismount e2e", "--test", "survival_loop_craft_build_e2e", "tranq_crossbow_knockout_feed_tame_saddle_mount_ride_dismount_e2e"),
      bunTest("tools/play-proof.test.ts", "play-proof pure gates (mounted/riding state parsing)"),
    ],
    recordedProof: [
      "decoded traces show Rider and MountedDino replicated fields (mount is a Use action; there is no single mount RPC to look for)",
      "Rider/MountedDino histories match through mount, seated movement and dismount on both sides",
      "report.json alone cannot prove this: equal fields leave no transition, so the evaluator needs decoded-trace field names (--fields-from)",
    ],
    liveRoute: "bun tools/play-proof.ts <host:qport> --scenario full-play (mount/dismount gates against a tamed dino)",
    unsupportedNote:
      "Without decoded-trace fields or mount actions in the capture, riding stays missing-proof; a passing mount-rules unit test is not recorded proof.",
  },
  {
    id: "save-reload",
    title: "Save fidelity and reload",
    playerOutcome:
      "A world save written by one engine reloads in the other (and in itself) without losing actors, items, dinos, structures or player state.",
    support: "not-wire-provable",
    requiredActionGroups: [],
    requiredFieldPatterns: [],
    relevantPatterns: [],
    automatedTests: [
      cargoTest("games/evolved/ark-save/Cargo.toml", "synthetic save write/read gives the same save and bytes", "--lib", "write_then_read_gives_the_same_save_and_bytes"),
      cargoTest("games/evolved/ark-world/Cargo.toml", "unticked save roundtrip byte-identical, ticked shows exact diff", "--test", "world_runtime", "save_roundtrip_unticked_byte_identical_and_ticked_shows_exact_diff"),
      cargoTest(SERVER, "real-save lossless roundtrip when the save fixture is present", "--test", "save_roundtrip_e2e", "real_theisland_save_lossless_round_trip"),
    ],
    recordedProof: [
      "a wire report can NEVER prove this scenario (verdict stays missing-proof); proof is byte/field equality of save -> load -> save on the same private save",
      "the Rust e2e/test binaries above must pass on that save (synthetic ark-save test proves only the synthetic shape)",
      "post-reload join capture: after reload, join/inventory/building scenarios observed-match again against stock on the same save",
    ],
    liveRoute: "openark stock-compare --clone <backup.ark> boots the Rust server from the cloned save; compare its join capture with the stock base capture",
    unsupportedNote:
      "real_theisland_save_lossless_round_trip needs the private save fixture and may skip/fail without it; treat a skipped fixture as unsupported, never as passed.",
  },
  {
    id: "transfer",
    title: "Transfer: remote inventory and cluster",
    playerOutcome:
      "Moving items to/from a remote inventory (partial, filtered, weight-limited, no duplication) and transferring a survivor/item/dino between cluster maps arrive intact exactly once.",
    support: "wire-provable",
    requiredActionGroups: [["Transfer"]],
    requiredFieldPatterns: [],
    relevantPatterns: ["Transfer", "ClientAddActorItem", "ClientRemoveActorItem", "UploadEarliestValidTime"],
    automatedTests: [
      cargoTest(GAMEPLAY, "remote transfer partial/filtered and weight-limited (inventory_full_parity)", "--test", "inventory_full_parity", "transfer_weight_limit_partial_merge"),
      cargoTest(SERVER, "cross-map transfer e2e: two instances, survivor+item+dino, anti-dupe", "--test", "multimap_cluster_transfer_e2e", "cross_map_transfer_e2e_two_instances_survivor_item_dino_anti_dupe"),
    ],
    recordedProof: [
      "the capture script states WHICH transfer it exercised: remote-inventory Transfer* RPCs and/or cluster DownloadTransferredPlayer/Upload* RPCs, decoded on both sides",
      "item/dino counts after transfer match exactly once on both sides (no stockOnly/rustOnly, no duplicates)",
      "proving one kind (remote inventory) does not prove the other (cluster): both need their own recorded run",
    ],
    liveRoute: "play-proof full-play remote-inventory gate (remote kind); two-instance cluster transfer is the multimap e2e above",
    unsupportedNote:
      "run-bWyLH7 has no Transfer action in either decoded action list, so transfer is missing-proof there; inventory open/use actions are not transfer proof.",
  },
];

export function getScenario(id: string): CompatScenario {
  const s = COMPAT_SCENARIOS.find((x) => x.id === id);
  if (!s) throw new Error(`unknown compat scenario "${id}" (want ${COMPAT_SCENARIO_IDS.join("|")})`);
  return s;
}

// ---------------------------------------------------------------------------
// Capture evaluation (structural mirror of the stock-compare report.json)
// ---------------------------------------------------------------------------

export interface CompatCoverage {
  actions?: Record<string, number>;
  unknown?: number;
  undecodedInputs?: number;
  spawns?: number;
  fields?: number;
  decodedRequests?: number;
}

export interface CompatReportLike {
  comparison?: "stock-vs-stock" | "stock-vs-rust";
  status?: string;
  gaps?: string[];
  matchingPrefix?: number;
  firstInputMismatch?: unknown;
  firstResponseMismatch?: { index: number; stock: string | null; rust: string | null } | null;
  differences?: { dir: string; kind: string; name: string; identity: string }[];
  transitions?: { field: string }[];
  groups?: Record<string, number>;
  stock?: CompatCoverage;
  rust?: CompatCoverage;
  receipt?: { complete?: boolean } | null;
  itemEvidence?: Record<string, unknown> | null;
}

export interface CompatEvaluation {
  id: CompatScenarioId;
  verdict: CompatVerdict;
  reasons: string[];
  missingActionGroups: string[][];
  missingFieldPatterns: string[];
  relevantDifferences: number;
  relevantTransitions: number;
  gaps: string[];
}

const matchesAny = (value: string, patterns: string[]) =>
  patterns.some((p) => new RegExp(p, "i").test(value));

function itemEvidenceProblems(itemEvidence: Record<string, unknown> | null | undefined): string[] {
  if (!itemEvidence) return [];
  const out: string[] = [];
  for (const [key, value] of Object.entries(itemEvidence)) {
    if (key.startsWith("different.") && typeof value === "number" && value > 0)
      out.push(`itemEvidence ${key}=${value}`);
    if ((key === "stockOnly" || key === "rustOnly") && typeof value === "number" && value > 0)
      out.push(`itemEvidence ${key}=${value}`);
  }
  return out;
}

export function evaluateScenario(
  scenario: CompatScenario,
  report: CompatReportLike,
  opts: { fields?: string[] } = {},
): CompatEvaluation {
  const gaps = [...(report.gaps ?? [])];
  if (report.comparison === "stock-vs-stock") gaps.push("stock repeat has no Rust evidence");
  if (!report.gaps || !report.transitions || !report.differences || !report.matchingPrefix)
    gaps.push("incomplete comparison report");
  if (report.status === "inconclusive" && !gaps.length) gaps.push("source comparison is inconclusive");
  if (report.receipt?.complete === false) gaps.push("server receipt incomplete");
  const reasons: string[] = [];
  const missingActionGroups: string[][] = [];
  const missingFieldPatterns: string[] = [...scenario.requiredFieldPatterns];

  if (scenario.support === "not-wire-provable") {
    return {
      id: scenario.id,
      verdict: "missing-proof",
      reasons: [
        "a stock-compare wire report cannot prove save fidelity; use the automated save tests on the same private save plus a post-reload join capture",
      ],
      missingActionGroups,
      missingFieldPatterns,
      relevantDifferences: 0,
      relevantTransitions: 0,
      gaps,
    };
  }

  for (const group of scenario.requiredActionGroups) {
    const okOn = (cov: CompatCoverage | undefined) =>
      !!cov?.actions && Object.entries(cov.actions).some(([a, count]) => count > 0 && matchesAny(a, group));
    if (!okOn(report.stock) || !okOn(report.rust)) missingActionGroups.push(group);
  }
  if (missingActionGroups.length)
    reasons.push(
      "required decoded actions absent on stock and/or rust: " +
        missingActionGroups.map((g) => g.join(" | ")).join("; "),
    );

  // Required replicated fields can only be confirmed from decoded traces.
  const fieldUniverse = new Set<string>([
    ...(opts.fields ?? []),
    ...(report.transitions ?? []).map((t) => t.field.split(".").at(-1) ?? t.field),
  ]);
  if (scenario.requiredFieldPatterns.length) {
    const stillMissing = scenario.requiredFieldPatterns.filter(
      (p) => ![...fieldUniverse].some((f) => new RegExp(p, "i").test(f)),
    );
    missingFieldPatterns.length = 0;
    missingFieldPatterns.push(...stillMissing);
    if (stillMissing.length)
      reasons.push(
        "required replicated fields not evidenced (supply decoded traces via --fields-from): " +
          stillMissing.join(", "),
      );
  }

  const scoped = (text: string) =>
    !scenario.relevantPatterns.length || matchesAny(text, scenario.relevantPatterns);
  const relevantDifferences = (report.differences ?? []).filter((d) =>
    scoped(`${d.dir} ${d.kind} ${d.name} ${d.identity}`),
  ).length;
  const relevantTransitions = (report.transitions ?? []).filter((t) => {
    const fieldName = t.field.split(".").at(-1) ?? t.field;
    return scoped(t.field) || scoped(fieldName);
  }).length;
  const itemProblems = scenario.id === "inventory" ? itemEvidenceProblems(report.itemEvidence) : [];
  if (itemProblems.length) reasons.push("inventory item evidence differs: " + itemProblems.join(", "));

  if (missingActionGroups.length || missingFieldPatterns.length) {
    return { id: scenario.id, verdict: "missing-proof", reasons, missingActionGroups, missingFieldPatterns, relevantDifferences, relevantTransitions, gaps };
  }
  if (gaps.length) {
    return {
      id: scenario.id,
      verdict: "inconclusive",
      reasons: [...reasons, "capture gaps prevent any match claim: " + gaps.join("; ")],
      missingActionGroups,
      missingFieldPatterns,
      relevantDifferences,
      relevantTransitions,
      gaps,
    };
  }
  const joinResponseBad =
    scenario.id === "join" && !!report.firstResponseMismatch;
  if (report.firstInputMismatch)
    reasons.push("player requests diverge before this scenario completes");
  if (joinResponseBad)
    reasons.push(
      `first server response differs at index ${report.firstResponseMismatch!.index} (stock ${report.firstResponseMismatch!.stock}, rust ${report.firstResponseMismatch!.rust})`,
    );
  if (relevantDifferences || relevantTransitions || itemProblems.length || joinResponseBad || report.firstInputMismatch) {
    reasons.push(
      `${relevantDifferences} relevant differences, ${relevantTransitions} relevant field histories differ`,
    );
    return { id: scenario.id, verdict: "different", reasons, missingActionGroups, missingFieldPatterns, relevantDifferences, relevantTransitions, gaps };
  }
  reasons.push("required actions decoded on both sides, no gaps, no relevant differences");
  return { id: scenario.id, verdict: "observed-match", reasons, missingActionGroups, missingFieldPatterns, relevantDifferences, relevantTransitions, gaps };
}

export function evaluateCapture(
  report: CompatReportLike,
  opts: { fields?: string[]; ids?: CompatScenarioId[] } = {},
): CompatEvaluation[] {
  const scenarios = opts.ids?.length
    ? opts.ids.map(getScenario)
    : [...COMPAT_SCENARIOS];
  return scenarios.map((s) => evaluateScenario(s, report, opts));
}

export function overallExitCode(evaluations: CompatEvaluation[]): number {
  if (evaluations.some((e) => e.verdict === "different")) return 1;
  if (evaluations.every((e) => e.verdict === "observed-match")) return 0;
  return 2;
}

// ---------------------------------------------------------------------------
// Bounded test runner
// ---------------------------------------------------------------------------

export interface TestRunResult {
  label: string;
  argv: string[];
  exitCode: number;
  ok: boolean;
  durationMs: number;
  tail: string;
}

export type TestRunner = (
  argv: string[],
  opts: { timeoutMs: number },
) => { exitCode: number; stdout: string; stderr: string };

function defaultRunner(argv: string[], opts: { timeoutMs: number }): { exitCode: number; stdout: string; stderr: string } {
  const resolved = argv.map((a, i) => {
    if (i !== 0) return a;
    if (a === "bun") return process.execPath;
    if (a === "cargo") return process.platform === "win32" ? "cargo.exe" : "cargo";
    return a;
  });
  const r = Bun.spawnSync(resolved, {
    cwd: root,
    stdout: "pipe",
    stderr: "pipe",
    timeout: opts.timeoutMs,
  });
  return { exitCode: r.exitCode ?? 1, stdout: r.stdout.toString(), stderr: r.stderr.toString() };
}

export function runBoundedTests(
  ids: CompatScenarioId[],
  opts: { runner?: TestRunner; timeoutMs?: number; onlyBounded?: boolean } = {},
): { id: CompatScenarioId; results: TestRunResult[] }[] {
  const runner = opts.runner ?? defaultRunner;
  const timeoutMs = opts.timeoutMs ?? 600_000;
  return ids.map((id) => {
    const scenario = getScenario(id);
    const tests = scenario.automatedTests.filter((t) => !opts.onlyBounded || t.bounded);
    const results = tests.map((t) => {
      const start = performance.now();
      const r = runner(t.argv, { timeoutMs });
      const tail = (r.stdout + r.stderr).trim().split(/\r?\n/).slice(-12).join("\n");
      return {
        label: t.label,
        argv: t.argv,
        exitCode: r.exitCode,
        ok: r.exitCode === 0 && !/running 0 tests|test result: ok\. 0 passed|\b0 pass\b/.test(r.stdout + r.stderr),
        durationMs: Math.round(performance.now() - start),
        tail,
      } satisfies TestRunResult;
    });
    return { id, results };
  });
}

// ---------------------------------------------------------------------------
// CLI (also wired from tools/openark.ts by the main chat)
// ---------------------------------------------------------------------------

const USAGE =
  "openark compat-scenarios list | show <id> | capture <report.json> [--fields-from <decoded.jsonl>...] [--scenario <id>...] [--json] | run [<id>...] [--json]";

export function main(args: string[]): number {
  const json = args.includes("--json");
  const rest = args.filter((a) => a !== "--json");
  const cmd = rest[0];

  if (!cmd || cmd === "list") {
    if (json) console.log(JSON.stringify(COMPAT_SCENARIOS, null, 2));
    else
      for (const s of COMPAT_SCENARIOS)
        console.log(`${s.id.padEnd(16)} ${s.support.padEnd(18)} ${s.title} — ${s.automatedTests.length} automated test(s)`);
    return cmd ? 0 : 2;
  }

  if (cmd === "show") {
    const s = getScenario(rest[1] ?? "");
    if (json) console.log(JSON.stringify(s, null, 2));
    else {
      console.log(`${s.id}: ${s.title} [${s.support}]`);
      console.log(s.playerOutcome);
      console.log("automated tests:");
      for (const t of s.automatedTests) console.log(`  ${t.argv.join(" ")}  (${t.label})`);
      console.log("recorded proof required:");
      for (const r of s.recordedProof) console.log("  - " + r);
      if (s.unsupportedNote) console.log("unsupported/gap note: " + s.unsupportedNote);
      if (s.liveRoute) console.log("live route: " + s.liveRoute);
    }
    return 0;
  }

  if (cmd === "capture") {
    const reportPath = rest[1];
    if (!reportPath || reportPath.startsWith("--")) throw new Error(USAGE);
    const fields: string[] = [];
    const ids: CompatScenarioId[] = [];
    for (let i = 2; i < rest.length; i++) {
      if (rest[i] === "--fields-from") {
        const file = rest[++i];
        if (!file) throw new Error(USAGE);
        for (const line of readFileSync(resolve(root, file), "utf8").split("\n")) {
          if (!line.trim()) continue;
          const e = JSON.parse(line) as { props?: Record<string, unknown> };
          for (const k of Object.keys(e.props ?? {})) fields.push(k);
        }
      } else if (rest[i] === "--scenario") {
        const id = rest[++i];
        if (!id) throw new Error(USAGE);
        ids.push(getScenario(id).id);
      } else throw new Error(USAGE);
    }
    const report = JSON.parse(readFileSync(resolve(root, reportPath), "utf8")) as CompatReportLike;
    const evaluations = evaluateCapture(report, { fields, ids });
    if (json) console.log(JSON.stringify({ report: reportPath, evaluations }, null, 2));
    else {
      for (const e of evaluations) {
        console.log(`${e.id.padEnd(16)} ${e.verdict}`);
        for (const r of e.reasons) console.log("  " + r);
      }
    }
    return overallExitCode(evaluations);
  }

  if (cmd === "run") {
    const ids = rest.slice(1).map((a) => {
      if (a.startsWith("--")) throw new Error(USAGE);
      return getScenario(a).id;
    });
    const target = ids.length ? ids : [...COMPAT_SCENARIO_IDS];
    const runs = runBoundedTests(target);
    const evaluations = runs.flatMap(({ id, results }) =>
      results.map((r) => ({ id, verdict: (r.ok ? "observed-match" : "different") as CompatVerdict, label: r.label, exitCode: r.exitCode, durationMs: r.durationMs, argv: r.argv.join(" ") })),
    );
    if (json) console.log(JSON.stringify(runs, null, 2));
    else {
      for (const { id, results } of runs) {
        for (const r of results) {
          console.log(`${r.ok ? "PASS" : "FAIL"} ${id} ${r.exitCode} ${r.durationMs}ms ${r.label}`);
          if (!r.ok && r.tail) console.log(r.tail);
        }
      }
    }
    return evaluations.length && evaluations.every((e) => e.verdict === "observed-match") ? 0 : 1;
  }

  throw new Error(USAGE);
}

if (import.meta.main) {
  try {
    process.exit(main(process.argv.slice(2)));
  } catch (e) {
    console.error((e as Error).message);
    process.exitCode = 2;
  }
}
