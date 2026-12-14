// `openark parity`: A/B a performance change against stock on two testmaps booted from one save copy.
//   openark parity list                      cases and what the gate needs
//   openark parity run <case> [--map TheIsland] [--empty 60] [--route 240] [--seed 1] [--keep]
//   openark parity diff <a.jsonl> <b.jsonl>  compare two probe files
//   openark parity gate [--release]          the check.ts / app-release gate
// A run: builds this checkout's arkfix + livemods (the live build), brings up two testmaps from the
// same save (hashes must match), writes parity.req to both at once (A = stock side, B = the change),
// samples CPU and RAM at each phase edge on the probe's own rows, pulls both parity.jsonl, diffs them
// and appends the record to tools/parity/ledger.json.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { type Case, cases, findCase, hex, ROOT, type Side } from "./cases.ts";
import { compare, verdictTable } from "./diff.ts";
import { gateText, parityGate } from "./gate.ts";
import { codeHash, type Ledger, type ParityRecord, readLedger, type Resources, sideOf, writeLedger } from "./ledger.ts";
import { parseProbe } from "./probe.ts";

const OUT = resolve(ROOT, "target/parity");

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

export function requestText(run: string, s: Side, o: { empty: number; route: number; seed: number }): string {
  return `run ${run}\nmask ${hex(s.mask)}\nidle ${s.idle}\nempty_secs ${o.empty}\nroute_secs ${o.route}\nseed ${o.seed}\n`;
}

/** Bash run on the box: request both, CPU/RAM at start, route start and end (on the probe's rows), save size, both files. */
export function measureScript(names: [string, string], reqs: [string, string], o: { empty: number; route: number }): string {
  const [a, b] = names;
  return `set -u
HZ=$(getconf CLK_TCK)
pid() { cat /srv/ark/testmaps/$1/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-$1.service; }
PA=$(pid ${a}); PB=$(pid ${b})
SA=/srv/ark/testmaps/${a}/state; SB=/srv/ark/testmaps/${b}/state
snap() { for x in "A $PA" "B $PB"; do set -- $x; echo "SNAP $LBL $1 $(date +%s.%N) $(awk '{print $14+$15}' /proc/$2/stat) $(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print r" "p}' /proc/$2/smaps_rollup)"; done; }
waitrow() { timeout "$3" tail -n +1 -F "$1" 2>/dev/null | grep -q -m1 -- "$2"; }
rm -f $SA/parity.jsonl $SB/parity.jsonl
printf %s ${shQuote(reqs[0])} > $SA/.parity.req && printf %s ${shQuote(reqs[1])} > $SB/.parity.req
mv $SA/.parity.req $SA/parity.req; mv $SB/.parity.req $SB/parity.req
echo "HZ $HZ PIDS $PA $PB"
waitrow $SA/parity.jsonl '"kind":"start"' 60 && waitrow $SB/parity.jsonl '"kind":"start"' 60 || echo "NOSTART"
LBL=start snap
waitrow $SA/parity.jsonl '"phase":"route"' ${o.empty + 90} && waitrow $SB/parity.jsonl '"phase":"route"' 30 || echo "NOROUTE"
LBL=route snap
waitrow $SA/parity.jsonl '"kind":"end"' ${o.route + 90} && waitrow $SB/parity.jsonl '"kind":"end"' 30 || echo "NOEND"
LBL=end snap
for x in "A ${a}" "B ${b}"; do set -- $x; echo "SAVE $1 $(du -sb /srv/ark/server/ShooterGame/Saved/TestMap_$2 | cut -f1)"; done
echo "@@A"; cat $SA/parity.jsonl; echo "@@B"; cat $SB/parity.jsonl; echo "@@END"
`;
}

interface Snap { label: string; side: string; t: number; ticks: number; rss_kb: number; pss_kb: number }

export function parseMeasure(out: string): { hz: number; snaps: Snap[]; save: Record<string, number>; a: string; b: string; notes: string[] } {
  const hz = Number(/^HZ (\d+)/m.exec(out)?.[1] ?? 100);
  const snaps: Snap[] = [];
  for (const m of out.matchAll(/^SNAP (\w+) ([AB]) ([\d.]+) (\d+) (\d+) (\d+)$/gm)) {
    snaps.push({ label: m[1]!, side: m[2]!, t: Number(m[3]), ticks: Number(m[4]), rss_kb: Number(m[5]), pss_kb: Number(m[6]) });
  }
  const save: Record<string, number> = {};
  for (const m of out.matchAll(/^SAVE ([AB]) (\d+)$/gm)) save[m[1]!] = Number(m[2]);
  const a = out.split("@@A\n")[1]?.split("@@B\n")[0] ?? "";
  const b = out.split("@@B\n")[1]?.split("@@END")[0] ?? "";
  const notes = [...out.matchAll(/^(NOSTART|NOROUTE|NOEND)$/gm)].map((m) => m[1]!);
  return { hz, snaps, save, a, b, notes };
}

export function resources(m: ReturnType<typeof parseMeasure>, side: "A" | "B"): Resources {
  const s = (l: string) => m.snaps.find((x) => x.label === l && x.side === side);
  const cpu = (x?: Snap, y?: Snap) => (x && y && y.t > x.t ? Math.round(((y.ticks - x.ticks) / m.hz / (y.t - x.t)) * 1000) / 10 : null);
  const end = s("end");
  return {
    cpu_pct_empty: cpu(s("start"), s("route")),
    cpu_pct_route: cpu(s("route"), end),
    rss_mb: end ? Math.round(end.rss_kb / 1024) : null,
    pss_mb: end ? Math.round(end.pss_kb / 1024) : null,
    save_mb: m.save[side] !== undefined ? Math.round(m.save[side]! / 1048576) : null,
  };
}

