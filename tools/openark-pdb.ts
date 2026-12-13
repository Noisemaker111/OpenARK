// `openark pdb <client|server|payload> <verb> <arg...> [--out file]`: one line for every pdbscan query.
//
// Agents re-derived the same setup each time: find pdbscan.exe (worktree or main checkout), set
// ARK_DIR to wherever ShooterGame.pdb lives (Steam, or ~/.openark/ase-dev/ARK on Tiny PCs), and copy
// ark_payload.dll to ark_payload.exe so pdbscan would pair it. This resolves all of it:
//   client  -> ShooterGame.pdb + .exe (resolveArkDir)
//   payload -> ark_payload.pdb + .dll from target/release (this worktree, else the main checkout);
//              pdbscan pairs a .pdb with its .exe or .dll itself (games/evolved/arkpdb/src/image.rs)
//   server  -> ShooterGameServer.pdb under ARK_DIR when present, else pdbscan on the game host
//              (`vps cmd /srv/ark/bin/pdbscan server ...`, the server PDB only lives there).
import { spawnSync } from "node:child_process";
import { existsSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { mainCheckout, resolveArkDir, resolvePdbscanPath } from "../ark-render/tools/lib/env.ts";
import { commandError, wantsJson } from "./openark-shared.ts";

export const PDB_TARGETS = ["client", "server", "payload"] as const;
export type PdbTarget = (typeof PDB_TARGETS)[number];

/** Short verbs -> pdbscan commands. Anything else passes through unchanged (`openark pdb client vtable AActor`). */
export const PDB_VERBS: Record<string, { pdbscan: string; what: string; example: string }> = {
  sym: { pdbscan: "sym", what: "function+offset for each RVA (crash frames)", example: "openark pdb client sym 0x22a45f8" },
  disasm: { pdbscan: "disasm", what: "disassembly with calls/strings named", example: "openark pdb payload disasm 0xa860 1 --lines 20" },
  fields: { pdbscan: "class", what: "class layout: fields, offsets, sizes, virtuals", example: "openark pdb client fields APrimalDinoCharacter --match Health" },
  search: { pdbscan: "find", what: "symbols matching text (RVA + names)", example: "openark pdb server search UWorld::Tick" },
};

export const PDB_USAGE = [
  "openark pdb <client|server|payload> <verb> <arg...> [--out <file>]",
  ...Object.entries(PDB_VERBS).map(([v, m]) => `  ${v.padEnd(7)} ${m.what}\n          e.g. ${m.example}`),
  "  other   any pdbscan command passes through (vtable, field, callers, xref, summary, linux, ...)",
  "openark pdb where     which pdbscan, PDB and image each target resolves to",
  "--out <file> writes the output to a file instead of the terminal.",
].join("\n");

const REPO = fileURLToPath(new URL("../", import.meta.url));
const VPS_PDBSCAN = "/srv/ark/bin/pdbscan";

export interface PdbPlan {
  target: PdbTarget;
  /** Local run: pdbscan + absolute pdb path. Remote: argv for `bun vps.ts cmd ...`. */
  where: "local" | "host";
  argv: string[];
  env: Record<string, string>;
  pdb: string;
  image: string | null;
  problem?: string;
}

function firstExisting(paths: string[]): string | undefined {
  return paths.find((p) => existsSync(p));
}

/** The PDB file for a target on this PC, or undefined. */
export function localPdb(target: PdbTarget, opts: { repo?: string; main?: string; arkDir?: string } = {}): { pdb?: string; tried: string[] } {
  const repo = opts.repo ?? REPO;
  if (target === "payload") {
    const main = opts.main ?? mainCheckout(repo);
    const tried = [repo, main].flatMap((r) => ["release", "fast"].map((p) => path.join(r, "target", p, "ark_payload.pdb")));
    return { pdb: firstExisting(tried), tried };
  }
  const arkDir = opts.arkDir ?? resolveArkDir();
  const name = target === "client" ? "ShooterGame.pdb" : "ShooterGameServer.pdb";
  const p = path.join(arkDir, "ShooterGame", "Binaries", "Win64", name);
  return { pdb: existsSync(p) ? p : undefined, tried: [p] };
}

/** `<stem>.exe`, else `<stem>.dll` beside the PDB (same rule as arkpdb::image::image_for_pdb). */
export function imageFor(pdb: string): string | null {
  return firstExisting([".exe", ".dll"].map((ext) => pdb.replace(/\.pdb$/i, ext))) ?? null;
}

export function planPdb(target: PdbTarget, pdbscanArgs: string[]): PdbPlan {
  const arkDir = resolveArkDir();
  const found = localPdb(target, { arkDir });
  if (target === "server" && !found.pdb) {
    return {
      target, where: "host", pdb: `${VPS_PDBSCAN} server`, image: null, env: {},
      argv: [process.execPath, path.join(REPO, "ark-render", "tools", "vps.ts"), "cmd", VPS_PDBSCAN, "server", ...pdbscanArgs],
    };
  }
  const pdbscan = resolvePdbscanPath(path.join(REPO, "ark-render"));
  const pdb = found.pdb ?? found.tried[0]!;
  const problems: string[] = [];
  if (!pdbscan.exists) problems.push(`pdbscan not built (${pdbscan.path}); build once: cargo.exe build --release -p arkpdb --bin pdbscan`);
  if (!found.pdb) {
    problems.push(target === "payload"
      ? `no ark_payload.pdb (looked in ${found.tried.join(", ")}); build: cd ark-render && cargo.exe build --release -p ark-render`
      : `no ShooterGame.pdb under ${arkDir} (set ARK_DIR, or fetch the dev copy into ~/.openark/ase-dev/ARK)`);
  }
  return {
    target, where: "local", pdb, image: found.pdb ? imageFor(found.pdb) : null,
    env: { ARK_DIR: arkDir },
    argv: [pdbscan.path, pdb, ...pdbscanArgs],
    ...(problems.length ? { problem: problems.join("\n") } : {}),
  };
}

/** `[verb, ...args]` -> pdbscan args (`fields X` -> `class X`), plus the --out path pulled out. */
export function pdbscanArgs(args: string[]): { args: string[]; out?: string } {
  const rest: string[] = [];
  let out: string | undefined;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--out") out = args[++i];
    else if (a.startsWith("--out=")) out = a.slice(6);
    else rest.push(a);
  }
  const [verb, ...more] = rest;
  const mapped = verb && PDB_VERBS[verb] ? PDB_VERBS[verb].pdbscan : verb;
  return { args: mapped ? [mapped, ...more] : [], ...(out ? { out } : {}) };
}

