// `openark decompile`: every function of the server (or client) exe as named, typed pseudo-C, from
// Ghidra headless with the PDB applied (addendum 7 step 2 of the native server). It is game code, so
// it goes into the private openark-engine repo (`decompile/<target>/`), never this public one; this
// repo holds only the job (tools/decompile/run.sh, tools/decompile/ExportDecompiled.java).
//   openark decompile gen [server|client]    run the job where `compute` puts it (about 28 GB of RAM
//                                            and hours of CPU, so not this PC) and bring the result back
//   openark decompile where                  the engine repo, the inputs and what is decompiled
//   openark pdb <server|client> src <name>   a function's pseudo-C (`UNetDriver::TickFlush`; a part
//                                            of a name lists the matches)
// The server is the Windows server exe with its PDB: the Linux server's source, with full names and
// types. Linux field offsets differ (`openark map`): take layouts from the map's `linux` modules,
// never from offsets in the pseudo-C.
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { resolveArkDir } from "../ark-render/tools/lib/env.ts";
import { engineRepo } from "./map.ts";

const ROOT = resolve(import.meta.dir, "..");

export const TARGETS = {
  server: { exe: "ShooterGameServer.exe", pdb: "ShooterGameServer.pdb" },
  client: { exe: "ShooterGame.exe", pdb: "ShooterGame.pdb" },
} as const;
export type Target = keyof typeof TARGETS;
/** RAM the job asks `compute` for: Ghidra's heap for an 80 MB exe with a 383 MB PDB, plus room. */
export const NEED = "cpu:28g";

/** One `index.tsv` row (tools/decompile/ExportDecompiled.java). */
export type Row = { name: string; address: string; file: string; line: number; lines: number; signature: string };

export function parseIndex(text: string): Row[] {
  return text.split("\n").filter(Boolean).map((l) => {
    const [name, address, file, line, lines, signature] = l.split("\t");
    return { name: name!, address: address!, file: file!, line: Number(line), lines: Number(lines), signature: signature ?? "" };
  });
}

/** Rows for a query: the exact name (every overload), else names containing it, case-insensitive. */
export function find(rows: Row[], query: string): Row[] {
  const exact = rows.filter((r) => r.name === query);
  if (exact.length) return exact;
  const q = query.toLowerCase();
  return rows.filter((r) => r.name.toLowerCase().includes(q));
}

/** The `compute` command line for a target, run in the engine repo. */
export function jobArgs(target: Target): string[] {
  return ["--need", NEED, "--out", `decompile/${target}/**`, "bash", "job/run.sh", target, TARGETS[target].exe];
}

/** Prints a function's pseudo-C (or the list of matches); exit code 0 when something matched. */
export function printSource(target: Target, query: string, engine = engineRepo()): number {
  const dir = join(engine, "decompile", target);
  const index = join(dir, "index.tsv");
  if (!existsSync(index)) {
    console.error(`no ${target} decompile at ${dir}: openark decompile gen ${target}`);
    return 1;
  }
  const hits = find(parseIndex(readFileSync(index, "utf8")), query);
  if (!hits.length) {
    console.error(`no function matches ${JSON.stringify(query)} (openark pdb ${target} search ${query} lists symbols)`);
    return 1;
  }
  if (hits.length > 3 && !hits.every((h) => h.name === hits[0]!.name)) {
    for (const h of hits.slice(0, 50)) console.log(`${h.address}  ${h.name}  ${h.signature}`);
    if (hits.length > 50) console.log(`... ${hits.length - 50} more; give more of the name`);
    return 0;
  }
  for (const h of hits) {
    const lines = readFileSync(join(dir, h.file), "utf8").split("\n");
    console.log(`// ${join(dir, h.file)}:${h.line}`);
    console.log(lines.slice(h.line - 1, h.line - 1 + h.lines).join("\n"));
  }
  return 0;
}

async function gen(which: string): Promise<number> {
  if (which !== "server" && which !== "client") {
    console.error("usage: openark decompile gen [server|client]");
    return 2;
  }
  const t = TARGETS[which];
  const engine = engineRepo();
  if (!existsSync(join(engine, ".git"))) {
    console.error(`no engine repo at ${engine}: gh repo clone Noisemaker111/openark-engine ${engine} (or set OPENARK_ENGINE)`);
    return 1;
  }
  const win64 = join(resolveArkDir(), "ShooterGame", "Binaries", "Win64");
  const inputs = [t.exe, t.pdb].map((f) => join(win64, f));
  const missing = inputs.filter((f) => !existsSync(f));
  if (missing.length) {
    console.error(`missing ${missing.join(", ")}${which === "server" ? ": openark map gen server pulls them" : ""}`);
    return 1;
  }
  // The job and its inputs ride along as untracked files of the engine repo (compute sends those);
  // they are removed again whatever happens.
  const job = join(engine, "job");
  rmSync(job, { recursive: true, force: true });
  mkdirSync(join(job, "in"), { recursive: true });
  try {
    for (const f of ["run.sh", "ExportDecompiled.java"]) copyFileSync(join(ROOT, "tools", "decompile", f), join(job, f));
    for (const f of inputs) copyFileSync(f, join(job, "in", f.split(/[\\/]/).pop()!));
    const mb = inputs.reduce((n, f) => n + statSync(f).size, 0) / 1e6;
    console.log(`decompiling ${t.exe} + ${t.pdb} (${mb.toFixed(0)} MB) where compute puts it (${NEED})`);
    const p = Bun.spawnSync(["bash", "-lc", `compute ${jobArgs(which).map((a) => `'${a}'`).join(" ")}`], { cwd: engine, stdout: "inherit", stderr: "inherit" });
    if (p.exitCode) return p.exitCode;
  } finally {
    rmSync(job, { recursive: true, force: true });
  }
  const index = join(engine, "decompile", which, "index.tsv");
  if (!existsSync(index)) {
    console.error(`the job ended without ${index}`);
    return 1;
  }
  const rows = parseIndex(readFileSync(index, "utf8"));
  console.log(`${rows.length} functions in ${join(engine, "decompile", which)}; commit them there (private repo)`);
  return 0;
}

function where(): number {
  const engine = engineRepo();
  console.log(`engine repo  ${engine}`);
  for (const [name, t] of Object.entries(TARGETS)) {
    const win64 = join(resolveArkDir(), "ShooterGame", "Binaries", "Win64");
    const index = join(engine, "decompile", name, "index.tsv");
    const have = existsSync(index) ? `${parseIndex(readFileSync(index, "utf8")).length} functions` : "not decompiled";
    console.log(`${name.padEnd(8)} ${have}  <- ${join(win64, t.exe)} (${existsSync(join(win64, t.pdb)) ? "PDB present" : "no PDB"})`);
  }
  return 0;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  if (verb === "gen") return gen(rest[0] ?? "server");
  if (verb === "where") return where();
  console.error("usage: openark decompile gen [server|client] | where   (read one: openark pdb server src <name>)");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
