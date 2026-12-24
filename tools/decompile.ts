// `openark decompile`: every function of the server (or client) exe as named, typed pseudo-C, from
// Ghidra headless with the PDB applied (addendum 7 step 2 of the native server). It is game code, so
// it goes into the private openark-engine repo (`decompile/<target>/`), never this public one; this
// repo holds only the job (tools/decompile/run.sh, tools/decompile/ExportDecompiled.java).
//   openark decompile gen [server|client]    run the job where `compute` puts it (about 28 GB of RAM
//                                            and hours of CPU, so not this PC) and bring the result back
//   openark decompile where                  the engine repo, the inputs and what is decompiled
//   openark pdb <server|client> src <name>   a function's pseudo-C (`UNetDriver::TickFlush`, or 0x<address>;
//                                            a part of a name lists the matches). `binary-decompile` answers
//                                            from the exe + PDB when installed (tools/pdb-fast.ts, no Java);
//                                            otherwise it is decompiled on the spot from the kept, analyzed Ghidra project (`decompile/<target>/project`,
//                                            Ghidra headless -noanalysis on this PC: seconds); the full export
//                                            (index.tsv) answers when there is no project
// The whole-exe analysis runs once per exe: gen records the exe's sha256 and refuses to run again for the
// same exe.
// The server is the Windows server exe with its PDB: the Linux server's source, with full names and
// types. Linux field offsets differ (`openark map`): take layouts from the map's `linux` modules,
// never from offsets in the pseudo-C.
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { sha256File } from "./kit/fs.ts";
import { fastBin, fastSource } from "./pdb-fast.ts";
import { linkSync } from "node:fs";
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
/** RAM the job asks `compute` for: analysis peaked at 27.2 GB Java RSS (OOM exit 137 on 32 GB when parallel C++ decompile workers spawned), so ask for 48+ GB. */
export const NEED = "cpu:48g";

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
  if (/^0x[0-9a-f]+$/i.test(query)) return rows.filter(r => r.address.toLowerCase() === query.slice(2).toLowerCase());
  const exact = rows.filter((r) => r.name === query);
  if (exact.length) return exact;
  const q = query.toLowerCase();
  return rows.filter((r) => r.name.toLowerCase().includes(q));
}

/** The `compute` command line for a target, run in the engine repo. */
export function jobArgs(target: Target): string[] {
  // Only the Linux script reads the Windows binary. Naming it here misroutes the job to Windows.
  return ["--need", NEED, "--out", `decompile/${target}/**`, "bash", "job/run.sh", target];
}

/** Ghidra on this PC (same version as tools/decompile/run.sh), for single functions from the kept project. */
export const GHIDRA = join(homedir(), ".openark", "ghidra", "ghidra_12.2_PUBLIC");

/** sha256 of a file, hex. */
export { sha256File };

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
    return /^\/\/ not decompiled:/m.test(text) ? 1 : 0;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

/** Decompiles `query` from the kept project; undefined when there is no project or Ghidra here. */
function lookupProject(dir: string, target: Target) {
  // Ghidra locks even a read-only project. An optional independent copy
  // keeps single lookups available while the full export owns that lock.
  const lookup = resolve(dir,"../../target/lookup-"+target);
  return existsSync(join(lookup,"job.gpr")) && existsSync(join(dir,"project","job.lock"))
    ? lookup : join(dir,"project");
}
function fromProject(target: Target, query: string, dir: string): number | undefined {
  return decompileFromProject(lookupProject(dir,target), TARGETS[target].exe, query, target);
}

export function checkpointRows(dir: string, hash: string) {
  const parts = join(dir, "parts-" + hash);
  if (!existsSync(parts)) return [];
  return readdirSync(parts).filter(f => /^\d+-[a-f0-9]+\.tsv$/i.test(f))
    .sort((a,b) => parseInt(a) - parseInt(b))
    .flatMap(f => parseIndex(readFileSync(join(parts,f),"utf8")));
}

