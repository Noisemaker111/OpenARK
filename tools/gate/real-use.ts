// The real-use step of `openark land`: how a change that runs inside the game gets tried in a real game.
//
// Jon, Dec 20: "checks launch a second game for some reason ... we made hot reload mods for tiny and client and
// server (for the c++) and i wanted to use that". So a change the hot-reload paths can carry is tried by hot
// reloading it into the game and servers Jon already runs (`openark dev`, `openark dev --server <map>`), and land
// takes the record `openark dev` writes when the swap went live. The accept rig (a second ARK copy, `accept run`)
// stays only for what hot reload cannot carry: the d3d11.dll loader (loaded once per process), the OpenARK.exe
// installer and its release/update path, the rig's own tooling, and the contract the installer reads.
// tools/gate/real-use.test.ts fails if a hot-reloadable change is ever routed to the rig again.
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";

/** Files a running game cannot take without a fresh process, so the rig (`accept run`) proves them. */
export const COLD_ONLY: { prefix: string; why: string }[] = [
  { prefix: "ark-render/crates/ark-loader/", why: "the d3d11.dll loader is loaded once per ARK process" },
  { prefix: "ark-render/crates/ark-loader-abi/", why: "the loader ABI is fixed when d3d11.dll loads" },
  { prefix: "installer/", why: "OpenARK.exe installs and launches the game; it never runs inside it" },
  { prefix: "helpers/ark-contracts/", why: "the installer reads these contracts (update button, release feed)" },
  { prefix: "tools/release-version.ts", why: "release versions decide what the installer puts in Tiny" },
  ...["rig.ts", "scenarios.ts", "session.ts"].map((f) => ({ prefix: `tools/accept/${f}`, why: "the rig's own tooling is proven by running the rig" })),
  { prefix: "accept.json", why: "the rig scenarios themselves" },
];

/** Inputs of the client payload `openark dev` hot-swaps into a running Tiny (its build, symbols and staging). */
export const HOT_CLIENT = [
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
  "ark-render/crates/ark-render/",
  "games/evolved/arkpdb/",
  "helpers/",
  "tools/dev.ts",
  "tools/symbols.ts",
];

const under = (file: string, prefix: string) => (prefix.endsWith("/") ? file.startsWith(prefix) : file === prefix);
export const coldFiles = (changed: string[]) =>
  changed.flatMap((f) => COLD_ONLY.filter((c) => under(f, c.prefix)).slice(0, 1).map((c) => ({ file: f, why: c.why })));
export const hotClientFiles = (changed: string[]) =>
  changed.filter((f) => HOT_CLIENT.some((p) => under(f, p)) && !COLD_ONLY.some((c) => under(f, c.prefix)));

export interface HotReloadProof {
  /** clientKey() of the tree that went live. */
  key: string;
  at: string;
  head: string;
  version: string;
  target: string;
  reason: string;
}

export type RealUseRoute =
  | { kind: "none"; why: string }
  | { kind: "proven"; proof: HotReloadProof }
  | { kind: "hot-reload"; files: string[] }
  | { kind: "rig"; files: { file: string; why: string }[] };

/**
 * What land does for real use. `acceptOpen`: an accept.json scenario is not PROVEN on these files.
 * Hot-reloadable changes never go to the rig; only files in COLD_ONLY do.
 */
export function realUseRoute(changed: string[], acceptOpen: boolean, proof: HotReloadProof | null): RealUseRoute {
  if (!acceptOpen) return { kind: "none", why: "every accept scenario is already proven on these files" };
  const cold = coldFiles(changed);
  if (cold.length) return { kind: "rig", files: cold };
  const hot = hotClientFiles(changed);
  if (!hot.length) return { kind: "none", why: "the commits change nothing that runs in the game client" };
  return proof ? { kind: "proven", proof } : { kind: "hot-reload", files: hot };
}

/** What land prints when it needs a hot reload first. */
export function hotReloadAsk(files: string[]): string {
  return (
    `real use FAILED: ${files.length} file(s) that run in the game (${files.slice(0, 4).join(", ")}${files.length > 4 ? ", ..." : ""}) ` +
    "have not been hot reloaded into a running game at this exact code.\n" +
    "With Jon's Tiny ARK running, from this code: bun tools/openark.ts dev   (builds, signs and swaps the payload between frames, ~2 min;\n" +
    "add --server <map> for arkfix/livemods). It records the live swap; then land again. Land never boots a second ARK for this."
  );
}

/** A stable key for the client payload's inputs at `rev` (git blob ids, so a dirty tree never matches). */
export function clientKey(root: string, rev = "HEAD"): string {
  const p = Bun.spawnSync(["git", "ls-tree", "-r", rev, "--", ...HOT_CLIENT.map((s) => s.replace(/\/$/, ""))], { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`git ls-tree failed: ${p.stderr.toString().trim()}`);
  return createHash("sha256").update(p.stdout.toString()).digest("hex").slice(0, 16);
}

/** True when the working tree differs from HEAD in any client payload input. */
export function clientDirty(root: string): boolean {
  const p = Bun.spawnSync(["git", "status", "--porcelain", "--", ...HOT_CLIENT.map((s) => s.replace(/\/$/, ""))], { cwd: root, stdout: "pipe" });
  return p.stdout.toString().trim().length > 0;
}

/** The shared record (primary checkout's target/, so a worktree's `openark dev` counts for the land on main). */
export const proofFile = (primaryRoot: string) => join(primaryRoot, "target", "hot-reload-proofs.jsonl");

export function writeProof(file: string, proof: HotReloadProof) {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, `${JSON.stringify(proof)}\n`);
}

export function findProof(file: string, key: string): HotReloadProof | null {
  if (!existsSync(file)) return null;
  let found: HotReloadProof | null = null;
  for (const line of readFileSync(file, "utf8").split(/\r?\n/)) {
    if (!line.trim()) continue;
    try {
      const p = JSON.parse(line) as HotReloadProof;
      if (p.key === key) found = p;
    } catch {}
  }
  return found;
}
