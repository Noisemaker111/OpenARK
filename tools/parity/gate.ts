// The parity gate: no performance change is on by default unless a recorded A/B run showed the world
// behaving like stock. `bun tools/check.ts` runs it (a default with no passing record fails; a record
// whose code changed since is a warning), `openark app-release` runs it with --release (stale fails too).
import { type Case, clientOpts, defaultArkfixBits, findCase, lowTickDefault, panelTickRate, STOCK_TICK, sameTickBits } from "./cases.ts";
import { recordExercised } from "./floor.ts";
import { codeHash, type Ledger, latest, readLedger } from "./ledger.ts";

/** `rerun`: cases `openark land` runs because their record is missing, failed or stale. */
/** Set by `openark land` for the check it runs beside its parity proof. */
export const PARITY_PENDING_ENV = "OPENARK_PARITY_PENDING";
export interface GateResult { errors: string[]; warnings: string[]; ok: string[]; rerun: string[] }

const same = (a: string[] = [], b: string[] = []) => a.length === b.length && [...a].sort().every((x, i) => x === [...b].sort()[i]);

/** `pending`: cases `openark land` is running right now (its check runs beside them and land
 *  re-checks the gate once their records are written), so check.ts only warns about them. */
export function parityGate(release: boolean, l: Ledger = readLedger(), pending: ReadonlySet<string> = new Set()): GateResult {
  const r: GateResult = { errors: [], warnings: [], ok: [], rerun: [] };
  const need = (c: Case, why: string, match: (bits?: string[]) => boolean = () => true) => {
    if (pending.has(c.id)) {
      r.warnings.push(`${c.id}: ${why}; openark land is running it now`);
      return;
    }
    const rec = latest(l, c.id, (x) => x.pass && match(x.bits) && x.a.tick === c.a.tick && x.b.tick === c.b.tick);
    if (!rec) {
      r.rerun.push(c.id);
      const last = latest(l, c.id, (x) => match(x.bits));
      r.errors.push(`${c.id}: ${why}, and no passing parity record${last ? ` (last run ${last.at} failed: ${[...last.problems, ...last.failed.map((m) => `${m.phase} ${m.metric}`)].slice(0, 4).join(", ")})` : ""}. Prove it: openark parity run ${c.id}`);
      return;
    }
    // Each record is compared in the hash version it was written with.
    const now = codeHash(c.covers, rec.hash_v ?? 1);
    if (rec.code_hash !== now) {
      r.rerun.push(c.id);
      (release ? r.errors : r.warnings).push(`${c.id}: passed ${rec.at} on code ${rec.code_hash}; its files changed since (now ${now}). Re-run: openark parity run ${c.id}`);
    } else r.ok.push(`${c.id}: passed ${rec.at} (${rec.code_hash})`);
    if (recordExercised(rec) === false) r.warnings.push(`${c.id}: the passing record's route moved no dinos (E21, tools/parity/floor.ts): it proves nothing about movement, speed or AI throttles`);
  };

  // An INVALID run (different worlds, a route that moved nothing) says nothing about the tolerances.
  const calib = latest(l, "stock-vs-stock", (x) => !x.problems.length);
  if (!calib) r.rerun.push("stock-vs-stock");
  if (!calib) {
    if (!pending.has("stock-vs-stock")) r.errors.push("stock-vs-stock: the tolerances were never checked against two stock runs. Run: openark parity run stock-vs-stock");
  } else if (!calib.pass) r.errors.push(`stock-vs-stock failed ${calib.at}: the tolerances are tighter than stock's own noise (tools/parity/diff.ts TOLERANCE)`);
  const blind = latest(l, "behavior-shortcuts");
  if (blind?.pass) r.errors.push(`behavior-shortcuts passed ${blind.at}: the harness can't see frozen dinos or supply drops, so no record can be trusted`);
  const frozen = latest(l, "wild-frozen");
  if (frozen?.pass) r.errors.push(`wild-frozen passed ${frozen.at}: the route's stand-in no longer wakes wild AI, so no record says anything about dinos`);

  const bits = defaultArkfixBits();
  const sameTick = sameTickBits();
  need(findCase("arkfix-defaults"), `${sameTick.length} arkfix bits are on by default (judged at one tick)`, (b) => same(b, sameTick));
  if (lowTickDefault()) need(findCase("low-tick-when-empty"), "panel maps launch with low_tick_when_empty on");
  // A faster tick than stock is itself a change: stock rules that count frames must still run per
  // world second as stock's do at 30 (Stage 96).
  const tick = panelTickRate();
  if (tick !== STOCK_TICK) need(findCase("tick-vs-stock-30"), `panel maps tick at ${tick} Hz, stock ARK at ${STOCK_TICK}`, (b) => same(b, bits));

  const unproven = new Set(l.client_opts_unproven.opts);
  // Feature opts (a wheel, chat, hit agreement) change the game on purpose: a stock A/B can't prove
  // them equal, so only perf opts (the same game, faster) need a record (OptKind in the registry).
  const perf = clientOpts().filter((o) => o.kind === "perf");
  const fresh = perf.filter((o) => o.on && !unproven.has(o.id));
  for (const o of fresh) r.errors.push(`client opt '${o.id}' is on by default with no parity record (the client view check comes first; ark-render/crates/ark-render/src/opt_registry.rs)`);
  const stillUnproven = perf.filter((o) => o.on && unproven.has(o.id)).map((o) => o.id);
  if (stillUnproven.length) r.warnings.push(`${stillUnproven.length} client opts on by default from before the gate, not yet A/B'd on a client: ${stillUnproven.join(", ")}`);
  return r;
}

export function gateText(g: GateResult): string {
  return [...g.ok.map((s) => `parity ok   ${s}`), ...g.warnings.map((s) => `parity warn ${s}`), ...g.errors.map((s) => `parity FAIL ${s}`)].join("\n");
}

if (import.meta.main) {
  const g = parityGate(process.argv.includes("--release"), readLedger(), new Set((process.env[PARITY_PENDING_ENV] ?? "").split(",").filter(Boolean)));
  console.log(gateText(g));
  process.exit(g.errors.length ? 1 : 0);
}
