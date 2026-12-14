// The files one winclient slot's Win64 folder holds for a `winclient.ts run`: stage a signed payload (WINCLIENT_PAYLOAD), clear old artifacts, keep results.
//
// Stage 70: agent-launched clients default to a 30 fps per-process cap (-arkfpscap=30);
// `--perf` (or an explicit `-arkfpscap=`/`--fps` switch) overrides it. Pure and exported for tests.
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** Stages the signed payload and its `state.json` (which names the version the loader boots) into `win64/ark-payload/`; the returned function puts the slot back. */
export function stagePayload(win64: string, from: string): () => void {
  if (!from) return () => {};
  const names = (existsSync(from) ? readdirSync(from) : []).filter((n) => /^payload-v\d+\.(dll|manifest\.json)$/.test(n) || n === "state.json");
  if (!names.some((n) => n.endsWith(".dll")) || !names.includes("state.json")) throw new Error(`WINCLIENT_PAYLOAD=${from} needs a signed payload-v<N>.dll and its state.json`);
  const dir = join(win64, "ark-payload");
  mkdirSync(dir, { recursive: true });
  const statePath = join(dir, "state.json");
  const oldState = existsSync(statePath) ? readFileSync(statePath) : null;
  const added = names.filter((n) => n !== "state.json" && !existsSync(join(dir, n)));
  for (const n of names) copyFileSync(join(from, n), join(dir, n));
  console.log(`[run] staged ${names.join(", ")} into this slot only`);
  return () => { for (const n of added) rmSync(join(dir, n), { force: true }); if (oldState) writeFileSync(statePath, oldState); else rmSync(statePath, { force: true }); };
}

/** The fps cap in `args` (`30`/`60`...; `0` = unlimited), null when uncapped or `--perf`. */
export function fpsCapFromArgs(args: string[]): number | null {
  if (args.includes("--perf")) return null;
  const hit = args.find((a) => a.toLowerCase().startsWith("-arkfpscap="));
  if (!hit) return null;
  const n = Number(hit.slice("-arkfpscap=".length));
  return Number.isInteger(n) && n >= 0 ? n : null;
}

/** `args` plus the default `-arkfpscap=30`, unless `--perf` (stripped) or an explicit cap is present. */
export function withDefaultFpsCap(args: string[]): string[] {
  const clean = args.filter((a) => a !== "--perf");
  if (args.includes("--perf") || clean.some((a) => a.toLowerCase().startsWith("-arkfpscap="))) return clean;
  return ["-arkfpscap=30", ...clean];
}

export function cleanWin64Artifacts(win64: string): void {
  if (!existsSync(win64)) return;
  for (const name of (existsSync(win64) ? readdirSync(win64) : [])) {
    if (
      name === "d3d11.dll" ||
      name.startsWith("ark-render") ||
      name.startsWith("ark-bench") ||
      name.startsWith("ark-session-report")
    ) {
      rmSync(join(win64, name), { force: true });
    }
  }
}

export function keepArtifacts(win64: string, outDir: string): void {
  mkdirSync(outDir, { recursive: true });
  for (const name of (existsSync(win64) ? readdirSync(win64) : [])) {
    if (name.startsWith("ark-render") || name === "ark-bench-results.txt" || name.startsWith("ark-session-report")) {
      const src = join(win64, name);
      if (existsSync(src) && statSync(src).isFile()) {
        try {
          copyFileSync(src, join(outDir, name));
        } catch {}
      }
    }
  }
  rmSync(join(win64, "d3d11.dll"), { force: true });
  rmSync(join(win64, "ark-bench.txt"), { force: true });
}
