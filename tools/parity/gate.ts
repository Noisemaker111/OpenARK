// The parity gate: no performance change is on by default unless a recorded A/B run showed the world
// behaving like stock. It never blocks landing: `bun tools/check.ts` runs it after a slice lands (door's
// `after`; a default with no passing record fails and opens an issue, a record whose code changed since is
// a warning), and `openark app-release` runs it with --release before shipping (stale fails too).
import { type Case, clientOpts, defaultArkfixBits, findCase, lowTickDefault, panelTickRate, STOCK_TICK, sameTickBits } from "./cases.ts";
import { recordExercised } from "./floor.ts";
import { codeHash, type Ledger, latest, readLedger } from "./ledger.ts";

/** `rerun`: cases whose record is missing, failed or stale (run them: openark parity run <case>). */
export interface GateResult { errors: string[]; warnings: string[]; ok: string[]; rerun: string[] }

const same = (a: string[] = [], b: string[] = []) => a.length === b.length && [...a].sort().every((x, i) => x === [...b].sort()[i]);

/** `server: false` judges only the client opts: a client release ships no server code, and the server's own records
 *  are about what `vps live` puts on the maps. */
export function parityGate(release: boolean, l: Ledger = readLedger(), server = true): GateResult {
  const r: GateResult = { errors: [], warnings: [], ok: [], rerun: [] };
  const need = (c: Case, why: string, match: (bits?: string[]) => boolean = () => true) => {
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

  if (server) {
    // An INVALID run (different worlds, a route that moved nothing) says nothing about the tolerances.
    const calib = latest(l, "stock-vs-stock", (x) => !x.problems.length);
    if (!calib) r.rerun.push("stock-vs-stock");
    if (!calib) {
      r.errors.push("stock-vs-stock: the tolerances were never checked against two stock runs. Run: openark parity run stock-vs-stock");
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
  }

  const unproven = new Set(l.client_opts_unproven.opts);
  // Feature opts (a wheel, chat, hit agreement) change the game on purpose: a stock A/B can't prove
  // them equal, so only perf opts (the same game, faster) need a record (OptKind in the registry).
  const perf = clientOpts().filter((o) => o.kind === "perf");
  const fresh = perf.filter((o) => o.on && !unproven.has(o.id));
  for (const o of fresh) {
    const p = l.client_opts_proven.find((x) => x.id === o.id);
    if (!p) r.errors.push(`client opt '${o.id}' is on by default with no parity record (the client view check comes first; ark-render/crates/ark-render/src/opt_registry.rs)`);
    // Unlike a server A/B this proof is about exact code, so any change to it means proving it again.
    else if (p.code_hash !== codeHash(p.covers)) r.errors.push(`client opt '${o.id}': its code changed since it was proven ${p.at} (now ${codeHash(p.covers)}). Prove it again (${p.how}), then update client_opts_proven in tools/parity/ledger.json`);
    else r.ok.push(`client opt '${o.id}': proven ${p.at} (${p.code_hash})`);
  }
  const stillUnproven = perf.filter((o) => o.on && unproven.has(o.id)).map((o) => o.id);
  if (stillUnproven.length) r.warnings.push(`${stillUnproven.length} client opts on by default from before the gate, not yet A/B'd on a client: ${stillUnproven.join(", ")}`);
  return r;
}

export function gateText(g: GateResult): string {
  return [...g.ok.map((s) => `parity ok   ${s}`), ...g.warnings.map((s) => `parity warn ${s}`), ...g.errors.map((s) => `parity FAIL ${s}`)].join("\n");
}

if (import.meta.main) {
  const g = parityGate(process.argv.includes("--release"), readLedger());
  console.log(gateText(g));
  process.exit(g.errors.length ? 1 : 0);
}