function printWhere(json: boolean): number {
  const rows = PDB_TARGETS.map((t) => planPdb(t, []));
  if (json) {
    console.log(JSON.stringify(rows.map(({ target, where, pdb, image, problem }) => ({ target, where, pdb, image, problem: problem ?? null })), null, 1));
    return 0;
  }
  for (const r of rows) {
    const via = r.where === "host" ? "on the game host via openark vps cmd" : `pdbscan ${r.argv[0]}`;
    console.log(`${r.target.padEnd(8)} ${r.pdb}${r.image ? ` + ${path.basename(r.image)}` : ""}  (${via})${r.problem ? `\n         ${r.problem.replace(/\n/g, "\n         ")}` : ""}`);
  }
  return 0;
}

export async function cmdPdb(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const [target, ...rest] = args.filter((a) => a !== "--json");
  if (!target || target === "help" || target === "--help" || target === "-h") {
    console.log(PDB_USAGE);
    return target ? 0 : 2;
  }
  if (target === "where") return printWhere(json);
  if (!(PDB_TARGETS as readonly string[]).includes(target)) {
    return commandError(`pdb: first word is client, server or payload (got "${target}")\n${PDB_USAGE}`, json);
  }
  const parsed = pdbscanArgs(rest);
  if (!parsed.args.length) return commandError(`pdb ${target}: missing verb\n${PDB_USAGE}`, json);
  const plan = planPdb(target as PdbTarget, parsed.args);
  if (plan.problem) return commandError(`pdb ${target}: ${plan.problem}`, json, 1);
  const r = spawnSync(plan.argv[0]!, plan.argv.slice(1), {
    cwd: REPO,
    env: { ...process.env, ...plan.env },
    stdio: ["inherit", parsed.out ? "pipe" : "inherit", "inherit"],
    maxBuffer: 1 << 30,
  });
  if (r.error) return commandError(`pdb ${target}: ${r.error.message}`, json, 1);
  if (parsed.out) {
    const text = r.stdout?.toString() ?? "";
    writeFileSync(parsed.out, text);
    console.log(`wrote ${text.split("\n").filter(Boolean).length} lines to ${parsed.out}`);
  }
  return r.status ?? 1;
}
