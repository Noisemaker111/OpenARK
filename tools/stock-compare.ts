// Recorded stock vs Rust. Raw captures are decoded by the same build before comparison.
// A packet replay can fail at a session challenge. Never infer playability from sent input.
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { verifiedClonePort } from "./accept/identity.ts";

const root = resolve(import.meta.dir, "..");
const usage = "openark stock-compare --stock <trace.jsonl> (--rust <trace.jsonl> | --replay 127.0.0.1:<clone-query-port>) [--out <directory>]";
type Event = { t_ms: number; dir: string; kind: string; name?: string; class?: string; target?: string; guid?: number; actor_guid?: number; actor?: string; args?: unknown; props?: Record<string, unknown>; hex?: string };
type Difference = { kind: string; dir: string; name: string; identity: string };
type Trace = ReturnType<typeof inspectTrace>;

export function inspectTrace(text: string) {
  const inputs: string[] = [];
  const requests: number[] = [];
  const responses: string[] = [];
  const changes = new Map<string, { value: string; ms: number }[]>();
  const ids = new Map<number, string>();
  const seen = new Map<string, number>();
  let start: number | undefined;
  let datagrams = 0, sends = 0, spawns = 0, fields = 0, replies = 0, unknown = 0;
  let firstSpawnMs: number | undefined;
  const actions = new Map<string, number>();
  for (const [line, raw] of text.split("\n").entries()) {
    if (!raw.trim()) continue;
    const e: Event = JSON.parse(raw);
    if (!e || !Number.isSafeInteger(e.t_ms) || !["C2S", "S2C"].includes(e.dir) || !e.kind)
      throw Error("Invalid trace event at line " + (line + 1));
    start ??= e.t_ms;
    const ms = e.t_ms - start;
    if (e.kind === "datagram") {
      if (!e.hex || !/^(?:[0-9a-f]{2})+$/i.test(e.hex)) throw Error("Invalid packet at line " + (line + 1));
      datagrams++;
      if (e.dir === "C2S") sends++;
    }
    if (e.kind === "raw_undecoded") unknown++;
    if (e.kind === "rpc" && e.dir === "C2S" && e.name) {
      requests.push(line);
      inputs.push(JSON.stringify([ids.get(e.guid ?? -1) ?? e.target, e.name, e.args]));
      actions.set(e.name, (actions.get(e.name) ?? 0) + 1);
    }
    if (e.dir !== "S2C") continue;
    if (e.kind === "spawn") {
      spawns++;
      firstSpawnMs ??= ms;
      if (e.guid !== undefined && e.class) {
        const i = seen.get(e.class) ?? 0;
        ids.set(e.guid, e.class + "#" + i);
        seen.set(e.class, i + 1);
      }
    }
    if (e.kind === "subobject" && e.guid !== undefined) {
      if (e.name === "deleted") ids.delete(e.guid);
      else {
        const parent = ids.get(e.actor_guid ?? -1) ?? e.actor ?? "UnknownActor";
        ids.set(e.guid, parent + "/" + (e.name ?? e.target?.split("/").at(-1) ?? e.class));
      }
    }
    if (e.kind === "rpc" && e.name) {
      replies++;
      responses.push(JSON.stringify([ids.get(e.guid ?? -1) ?? e.target, e.name, e.args]));
    }
    if (e.kind !== "props" || !e.props) continue;
    for (const [name, value] of Object.entries(e.props)) {
      fields++;
      const key = [ids.get(e.guid ?? -1) ?? e.target ?? e.class, name].join(".");
      const seq = changes.get(key) ?? [];
      const v = JSON.stringify(value);
      if (seq.at(-1)?.value !== v) seq.push({ value: v, ms });
      changes.set(key, seq);
    }
  }
  return { inputs, requests, responses, changes, coverage: { datagrams, sends, spawns, firstSpawnMs, fields, replies, unknown, actions: Object.fromEntries(actions) } };
}

// Stop before the first different player request. A later state change could be
// caused by that input, so keep it out of the common-input comparison.
export function prefix(text: string, trace: Trace, count: number) {
  return text.split("\n").slice(0, trace.requests[count]).join("\n");
}

export function compareEvidence(stock: Trace, rust: Trace, differences: Difference[]) {
  const gaps: string[] = [];
  for (const [side, t] of [["stock", stock], ["rust", rust]] as const) {
    if (!t.coverage.spawns || !t.coverage.fields) gaps.push(side + ": no replicated world");
    if (!t.inputs.length) gaps.push(side + ": no decoded player requests");
    if (t.coverage.unknown) gaps.push(side + ": " + t.coverage.unknown + " undecoded events");
  }
  let index: number | undefined;
  for (let i = 0; i < Math.max(stock.inputs.length, rust.inputs.length); i++) {
    if (stock.inputs[i] !== rust.inputs[i]) { index = i; break; }
  }
  const actionAt = (t: Trace, i: number) => t.inputs[i] ? JSON.parse(t.inputs[i]!)[1] : null;
  const firstInputMismatch = index === undefined ? null : { index, stock: actionAt(stock, index), rust: actionAt(rust, index) };
  if (firstInputMismatch) gaps.push("player requests differ in order, target or arguments");
  const transitions = [];
  for (const field of new Set([...stock.changes.keys(), ...rust.changes.keys()])) {
    const a = stock.changes.get(field) ?? [], b = rust.changes.get(field) ?? [];
    let i = 0;
    while (i < a.length && a[i]?.value === b[i]?.value) i++;
    if (i < a.length || i < b.length) transitions.push({ field, index: i, stock: a[i] ?? null, rust: b[i] ?? null });
  }
  const groups = new Map<string, number>();
  for (const d of differences) {
    const key = [d.dir, d.kind, d.name].join(" ");
    groups.set(key, (groups.get(key) ?? 0) + 1);
  }
  let firstResponseMismatch = null;
  for (let i = 0; i < Math.max(stock.responses.length, rust.responses.length); i++) {
    if (stock.responses[i] !== rust.responses[i]) {
      const name = (t: Trace) => t.responses[i] ? JSON.parse(t.responses[i]!)[1] : null;
      firstResponseMismatch = { index: i, stock: name(stock), rust: name(rust) };
      break;
    }
  }
  const status = gaps.length ? "inconclusive" : differences.length || transitions.length || firstResponseMismatch ? "different" : "observed-match";
  return { status, gaps, firstInputMismatch, firstResponseMismatch, stock: stock.coverage, rust: rust.coverage,
    groups: Object.fromEntries([...groups].sort((a,b) => b[1] - a[1])), transitions, differences };
}