// Remote stream jobs sort each batch by address. Validate the entire shipment
// before publishing any part. A TSV is the commit marker for its source.
export function collectParts(src: string, dest: string, hash: string, first: number, stop: number, total: number) {
  if (!/^[a-f0-9]{64}$/.test(hash) || ![first,stop,total].every(Number.isSafeInteger) ||
      first < 1 || stop <= first || stop > 1 + Math.ceil((total-1)/512)) throw Error("Invalid export range");
  const folder = "parts-"+hash, from = join(src,folder), to = join(dest,folder);
  const files = readdirSync(from).filter(f => /^\d+-[a-f0-9]+\.tsv$/.test(f));
  const existing = checkpointRows(dest,hash);
  const seen = new Set(existing.map(r => r.address));
  const occupied = new Set(existing.map(r => Number(r.file.split("/")[1]!.split("-")[0])));
  const plan: string[] = [];
  let previous = -1n, added = 0;
  for (let n=first; n<stop; n++) {
    const start = 1+(n-1)*512;
    const matches = files.filter(f => f.startsWith(start+"-"));
    if (matches.length !== 1) throw Error("Missing or ambiguous batch "+start);
    const key = matches[0]!.slice(0,-4);
    const rows = parseIndex(readFileSync(join(from,key+".tsv"),"utf8"));
    if (rows.length !== Math.min(512,total-start) || key !== start+"-"+rows[0]?.address)
      throw Error("Bad checkpoint "+key);
    let line = 1;
    for (const row of rows) {
      if (!/^[a-f0-9]+$/.test(row.address) || row.file !== folder+"/"+key+".c" ||
          row.line !== line || !Number.isSafeInteger(row.lines) || BigInt("0x"+row.address) <= previous)
        throw Error("Invalid checkpoint row "+key);
      previous = BigInt("0x"+row.address);
      line += row.lines;
    }
    auditRows(src,rows);
    if (readFileSync(join(from,key+".c"),"utf8").split("\n").length !== line) throw Error("Truncated source "+key);
    if (occupied.has(start)) {
      const local = existing.filter(r => r.file === folder+"/"+key+".c");
      const addresses = new Set(local.map(r => r.address));
      if (local.length !== rows.length || rows.some(r => !addresses.has(r.address))) throw Error("Batch conflict "+key);
      continue;
    }
    if (rows.some(r => seen.has(r.address))) throw Error("Duplicate address in "+key);
    plan.push(key);
    added += rows.length;
  }
  mkdirSync(to,{recursive:true});
  const temp = mkdtempSync(join(to,"incoming-"));
  try {
    for (const key of plan) {
      for (const suffix of [".c",".tsv"]) {
        const file = key+suffix;
        copyFileSync(join(from,file),join(temp,file));
        // Atomic and exclusive even if a local writer catches up during validation.
        linkSync(join(temp,file),join(to,file));
      }
    }
  } finally { rmSync(temp,{recursive:true,force:true}); }
  return { added, batches:plan.length };
}

function exePath(target: Target) {
  return join(resolveArkDir(), "ShooterGame", "Binaries", "Win64", TARGETS[target].exe);
}

function exeHash(target: Target) {
  return sha256File(exePath(target));
}

// Ghidra can create functions in data sections and even emit plausible C for
// them. Keep every row, but measure executable coverage independently.
export function sectionCoverage(pe: Buffer, rows: Row[], failures: {address:string}[]) {
  const nt = pe.readUInt32LE(60), opt = nt+24;
  if (pe.readUInt16LE(0) !== 0x5a4d || pe.readUInt32LE(nt) !== 0x4550 || pe.readUInt16LE(opt) !== 0x20b)
    throw Error("Expected a PE32+ executable");
  const base = pe.readBigUInt64LE(opt+24);
  const table = opt+pe.readUInt16LE(nt+20);
  const sections = Array.from({length:pe.readUInt16LE(nt+6)},(_,i) => {
    const offset = table+i*40;
    const start = base+BigInt(pe.readUInt32LE(offset+12));
    const size = pe.readUInt32LE(offset+8) || pe.readUInt32LE(offset+16);
    return {start,end:start+BigInt(size),executable:Boolean(pe.readUInt32LE(offset+36)&0x20000000)};
  });
  const failed = new Set(failures.map(f => BigInt(f.address)));
  const counts = {executable:{indexed:0,readable:0},nonExecutable:{indexed:0,readable:0},unmapped:{indexed:0,readable:0}};
  for (const row of rows) {
    const address = BigInt("0x"+row.address);
    const section = sections.find(s => address >= s.start && address < s.end);
    const group = !section ? counts.unmapped : section.executable ? counts.executable : counts.nonExecutable;
    group.indexed++;
    if (!failed.has(address)) group.readable++;
  }
  return counts;
}

