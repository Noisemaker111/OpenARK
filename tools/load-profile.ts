#!/usr/bin/env bun
// `openark load-profile`: the ranked game-thread table for ARK's synchronous
// Browse/LoadMap/LoadGameMods loads, from the payload's load-gated sampler
// (`diag: LOAD_PROFILE` in ark-render.log, `load_profile` events in
// ark-render-diag.jsonl — see ark-render/crates/ark-render/src/diag/mod.rs).
//
//   bun tools/load-profile.ts [--win64 <dir>] [--since-minutes N] [--map <name>] [--json]
//                             [--pdb client] [--out <file>]
//   bun tools/load-profile.ts --self-test
//
// Symbolizes `0x...` leaf/inclusive rows through `openark pdb client sym` (names are
// per-RVA, cached) and classifies each row into a load stage by the PDB name, so the
// table answers "what is the 216 s actually spent on" without a human grep. Live profiles of
// normal play (`OpenARK.exe game console "arkprofile start engrams"` ... `"arkprofile stop"`,
// diag/liveprofile.rs) land here too as `live:<name>`, with their frame numbers. Read-only:
// the default log is Jon's Tiny only because that is where warm joins were recorded;
// pass --win64 for the accept rig or any other install.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export type LoadProfile = {
  label: string;
  durMs: number;
  gtSamples: number;
  rtSamples: number;
  suspendedMs: number;
  assetsOpened: number;
  bytesRead: number;
  topGt: string[];
  topGtIncl: string[];
  gtChains: string[];
  /** `LIVE_FRAMES` for a `live:<name>` profile (fps, frame percentiles, per-thread ms). */
  frames?: string;
};

/** `diag: LIVE_FRAMES live:<name> <stats>` lines -> label -> stats (the last per label wins). */
export function parseLiveFrames(logText: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const m of logText.matchAll(/diag: LIVE_FRAMES (\S+) (.*)$/gm)) out.set(m[1]!, m[2]!.trim());
  return out;
}

export function parseLoadProfiles(logText: string): LoadProfile[] {
  const out: LoadProfile[] = [];
  for (const line of logText.split(/\r?\n/)) {
    const m = line.match(/diag: LOAD_PROFILE (\S+) (\d+)ms samples=(\d+) suspended=(\d+)ms assets=(\d+) \| incl: (.*?) \| leaves: (.*)$/);
    if (!m) continue;
    const rows = (s: string) => (s.trim() ? s.split(", ").map((x) => x.trim()).filter(Boolean) : []);
    out.push({
      label: m[1]!,
      durMs: Number(m[2]),
      gtSamples: Number(m[3]),
      suspendedMs: Number(m[4]),
      assetsOpened: Number(m[5]),
      rtSamples: 0,
      bytesRead: 0,
      topGtIncl: rows(m[6]!),
      topGt: rows(m[7]!),
      gtChains: [],
    });
  }
  return out;
}

export function parseLoadProfileEvents(jsonlText: string): LoadProfile[] {
  const out: LoadProfile[] = [];
  for (const line of jsonlText.split(/\r?\n/)) {
    if (!line.includes("\"load_profile\"")) continue;
    try {
      const e = JSON.parse(line) as Record<string, unknown>;
      const arr = (v: unknown) => (Array.isArray(v) ? v.map(String) : []);
      out.push({
        label: String(e.label ?? "?"),
        durMs: Number(e.dur_ms ?? 0),
        gtSamples: Number(e.gt_samples ?? 0),
        rtSamples: Number(e.rt_samples ?? 0),
        suspendedMs: Number(e.sampler_suspended_ms ?? 0),
        assetsOpened: Number(e.assets_opened ?? 0),
        bytesRead: Number(e.bytes_read ?? 0),
        topGt: arr(e.top_gt),
        topGtIncl: arr(e.top_gt_incl),
        gtChains: arr(e.gt_chains),
      });
    } catch {}
  }
  return out;
}

/** Load-stage buckets, matched on the PDB function name (substring, case-insensitive). */
export const STAGES: { name: string; needles: string[] }[] = [
  // Opens and reads (exclusive time here includes the payload's VFS hooks and the OS calls).
  { name: "file_io", needles: ["OpenRead", "InnerRead", "FArchiveAsync", "::Precache", "FindPackageFile", "FCachedFileHandle", "FFileHandleWindows", "GetCopy"] },
  { name: "package_load", needles: ["ULinkerLoad", "FAsyncPackage", "FPackage", "LoadPackage", "CreateExport", "CreateImport"] },
  { name: "async_flush", needles: ["FlushAsyncLoading", "FinishObjects", "SyncLoad", "PreLoad"] },
  { name: "actor_spawn", needles: ["SpawnActor", "PostLoad", "BeginPlay", "ActorConstruction", "FinishSpawning"] },
  { name: "level_stream", needles: ["ULevelStreaming", "StreamLevel", "AddStreamingLevel", "FStreaming"] },
  { name: "shader_material", needles: ["Shader", "Material", "FTexture2DResource", "CreateTexture"] },
  { name: "physics_cook", needles: ["PhysX", "FBodyInstance", "Chaos", "CreatePhysicsMesh", "Cook"] },
  { name: "gc", needles: ["GarbageCollection", "CollectGarbage", "FGCObject"] },
  { name: "our_hooks", needles: ["ark_payload", "loadfix", "stream_file", "mem_file", "diag::Sampl"] },
];