async function ssh(cmd: string): Promise<string> {
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

async function run(c: Case, args: string[]) {
  const map = flag(args, "--map", "TheIsland");
  const o = { empty: Number(flag(args, "--empty", "60")), route: Number(flag(args, "--route", "240")), seed: Number(flag(args, "--seed", "1")) };
  const id = Date.now().toString(36).slice(-6);
  const names: [string, string] = [`par-${id}-a`, `par-${id}-b`];
  const code = codeHash(c.covers);
  console.log(`parity ${c.id}: ${c.says}\n  A mask ${hex(c.a.mask)} idle ${c.a.idle} | B mask ${hex(c.b.mask)} idle ${c.b.idle} | ${map}, ${o.empty} s empty + ${o.route} s route, seed ${o.seed}, code ${code}`);
  const build = await buildServerLibs();
  console.log(`  built ${build.compiled}: ${build.livemods}`);
  // Both sides boot with their mask in effect (ARKFIX_MASK env at preload): boot-only fixes then
  // apply from the first line, and the probe's mid-run switch only confirms it.
  const up = (n: string, s: Side) => `ark testmap up ${n} --owner parity --map ${map} --from-save ${map} --arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)} --arkfix-mask ${hex(s.mask)}`;
  const saveHash = (n: string) => `sha256sum /srv/ark/server/ShooterGame/Saved/TestMap_${n}/${map}.ark | cut -c1-64`;
  try {
    await ssh(`${up(names[0], c.a)} && ${up(names[1], c.b)}`);
    let [ha, hb] = (await ssh(`${saveHash(names[0])}; ${saveHash(names[1])}`)).trim().split(/\s+/);
    if (ha !== hb) {
      // The live map saved between the two copies: copy B again from A's save.
      await ssh(`ark testmap down ${names[1]} --purge; ${up(names[1], c.b)}`);
      [ha, hb] = (await ssh(`${saveHash(names[0])}; ${saveHash(names[1])}`)).trim().split(/\s+/);
      if (ha !== hb) throw new Error(`the two testmaps loaded different saves (${ha} vs ${hb})`);
    }
    console.log(`  testmaps ${names.join(", ")} up from one save (${ha!.slice(0, 12)}); waiting for both to be ready`);
    await ssh(`ark wait ${names[0]} ready && ark wait ${names[1]} ready`);
    const reqs: [string, string] = [requestText(`${c.id}-a`, c.a, o), requestText(`${c.id}-b`, c.b, o)];
    console.log(`  running both (${o.empty + o.route} s)`);
    const out = await ssh(measureScript(names, reqs, o));
    const m = parseMeasure(out);
    mkdirSync(OUT, { recursive: true });
    const base = resolve(OUT, `${c.id}-${id}`);
    writeFileSync(`${base}-a.jsonl`, m.a);
    writeFileSync(`${base}-b.jsonl`, m.b);
    const v = compare(parseProbe(m.a), parseProbe(m.b));
    if (m.notes.length) v.problems.push(`probe rows missing: ${m.notes.join(", ")}`), (v.pass = false);
    const rec: ParityRecord = {
      case: c.id,
      at: new Date().toISOString(),
      commit: Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd: ROOT }).stdout.toString().trim(),
      code_hash: code,
      pass: v.pass,
      expect: c.expect,
      a: sideOf(c.a),
      b: sideOf(c.b),
      ...(c.bits ? { bits: c.bits } : {}),
      map,
      save_sha256: ha!,
      seconds: { empty: o.empty, route: o.route },
      resources: { a: resources(m, "A"), b: resources(m, "B") },
      problems: v.problems,
      failed: v.metrics.filter((x) => !x.ok),
      metrics: v.metrics,
    };
    const l: Ledger = readLedger();
    l.records.push(rec);
    writeLedger(l);
    console.log(verdictTable(v));
    console.log(`  CPU % empty/route  A ${rec.resources.a.cpu_pct_empty}/${rec.resources.a.cpu_pct_route}  B ${rec.resources.b.cpu_pct_empty}/${rec.resources.b.cpu_pct_route}`);
    console.log(`  RSS MB A ${rec.resources.a.rss_mb} B ${rec.resources.b.rss_mb} | save MB A ${rec.resources.a.save_mb} B ${rec.resources.b.save_mb}`);
    console.log(`  files ${base}-{a,b}.jsonl; recorded in tools/parity/ledger.json`);
    if (c.expect !== "measure" && (c.expect === "pass") !== v.pass) console.log(`  UNEXPECTED: ${c.id} should ${c.expect}`);
  } finally {
    if (!args.includes("--keep")) await ssh(`ark testmap down ${names[0]} --purge; ark testmap down ${names[1]} --purge`).catch((e) => console.error(`testmap down: ${e}`));
  }
}

async function main(argv: string[]) {
  const [sub, ...rest] = argv;
  if (sub === "list" || !sub) {
    for (const c of cases()) console.log(`${c.id.padEnd(34)} expect ${c.expect.padEnd(7)} ${c.says}`);
    return;
  }
  if (sub === "run") return run(findCase(rest[0] ?? ""), rest.slice(1));
  if (sub === "diff") {
    const v = compare(parseProbe(readFileSync(rest[0]!, "utf8")), parseProbe(readFileSync(rest[1]!, "utf8")));
    console.log(verdictTable(v));
    process.exit(v.pass ? 0 : 1);
  }
  if (sub === "gate") {
    const g = parityGate(rest.includes("--release"));
    console.log(gateText(g));
    process.exit(g.errors.length ? 1 : 0);
  }
  throw new Error(`usage: openark parity list | run <case> [--map M] [--empty S] [--route S] [--seed N] [--keep] | diff <a> <b> | gate [--release]`);
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}