export function main(args: string[]) {
  if (args.includes("--help")) { console.log(usage); return 0; }
  const opts = new Map<string, string>();
  for (let i = 0; i < args.length; i += 2) {
    const k = args[i]!, v = args[i+1];
    if (!["--stock", "--rust", "--replay", "--out"].includes(k) || opts.has(k) || !v || v.startsWith("--")) throw Error(usage);
    opts.set(k, v);
  }
  const stockPath = opts.get("--stock"), candidate = opts.get("--rust"), replay = opts.get("--replay");
  if (!stockPath || !!candidate === !!replay) throw Error(usage);
  const base = resolve(root, opts.get("--out") ?? "target/stock-compare");
  mkdirSync(base, { recursive: true });
  const dir = mkdtempSync(join(base, "run-"));
  console.log("Evidence directory", dir);
  const times: Record<string, number> = {};
  let replayStop: string | undefined;
  function run(stage: string, cmd: string[], allowDiff = false) {
    const start = performance.now();
    const p = Bun.spawnSync(cmd, {cwd: root, stdout: "pipe", stderr: "pipe"});
    times[stage] = Math.round(performance.now() - start);
    if (stage === "replay" && p.exitCode === 1 && p.stderr.toString().startsWith("replay: input mismatch at ")) {
      replayStop = p.stderr.toString().trim();
      console.error(replayStop);
    } else if (p.exitCode !== 0 && !(allowDiff && p.exitCode === 1)) throw Error(stage + " failed " + p.stderr.toString().trim());
    return p.stdout.toString();
  }
  const windows = process.platform === "win32";
  const tool = join(root, "target", "fast", windows ? "ark-wire-tool.exe" : "ark-wire-tool");
  run("build", [windows ? "cargo.exe" : "cargo", "build", "--manifest-path", "games/evolved/ark-server-net/Cargo.toml", "--profile", "fast", "--bin", "ark-wire-tool", "--target-dir", join(root, "target")]);
  function load(path: string, side: string) {
    const trace = inspectTrace(readFileSync(path, "utf8"));
    if (!trace.coverage.datagrams) return { path, trace };
    const decoded = join(dir, side + ".decoded.jsonl");
    run(side, [tool, "redecode", "--in", resolve(path), "--out", decoded]);
    const parsed = inspectTrace(readFileSync(decoded, "utf8"));
    parsed.coverage.datagrams = trace.coverage.datagrams;
    parsed.coverage.sends = trace.coverage.sends;
    return { path: decoded, trace: parsed };
  }
  const stock = load(resolve(root, stockPath), "stock");
  let rustPath = candidate;
  if (replay) {
    if (!stock.trace.coverage.sends) throw Error("Replay needs a raw stock recording with C2S datagrams. For decoded files use --rust.");
    const port = verifiedClonePort(replay);
    rustPath = join(dir, "replay.wire.jsonl");
    run("replay", [tool, "replay", "--trace", resolve(root, stockPath), "--server", "127.0.0.1:" + port, "--out", rustPath]);
  }
  const rust = load(resolve(root, rustPath!), "rust");
  const diff = JSON.parse(run("diff", [tool, "diff", "--stock", resolve(stock.path), "--rust", resolve(rust.path), "--json"], true));
  const result = compareEvidence(stock.trace, rust.trace, diff.divergences);
  if (replayStop) {
    result.status = "inconclusive";
    result.gaps.unshift(replayStop);
  }
  let commonInputDiff;
  if (result.firstInputMismatch) {
    const count = result.firstInputMismatch.index;
    const cut = (side: string, source: typeof stock) => {
      const path = join(dir, side + ".prefix.jsonl");
      writeFileSync(path, prefix(readFileSync(source.path, "utf8"), source.trace, count));
      return path;
    };
    const before = JSON.parse(run("prefix", [tool, "diff", "--stock", cut("stock", stock), "--rust", cut("rust", rust), "--json"], true));
    commonInputDiff = { matchedRequests: count, ...before };
    console.log("Before requests diverged:", count, "matching requests,", before.divergences.length, "semantic differences");
  }
  writeFileSync(join(dir, "report.json"), JSON.stringify({ ...result, commonInputDiff, timesMs: times }, null, 2));
  console.log(result.status, diff.divergences.length, "semantic differences,", result.transitions.length, "field histories differ");
  for (const gap of result.gaps) console.log("  " + gap);
  for (const [key,n] of Object.entries(result.groups).slice(0, 10)) console.log(" ", n, key);
  console.log("Stage times (ms)", times);
  return result.status === "observed-match" ? 0 : result.status === "different" ? 1 : 2;
}

if (import.meta.main) {
  try { process.exit(main(process.argv.slice(2))); }
  catch (e) { console.error((e as Error).message); process.exitCode = 2; }
}