export function stageOf(name: string): string {
  const n = name.toLowerCase();
  for (const s of STAGES) if (s.needles.some((k) => n.includes(k.toLowerCase()))) return s.name;
  return "other_load";
}

export function stageTotals(rows: { name: string; pct: number }[]): Map<string, number> {
  const out = new Map<string, number>();
  for (const r of rows) out.set(stageOf(r.name), (out.get(stageOf(r.name)) ?? 0) + r.pct);
  return out;
}

const rowRe = /^(.+?) \((\d+(?:\.\d+)?)%\)$/;
export function parseRow(row: string): { name: string; pct: number } | null {
  const m = row.match(rowRe);
  return m ? { name: m[1]!, pct: Number(m[2]) } : null;
}

export function defaultWin64(): string {
  const tiny = join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json");
  if (existsSync(tiny)) {
    try {
      const dir = JSON.parse(readFileSync(tiny, "utf8")) as string;
      return join(dir, "ShooterGame", "Binaries", "Win64");
    } catch {}
  }
  return join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept", "rig-1", "ARK (Stream)", "ShooterGame", "Binaries", "Win64");
}

function selfTest(): number {
  const log = "[+  226575ms] diag: LOAD_PROFILE browse:1.2.3.4 216474ms samples=9000 suspended=120ms assets=41036 | incl: ?LoadMap@ULevel@@ (98%), FEngineLoop::Tick (100%) | leaves: ?CreateExport@ULinkerLoad@@ (41%), ?FinishObjects@FAsyncPackage@@ (9%)\n";
  const parsed = parseLoadProfiles(log);
  const assert = (ok: boolean, what: string) => { if (!ok) throw new Error(`self-test failed: ${what}`); };
  assert(parsed.length === 1 && parsed[0]!.durMs === 216474 && parsed[0]!.assetsOpened === 41036, "log row parses");
  assert(stageOf(parsed[0]!.topGt[0]!) === "package_load", "CreateExport classifies as package_load");
  assert(stageOf("?FinishObjects@FAsyncPackage@@") === "package_load" || stageOf("?FinishObjects@FAsyncPackage@@") === "async_flush", "FinishObjects classifies");
  const ev = parseLoadProfileEvents('{"kind":"load_profile","label":"load_map:TheIsland","dur_ms":216474,"gt_samples":9000,"top_gt":["Foo (50%)"],"top_gt_incl":[],"gt_chains":[]}\n');
  assert(ev.length === 1 && ev[0]!.topGt[0] === "Foo (50%)", "jsonl row parses");
  const totals = stageTotals([{ name: "?CreateExport@ULinkerLoad@@", pct: 41 }, { name: "Other", pct: 3 }]);
  assert(totals.get("package_load") === 41 && totals.get("other_load") === 3, "stage totals sum");
  const syms = parseSymLines("0x22e2e30\tFAsyncPackage::Tick+0x0\r\n0x230c6a7\tULinkerLoad::Precache+0x7\n");
  assert(syms.get("0x22e2e30") === "FAsyncPackage::Tick" && syms.get("0x230c6a7") === "ULinkerLoad::Precache+0x7", "pdb sym lines parse");
  assert(nameTokens("0x22E2E30 > 0x230c6a7 (74%)", syms) === "FAsyncPackage::Tick > ULinkerLoad::Precache+0x7 (74%)", "chains get PDB names");
  const lf = parseLiveFrames("[+1ms] diag: LIVE_FRAMES live:engrams 20.0s frames=120 fps=6.0 p50=150ms\n[+2ms] diag: HITCH #1 120ms\n");
  assert(lf.get("live:engrams") === "20.0s frames=120 fps=6.0 p50=150ms" && lf.size === 1, "LIVE_FRAMES parses");
  console.log("load-profile self-test ok");
  return 0;
}

/** `pdb client sym` output (`0xRVA<TAB>Owner+0xoff` per line) -> RVA -> containing function. */
export function parseSymLines(text: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const line of text.split(/\r?\n/)) {
    const m = line.match(/^(0x[0-9a-f]+)\s+(\S.*?)\s*$/i);
    if (m) out.set(m[1]!.toLowerCase(), m[2]!.replace(/\+0x0$/, ""));
  }
  return out;
}

/** The payload logs bare `0x..` RVAs wherever its small symbol table has no symbol at the
 *  containing function's start (`ue::function_name`); the full PDB names them here, one call. */
