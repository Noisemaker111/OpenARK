// `openark decompile`: every function of the server (or client) exe as named, typed pseudo-C, from
// Ghidra headless with the PDB applied (addendum 7 step 2 of the native server). It is game code, so
// it goes into the private openark-engine repo (`decompile/<target>/`), never this public one; this
// repo holds only the job (tools/decompile/run.sh, tools/decompile/ExportDecompiled.java).
//   openark decompile gen [server|client]    run the job where `compute` puts it (about 28 GB of RAM
//                                            and hours of CPU, so not this PC) and bring the result back
//   openark decompile where                  the engine repo, the inputs and what is decompiled
//   openark pdb <server|client> src <name>   a function's pseudo-C (`UNetDriver::TickFlush`, or 0x<address>;
//                                            a part of a name lists the matches), decompiled on the spot
//                                            from the kept, analyzed Ghidra project (`decompile/<target>/project`,
//                                            Ghidra headless -noanalysis on this PC: seconds); the full export
//                                            (index.tsv) answers when there is no project
// The whole-exe analysis runs once per exe: gen records the exe's sha256 and refuses to run again for the
// same exe.
// The server is the Windows server exe with its PDB: the Linux server's source, with full names and
// types. Linux field offsets differ (`openark map`): take layouts from the map's `linux` modules,
// never from offsets in the pseudo-C.
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { resolveArkDir } from "../ark-render/tools/lib/env.ts";
import { engineRepo } from "./map.ts";

const ROOT = resolve(import.meta.dir, "..");

export const TARGETS = {
  server: { exe: "ShooterGameServer.exe", pdb: "ShooterGameServer.pdb" },
  client: { exe: "ShooterGame.exe", pdb: "ShooterGame.pdb" },
} as const;
export type Target = keyof typeof TARGETS;
/** RAM the job asks `compute` for. Analysis peaked at 27.2 GB Java RSS (OOM exit 137 on 32 GB when
 * parallel C++ decompile workers spawned), so 48+ GB is the floor; asking past 64 GB skips the 4-core
 * Colab high-RAM session and lands on a 16-core box (GCP e2-highmem-16): the switch-table analysis and
 * the whole C export run on Ghidra's parallel decompiler, so cores are the wall time.
 * Measured server run (Dec 15): analysis 4023 s (switch analysis 1349 s of it), export 2918 s. */
export const NEED = "cpu:72g";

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

/** The `compute` command line for a target, run in the engine repo. run.sh finds the exe under job/in:
 * an exe name in the args (ShooterGame.exe) made compute pin the Linux job to Windows (Dec 18). */
export function jobArgs(target: Target): string[] {
  return ["--need", NEED, "--out", `decompile/${target}/**`, "bash", "job/run.sh", target];
}

/** Ghidra on this PC (same version as tools/decompile/run.sh), for single functions from the kept project. */
export const GHIDRA = join(homedir(), ".openark", "ghidra", "ghidra_12.2_PUBLIC");

/** sha256 of a file, hex. */
export function sha256File(path: string): string {
  return new Bun.CryptoHasher("sha256").update(readFileSync(path)).digest("hex");
}

/** analyzeHeadless arguments that decompile `query` from the kept project into `out`, without analysis. */
export function oneArgs(projectDir: string, exe: string, query: string, out: string): string[] {
  return [projectDir, "job", "-process", exe, "-noanalysis", "-readOnly", "-scriptPath", join(ROOT, "tools", "decompile"), "-postScript", "DecompileOne.java", query, out];
}