function recovered(dir: string, row: Row) {
  if (!/^parts-[0-9a-f]{64}\//i.test(row.file) || !/^[0-9a-f]+$/i.test(row.address)) return;
  const path = join(dir,row.file.split("/")[0]!,"recovered",row.address+".c");
  if (!existsSync(path)) return;
  const text = readFileSync(path,"utf8");
  if (text.startsWith("// "+row.name+" @ "+row.address+"\n") && text.split("\n").slice(2).join("\n").trim() &&
      !/^\/\/ not decompiled:/m.test(text)) return text;
}

export function auditRows(dir: string, rows: Row[]) {
  const seen = new Set<string>();
  const failures = [];
  let last = "", lines: string[] = [];
  for (const row of rows) {
    if (seen.has(row.address)) throw Error("Duplicate address " + row.address);
    seen.add(row.address);
    if (last !== row.file) {
      last = row.file;
      lines = readFileSync(join(dir,last),"utf8").split("\n");
    }
    if (!lines[row.line-1]?.endsWith(" @ " + row.address) || row.lines < 3 ||
        row.line + row.lines - 1 > lines.length) throw Error("Invalid source range for " + row.address);
    const body = lines[row.line+1]!;
    if (body.startsWith("// not decompiled:") && !recovered(dir,row)) failures.push({address: "0x"+row.address, name: row.name, error:body.slice(18).trim()});
  }
  return { indexed:rows.length, readable:rows.length-failures.length, failures };
}

/** Prints a function's pseudo-C (or the list of matches); exit code 0 when something matched. */
export function printSource(target: Target, query: string, engine = engineRepo()): number {
  const dir = join(engine, "decompile", target);
  if (!existsSync(engine)) {
    console.error(`no engine repo at ${engine}. Run once: gh repo clone Noisemaker111/openark-engine ${engine} (or set OPENARK_ENGINE). That gives \`openark lookup <name>\` addresses and vtable slots; function bodies also need the decompile output`);
    return 1;
  }
  const index = join(dir, "index.tsv");
  const complete = existsSync(index);
  const rows = complete ? parseIndex(readFileSync(index, "utf8"))
    : readdirSyncIfPresent(dir).some(f => f.startsWith("parts-")) ? checkpointRows(dir,exeHash(target)) : [];
  if (rows.length) {
    const hits = find(rows, query);
    if (!complete) console.error("Partial index ("+rows.length+" functions), other overloads may still be pending.");
    if (!hits.length) {
      if (!complete || /^0x/i.test(query)) {
        const live = fromProject(target,query,dir);
        if (live !== undefined) return live;
      }
      console.error(`no function matches ${JSON.stringify(query)} (openark pdb ${target} search ${query} lists symbols)`);
      return 1;
    }
    if (hits.length > 3 && !hits.every((h) => h.name === hits[0]!.name)) {
      for (const h of hits.slice(0, 50)) console.log(`${h.address}  ${h.name}  ${h.signature}`);
      if (hits.length > 50) console.log(`... ${hits.length - 50} more; give more of the name`);
      return 0;
    }
    let failed = false;
    for (const h of hits) {
      const lines = readFileSync(join(dir, h.file), "utf8").split("\n");
      if (lines[h.line+1]?.startsWith("// not decompiled:")) {
        const cached = recovered(dir,h);
        if (cached) { console.log(cached); continue; }
        const retry = fromProject(target,"0x"+h.address,dir);
        if (retry === 0) continue;
        failed = true;
      }
      console.log(`// ${join(dir, h.file)}:${h.line}`);
      console.log(lines.slice(h.line - 1, h.line - 1 + h.lines).join("\n"));
    }
    return failed ? 1 : 0;
  }
  const live = fromProject(target, query, dir);
  if (live !== undefined) return live;
  console.error(`no ${target} decompile at ${dir} (none on this machine). \`openark lookup ${query}\` gives its address, vtable slot and our bindings now; bodies need \`openark decompile gen ${target}\` (a ~28 GB Ghidra job)`);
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
  console.log(`fast path    ${fastBin() ?? "binary-decompile not installed"}`);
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

function readdirSyncIfPresent(dir: string) { return existsSync(dir) ? readdirSync(dir) : []; }

async function resume(target: string, smoke: boolean, range?:number[]) {
  if (target !== "client" && target !== "server") throw Error("Specify client or server");
  const dir = join(engineRepo(), "decompile", target), exe = TARGETS[target].exe;
  const project = range ? join(engineRepo(),"target","lookup-"+target) : join(dir, "project");
  if (!existsSync(join(project, "job.gpr"))) throw Error("Missing analyzed project");
  if (existsSync(join(dir, "index.tsv"))) throw Error("Index already exists. Refusing to overwrite it.");
  const hash = exeHash(target);
  const runner = join(GHIDRA, "support", process.platform === "win32" ? "analyzeHeadless.bat" : "analyzeHeadless");
  const proc = Bun.spawn([runner, project, "job", "-process", exe, "-noanalysis", "-readOnly", "-max-cpu", "6",
    "-scriptPath", join(ROOT, "tools", "decompile"), "-postScript", "ExportDecompiled.java", dir, "60", hash,
    ...(range ? ["range",...range.map(String)] : smoke ? ["smoke"] : [])], {
      env: { ...process.env, GHIDRA_HEADLESS_MAXMEM: range ? "9G" : "12G" }, stdout: "pipe", stderr: "inherit",
      timeout: smoke ? 240000 : 12 * 3600000,
    });
  let tail = "";
  for await (const chunk of proc.stdout) {
    const text = Buffer.from(chunk).toString();
    process.stdout.write(text);
    tail = (tail + text).slice(-32768);
  }
  if (await proc.exited || !tail.includes(range ? "RANGE COMPLETE" : smoke ? "SMOKE OK" : "EXPORT COMPLETE")) throw Error("Export incomplete. Rerun resume to continue.");
  if (!smoke && !range) {
    const rows = parseIndex(readFileSync(join(dir, "index.tsv"), "utf8"));
    if (!rows.length || new Set(rows.map(r => r.address)).size !== rows.length ||
        !tail.includes("EXPORT COMPLETE " + rows.length + " ")) throw Error("Invalid export index");
    writeFileSync(join(dir, "exe.sha256"), hash + "\n");
  }
  return 0;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  if (verb === "collect" && rest.length === 5 && (rest[0] === "client" || rest[0] === "server")) {
    const target = rest[0];
    console.log(collectParts(resolve(rest[1]!),join(engineRepo(),"decompile",target),exeHash(target),
      Number(rest[2]),Number(rest[3]),Number(rest[4])));
    return 0;
  }
  if (verb === "range" && rest.length === 3) {
    const first=Number(rest[1]), stop=Number(rest[2]);
    if (!Number.isSafeInteger(first) || !Number.isSafeInteger(stop) || first<1 || stop<=first) throw Error("Expected a positive half-open batch range");
    return resume(rest[0]!,false,[first,stop]);
  }
  if ((verb === "audit" || verb === "retry") && (rest[0] === "client" || rest[0] === "server")) {
    const target = rest[0], dir = join(engineRepo(), "decompile", target), index = join(dir,"index.tsv");
    const complete = existsSync(index);
    const rows = complete ? parseIndex(readFileSync(index,"utf8")) : checkpointRows(dir,exeHash(target));
    let result = auditRows(dir,rows);
    if (verb === "retry" && result.failures.length) {
      const hash = exeHash(target);
      if (rows.some(r => !r.file.startsWith("parts-"+hash+"/"))) throw Error("Retry requires checkpoints for this executable");
      const dest = join(dir,"parts-"+hash,"recovered");
      mkdirSync(dest,{recursive:true});
      const tmp = mkdtempSync(join(tmpdir(),"retry-ghidra-"));
      try {
        const list = join(tmp,"addresses");
        writeFileSync(list,result.failures.map(f => f.address.slice(2)).join("\n"));
        const runner = join(GHIDRA,"support",process.platform === "win32" ? "analyzeHeadless.bat" : "analyzeHeadless");
        const retryArgs = oneArgs(lookupProject(dir,target),TARGETS[target].exe,"--retry",list);
        retryArgs.splice(retryArgs.indexOf("-postScript"),0,"-max-cpu","5");
        const proc = Bun.spawn([runner,...retryArgs,hash,dest],
          {stdout:"inherit",stderr:"inherit",timeout:Math.min(43200000,240000+result.failures.length*185000),
            env:{...process.env,GHIDRA_HEADLESS_MAXMEM:"6G"}});
        if (await proc.exited) throw Error("Retry interrupted");
        result = auditRows(dir,rows);
      } finally { rmSync(tmp,{recursive:true,force:true}); }
    }
    let sections;
    if (rows.length && rows[0]!.file.startsWith("parts-")) {
      const pe = readFileSync(exePath(target));
      const hash = new Bun.CryptoHasher("sha256").update(pe).digest("hex");
      if (!rows.every(r => r.file.startsWith("parts-"+hash+"/"))) throw Error("Index/executable hash mismatch");
      sections = sectionCoverage(pe,rows,result.failures);
    }
    console.log(JSON.stringify({complete,sections,...result},null,2));
    return complete && result.indexed && !result.failures.length ? 0 : 1;
  }
  if (verb === "resume" && (rest.length === 1 || (rest.length === 2 && rest[1] === "--smoke")))
    return resume(rest[0]!, rest[1] === "--smoke");
  if (verb === "gen") return gen(rest[0] ?? "server");
  if (verb === "where") return where();
  // The reader openark-cli hands `pdb <target> src` to when it has no index.tsv. It must stay a leaf.
  if (verb === "src" && rest.length >= 2 && (rest[0] === "client" || rest[0] === "server"))
    return fastSource(rest[0], rest.slice(1).join(" ")) ?? printSource(rest[0], rest.slice(1).join(" "));
  console.error("usage: openark decompile gen [server|client] | resume <client|server> [--smoke] | range <target> <first> <stop> | collect <target> <result-dir> <first> <stop> <total> | audit <client|server> | retry <client|server> | src <client|server> <function> | where");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