async function symbolize(names: string[]): Promise<Map<string, string>> {
  const rvas = [...new Set(names.filter((n) => /^0x[0-9a-f]+$/i.test(n)).map((n) => n.toLowerCase()))];
  if (!rvas.length) return new Map();
  const p = Bun.spawnSync(["bun.exe", "tools/openark.ts", "pdb", "client", "sym", ...rvas], { stdout: "pipe", stderr: "pipe" });
  return parseSymLines(p.stdout.toString());
}

/** Replaces every bare `0x..` token in a row or chain with its PDB name. */
export function nameTokens(text: string, names: Map<string, string>): string {
  return text.replace(/\b0x[0-9a-f]+\b/gi, (t) => names.get(t.toLowerCase()) ?? t);
}

function render(profiles: LoadProfile[], names: Map<string, string>, json: boolean): string {
  const withNames = (rows: string[]) =>
    rows.map((r) => {
      const p = parseRow(r);
      if (!p) return { row: r, name: r, pct: 0 };
      return { row: r, name: nameTokens(p.name, names), pct: p.pct };
    });
  if (json) return JSON.stringify(profiles.map((p) => ({ ...p, top_gt: withNames(p.topGt), top_gt_incl: withNames(p.topGtIncl), gt_chains: p.gtChains.map((c) => nameTokens(c, names)) })), null, 1);
  const lines: string[] = [];
  for (const p of profiles) {
    lines.push(`LOAD ${p.label}  ${(p.durMs / 1000).toFixed(1)} s  samples=${p.gtSamples} assets=${p.assetsOpened} bytes=${(p.bytesRead / 1048576).toFixed(0)} MiB suspended=${p.suspendedMs} ms`);
    if (p.frames) lines.push(`  frames: ${p.frames}`);
    const incl = withNames(p.topGtIncl);
    const leaves = withNames(p.topGt);
    // Inclusive rows nest (every frame is 100%), so stage shares come from exclusive leaves.
    const stages = [...stageTotals(leaves).entries()].sort((a, b) => b[1] - a[1]);
    if (stages.length) lines.push(`  stages (exclusive %): ${stages.map(([s, v]) => `${s} ${v.toFixed(0)}%`).join(", ")}`);
    if (incl.length) {
      lines.push("  inclusive:");
      for (const r of incl.slice(0, 10)) lines.push(`    ${r.pct.toFixed(0).padStart(3)}%  ${r.name}`);
    }
    if (leaves.length) {
      lines.push("  exclusive leaves:");
      for (const r of leaves.slice(0, 10)) lines.push(`    ${r.pct.toFixed(0).padStart(3)}%  ${r.name}`);
    }
    for (const c of p.gtChains.slice(0, 5)) lines.push(`  chain: ${nameTokens(c, names)}`);
  }
  return lines.join("\n") + "\n";
}

async function main(argv: string[]): Promise<number> {
  if (argv.includes("--self-test")) return selfTest();
  const arg = (flag: string) => {
    const i = argv.indexOf(flag);
    return i >= 0 ? argv[i + 1] : undefined;
  };
  const json = argv.includes("--json");
  const win64 = arg("--win64") ?? defaultWin64();
  const mapFilter = arg("--map");
  const logPath = join(win64, "ark-render.log");
  const jsonlPath = join(win64, "ark-render-diag.jsonl");
  const events = existsSync(jsonlPath) ? parseLoadProfileEvents(readFileSync(jsonlPath, "utf8")) : [];
  const fromLog = existsSync(logPath) ? parseLoadProfiles(readFileSync(logPath, "utf8")) : [];
  // JSONL is richer (chains + bytes); fall back to the log table when it has none.
  let profiles = events.length ? events : fromLog;
  // One name per stretch (`engrams-before`, `engrams-after`); a repeated name shows its last run's frames.
  const liveFrames = existsSync(logPath) ? parseLiveFrames(readFileSync(logPath, "utf8")) : new Map<string, string>();
  for (const p of profiles) p.frames = liveFrames.get(p.label);
  if (mapFilter) profiles = profiles.filter((p) => p.label.toLowerCase().includes(mapFilter.toLowerCase()));
  if (arg("--last")) profiles = profiles.slice(-Number(arg("--last")));
  if (!profiles.length) {
    console.error(`no LOAD_PROFILE loads in ${win64} (needs a payload with the load-gated sampler, and a join/load since)`);
    if (json) console.log("[]");
    return 1;
  }
  const rvas = profiles.flatMap((p) => [...p.topGt, ...p.topGtIncl, ...p.gtChains].flatMap((r) => r.match(/\b0x[0-9a-f]+\b/gi) ?? []));
  const names = await symbolize(rvas);
  const text = render(profiles, names, json);
  const outFile = arg("--out");
  if (outFile) writeFileSync(outFile, text);
  console.log(text.trimEnd());
  return 0;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