/** Decompiles `query` from a kept Ghidra project; undefined when the project or Ghidra is missing. */
export function decompileFromProject(project: string, exe: string, query: string, targetLabel: string): number | undefined {
  const headless = join(GHIDRA, "support", process.platform === "win32" ? "analyzeHeadless.bat" : "analyzeHeadless");
  if (!existsSync(join(project, "job.gpr")) || !existsSync(headless)) return undefined;
  const tmp = mkdtempSync(join(tmpdir(), "decompile-one-"));
  const out = join(tmp, "out.c");
  try {
    const t0 = performance.now();
    const p = Bun.spawnSync([headless, ...oneArgs(project, exe, query, out)], { stdout: "pipe", stderr: "pipe" });
    const secs = ((performance.now() - t0) / 1000).toFixed(1);
    if (p.exitCode || !existsSync(out)) {
      const errs = `${String(p.stdout)}\n${String(p.stderr)}`.split("\n").filter((l) => /ERROR|Exception/.test(l)).slice(0, 10).join("\n");
      console.error(`Ghidra failed on the kept project (${secs} s):\n${errs}`);
      return 1;
    }
    const text = readFileSync(out, "utf8");
    if (!text.trim()) {
      console.error(`no function matches ${JSON.stringify(query)} (openark pdb ${targetLabel} search ${query} lists symbols)`);
      return 1;
    }
    console.log(`// decompiled from ${project} in ${secs} s`);
    console.log(text.trimEnd());
    return 0;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

/** Decompiles `query` from the kept project; undefined when there is no project or Ghidra here. */
function fromProject(target: Target, query: string, dir: string): number | undefined {
  return decompileFromProject(join(dir, "project"), TARGETS[target].exe, query, target);
}

/** Prints a function's pseudo-C (or the list of matches); exit code 0 when something matched. */
export function printSource(target: Target, query: string, engine = engineRepo()): number {
  const dir = join(engine, "decompile", target);
  const index = join(dir, "index.tsv");
  if (existsSync(index)) {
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
  const live = fromProject(target, query, dir);
  if (live !== undefined) return live;
  console.error(`no ${target} decompile at ${dir}: openark decompile gen ${target}`);
  return 1;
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
  const out = join(engine, "decompile", which);
  const hash = sha256File(inputs[0]!);
  const done = join(out, "exe.sha256");
  if (existsSync(done) && readFileSync(done, "utf8").trim() === hash && existsSync(join(out, "index.tsv"))) {
    console.log(`${t.exe} ${hash.slice(0, 12)} is already decompiled in ${out}; the whole-exe analysis only runs again for a new exe. One function: openark pdb ${which} src <name>`);
    return 0;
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
    const computeBin = process.platform === "win32" ? "compute.cmd" : "compute";
    const p = Bun.spawnSync([computeBin, ...jobArgs(which)], { cwd: engine, stdout: "inherit", stderr: "inherit" });
    if (p.exitCode) return p.exitCode;
  } finally {
    rmSync(job, { recursive: true, force: true });
  }
  const index = join(engine, "decompile", which, "index.tsv");
  if (!existsSync(index)) {
    console.error(`the job ended without ${index}`);
    return 1;
  }
  writeFileSync(done, `${hash}\n`);
  const rows = parseIndex(readFileSync(index, "utf8"));
  console.log(`${rows.length} functions in ${out}; commit them there (private repo; the project stays ignored)`);
  return 0;
}

function where(): number {
  const engine = engineRepo();
  const headless = join(GHIDRA, "support", process.platform === "win32" ? "analyzeHeadless.bat" : "analyzeHeadless");
  console.log(`engine repo  ${engine}`);
  console.log(`local ghidra ${existsSync(headless) ? GHIDRA : "not installed"}`);
  for (const [name, t] of Object.entries(TARGETS)) {
    const win64 = join(resolveArkDir(), "ShooterGame", "Binaries", "Win64");
    const index = join(engine, "decompile", name, "index.tsv");
    const proj = existsSync(join(engine, "decompile", name, "project", "job.gpr"));
    const have = existsSync(index) ? `${parseIndex(readFileSync(index, "utf8")).length} functions${proj ? " + kept project" : ""}` : proj ? "kept project only" : "not decompiled";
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
