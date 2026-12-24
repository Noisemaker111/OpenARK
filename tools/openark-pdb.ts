// `openark pdb <client|server|payload|server-linux> <verb> <arg...> [--out file]`: one line for every symbol query.
//
// Agents re-derived the same setup each time: find pdbscan.exe (worktree or main checkout), set
// ARK_DIR to wherever ShooterGame.pdb lives (Steam, or ~/.openark/ase-dev/ARK on Tiny PCs), and copy
// ark_payload.dll to ark_payload.exe so pdbscan would pair it. This resolves all of it:
//   client       -> ShooterGame.pdb + .exe (resolveArkDir)
//   payload      -> ark_payload.pdb + .dll from target/release (this worktree, else the main checkout);
//                   pdbscan pairs a .pdb with its .exe or .dll itself (games/evolved/arkpdb/src/image.rs)
//   server       -> the WINDOWS ShooterGameServer.pdb + .exe under ARK_DIR when present, else pdbscan on
//                   the game host. Its addresses are PE RVAs and its layouts are MSVC's: never Linux truth.
//   server-linux -> the stripped Linux ShooterGameServer on the game host: `sym`/`disasm` run the box
//                   pdbscan (`server linux`, which maps Windows names onto the ELF), `fields`/`classes`
//                   read the runtime reflection dump, `prologue` reads the ELF bytes. Linux offsets differ
//                   from the Windows PDB (games/evolved/ark-server-abi/src/offsets.rs WINDOWS_PDB_VS_LINUX).
// Every run prints a `# pdb:` header naming the file that answered, because three workers could not
// tell whether `pdb server` had read the server or the client PDB (rows D7, D109, F63).
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { gunzipSync } from "node:zlib";
import { mainCheckout, resolveArkDir, resolvePdbscanPath } from "../ark-render/tools/lib/env.ts";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { printSource } from "./decompile.ts";
import { fastQuery, fastSource } from "./pdb-fast.ts";
import { engineRepo } from "./map.ts";
import { commandError, flag, wantsJson } from "./openark-shared.ts";

export const PDB_TARGETS = ["client", "server", "payload", "server-linux"] as const;
export type PdbTarget = (typeof PDB_TARGETS)[number];
type WinTarget = Exclude<PdbTarget, "server-linux">;

/** Short verbs -> pdbscan commands. Anything else passes through unchanged (`openark pdb client cg AActor::Tick`). */
export const PDB_VERBS: Record<string, { pdbscan: string; what: string; example: string }> = {
  sym: { pdbscan: "sym", what: "function+offset for each RVA (crash frames)", example: "openark pdb client sym 0x22a45f8" },
  disasm: { pdbscan: "disasm", what: "disassembly with calls/strings named", example: "openark pdb payload disasm 0xa860 1 --lines 20" },
  fields: { pdbscan: "class", what: "class layout: fields, offsets, sizes, inheritance (native binary-decompile)", example: "openark pdb client fields APrimalDinoCharacter --match Health" },
  symbols: { pdbscan: "find", what: "symbol names containing text (native binary-decompile)", example: "openark pdb server symbols SetOwner --limit 20" },
  struct: { pdbscan: "class", what: "a type as C++ with byte offsets (native binary-decompile)", example: "openark pdb server struct FVector" },
  search: { pdbscan: "find", what: "symbol/function names matching text (--class C: only C::..., native binary-decompile)", example: "openark pdb client search Emote --class AShooterPlayerController" },
  callers: { pdbscan: "callers", what: "who calls a function (+ vtable slots it fills)", example: "openark pdb server callers AShooterGameMode::SaveWorld" },
  calls: { pdbscan: "calls", what: "what a function calls, by name", example: "openark pdb client calls APrimalDinoCharacter::SetSleeping" },
  xrefs: { pdbscan: "xrefs", what: "every call/jump/read/write/lea of a function or data global (code + data)", example: "openark pdb client xrefs GIsServer" },
  vtable: { pdbscan: "vtable", what: "vtable slots by name; --slot 0x3d8 names the slot behind call [rax+3D8h]", example: "openark pdb client vtable AShooterPlayerController --slot 0x3d8" },
  bytes: { pdbscan: "bytes", what: "raw bytes at an RVA or symbol (+ a Rust &[u8] const), symbol or not", example: "openark pdb server bytes 0x94f903 32" },
};

/** `openark pdb server-linux <verb>`: the Linux server, answered on the game host. */
export const LINUX_VERBS: Record<string, { what: string; example: string }> = {
  sym: { what: "Linux ELF address of a Windows function name (MAP EXACT first, then scored candidates)", example: "openark pdb server-linux sym AActor::SetOwner" },
  disasm: { what: "Linux disassembly of that function, [reg+0xNN] fields named from the reflection dump", example: "openark pdb server-linux disasm UWorld::Tick --lines 40" },
  fields: { what: "Linux UPROPERTY layout from the runtime reflection dump (native C++ fields are not in it)", example: "openark pdb server-linux fields AShooterPlayerController --match RemoteViewing" },
  classes: { what: "reflected class names on the Linux server (is X on the server at all?)", example: "openark pdb server-linux classes --match TrueSky" },
  prologue: { what: "first bytes at a Linux address or function, as a Rust &[u8] const for a hook", example: "openark pdb server-linux prologue UNetDriver::TickFlush --len 16" },
};

export const PDB_USAGE = [
  "openark pdb <client|server|payload> <verb> <arg...> [--out <file>]",
  "  src      START HERE to learn what stock does: a whole function as readable pseudo-C (binary-decompile when installed, else Ghidra)\n           e.g. openark pdb server src UCharacterMovementComponent::ServerMoveHandleClientError",
  ...Object.entries(PDB_VERBS).map(([v, m]) => `  ${v.padEnd(8)} ${m.what}\n           e.g. ${m.example}`),
  "  other    any pdbscan command passes through (cg, field, summary, ini, enum, linux, sdk, ...)",
  "openark pdb server-linux <verb> <arg...>   the Linux server (addresses and offsets differ from `server`)",
  ...Object.entries(LINUX_VERBS).map(([v, m]) => `  ${v.padEnd(8)} ${m.what}\n           e.g. ${m.example}`),
  "openark pdb where     which pdbscan, PDB and image each target resolves to",
  "--out <file> writes the output to a file instead of the terminal.",
  "`server` = the Windows ShooterGameServer.pdb (PE RVAs, MSVC layout). Linux code needs `server-linux`.",
].join("\n");

const REPO = fileURLToPath(new URL("../", import.meta.url));
const VPS_PDBSCAN = "/srv/ark/bin/pdbscan";
const LINUX_ELF = "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer";
/** Where `bun ark-render/tools/ark-sdk.ts dump-linux` publishes the Linux reflection dump on the host. */
export const HOST_REFLECT_SDK = "/srv/ark/sdk/linux-reflect-sdk.json";
/** Shared per-PC cache so every fresh worktree reads the Linux reflection dump with zero SSH round-trips. */
export const SHARED_REFLECT_SDK = path.join(homedir(), ".cache", "openark", "linux-reflect-sdk.json");
/** Local copy (pdbscan `--annotate` and ark-sdk.ts read the same path). */
export const LOCAL_REFLECT_SDK = path.join(REPO, "target", "ark-sdk", "linux-reflect-sdk.json");

export interface PdbPlan {
  target: WinTarget;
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
export function localPdb(target: WinTarget, opts: { repo?: string; main?: string; arkDir?: string } = {}): { pdb?: string; tried: string[] } {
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

export function planPdb(target: WinTarget, pdbscanArgs: string[]): PdbPlan {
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

/** The `# pdb:` line printed before every answer: which file answered and what its numbers mean. */
export function pdbHeader(target: PdbTarget, source: string): string {
  const meaning: Record<PdbTarget, string> = {
    client: "Windows client: PE RVAs, MSVC layout",
    server: "WINDOWS server build: PE RVAs, MSVC layout; Linux addresses/offsets differ, use `openark pdb server-linux`",
    payload: "our ark_payload.dll: PE RVAs",
    "server-linux": "Linux ShooterGameServer on the game host: ELF addresses (non-PIE, base 0x400000), GCC layout",
  };
  return `# pdb: ${source}  (${meaning[target]})`;
}

/** `[verb, ...args]` -> pdbscan args (`fields X` -> `class X`, `search T --class C` -> `find C:: --match T`), plus --out. */
export function pdbscanArgs(args: string[]): { args: string[]; out?: string } {
  const rest: string[] = [];
  let out: string | undefined;
  let cls: string | undefined;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--out") out = args[++i];
    else if (a.startsWith("--out=")) out = a.slice(6);
    else if (a === "--class" && (args[0] === "search" || args[0] === "symbols")) cls = args[++i];
    else rest.push(a);
  }
  const [verb, ...more] = rest;
  const mapped = verb && PDB_VERBS[verb] ? PDB_VERBS[verb].pdbscan : verb;
  if (mapped === "find" && cls) {
    const [text, ...flags] = more;
    return { args: ["find", `${cls}::`, ...(text ? ["--match", text] : []), ...flags], ...(out ? { out } : {}) };
  }
  return { args: mapped ? [mapped, ...more] : [], ...(out ? { out } : {}) };
}

function splitOut(args: string[]): { args: string[]; out?: string } {
  const at = args.findIndex((a) => a === "--out" || a.startsWith("--out="));
  if (at < 0) return { args };
  const eq = args[at]!.startsWith("--out=");
  const out = eq ? args[at]!.slice(6) : args[at + 1];
  return { args: args.filter((_, i) => i !== at && (eq || i !== at + 1)), ...(out ? { out } : {}) };
}

/** What to print after a `search` that found nothing: search only covers function names (row C-46). */
export function emptySearchHint(target: PdbTarget, text: string): string {
  return [
    `0 functions match "${text}" (search covers function names only).`,
    `  fields:       openark pdb ${target} fields <Class> --match ${text}`,
    `  data globals: openark pdb ${target} xrefs ${text}`,
    `  a class's own methods: openark pdb ${target} search ${text} --class <Class>`,
  ].join("\n");
}

function printWhere(json: boolean): number {
  const bd = Bun.which("binary-decompile") ?? null;
  const rh = Bun.which("runtime-hook") ?? null;
  const rows = (["client", "server", "payload"] as const).map((t) => planPdb(t, []));
  if (json) {
    const out = rows.map(({ target, where, pdb, image, problem }) => ({ target, where, pdb, image, binary_decompile: bd, problem: problem ?? null }));
    out.push({ target: "server-linux" as never, where: "host", pdb: `${VPS_PDBSCAN} (${LINUX_ELF})`, image: null, binary_decompile: null, problem: null });
    console.log(JSON.stringify(out, null, 1));
    return 0;
  }
  console.log(`${"decompiler".padEnd(13)} binary-decompile (${bd ?? "not installed"})`);
  console.log(`${"runtime-hook".padEnd(13)} runtime-hook (${rh ?? "not installed"})`);
  for (const r of rows) {
    const via = r.where === "host"
      ? "on the game host via openark vps cmd"
      : bd && r.image ? `binary-decompile; fallback pdbscan ${r.argv[0]}` : `pdbscan ${r.argv[0]}`;
    console.log(`${r.target.padEnd(13)} ${r.pdb}${r.image ? ` + ${path.basename(r.image)}` : ""}  (${via})${r.problem ? `\n              ${r.problem.replace(/\n/g, "\n              ")}` : ""}`);
  }
  console.log(`${"server-linux".padEnd(13)} ${LINUX_ELF} via ${VPS_PDBSCAN} on the game host; fields from ${HOST_REFLECT_SDK}`);
  console.log("`server` is the Windows server build (PE RVAs, MSVC layout); Linux code uses `server-linux`.");
  return 0;
}

// ---------------------------------------------------------------------------------------------
// server-linux

interface ReflectProp { name: string; prop_class: string; offset: number; elem_size: number; array_dim: number; bool_byte_offset?: number; bool_byte_mask?: number; inner_type?: string }
interface ReflectClass { name: string; cpp_name: string; kind: string; super_name: string | null; size: number; properties: ReflectProp[] }
export interface ReflectDump { generated_at?: number; classes: ReflectClass[] }

/** Field lines for a class and its supers, by offset, as `+0xOFF size Type Name (Owner)`. */
export function linuxFields(dump: ReflectDump, cls: string, match?: string): { header: string; lines: string[] } | { error: string } {
  const byName = new Map<string, ReflectClass>();
  for (const c of dump.classes) {
    byName.set(c.name.toLowerCase(), c);
    byName.set(c.cpp_name.toLowerCase(), c);
  }
  const start = byName.get(cls.toLowerCase());
  if (!start) {
    const near = dump.classes.filter((c) => c.cpp_name.toLowerCase().includes(cls.toLowerCase())).slice(0, 8).map((c) => c.cpp_name);
    return { error: `no reflected class "${cls}"${near.length ? ` (did you mean: ${near.join(", ")}?)` : " (not a UCLASS/USTRUCT, or not on the server)"}` };
  }
  const chain: ReflectClass[] = [];
  for (let c: ReflectClass | undefined = start; c && chain.length < 64; c = c.super_name ? byName.get(c.super_name.toLowerCase()) : undefined) chain.push(c);
  const rows = chain.flatMap((c) => c.properties.map((p) => ({ p, owner: c.cpp_name })));
  rows.sort((a, b) => a.p.offset - b.p.offset || a.p.name.localeCompare(b.p.name));
  const want = match?.toLowerCase();
  const lines = rows
    .filter(({ p }) => !want || p.name.toLowerCase().includes(want))
    .map(({ p, owner }) => {
      const bit = p.bool_byte_mask !== undefined ? ` byte +0x${(p.offset + (p.bool_byte_offset ?? 0)).toString(16)} mask 0x${p.bool_byte_mask.toString(16)}` : "";
      const type = p.inner_type ? `${p.prop_class}<${p.inner_type}>` : p.prop_class;
      return `  +0x${p.offset.toString(16).padStart(4, "0")} ${String(p.elem_size * Math.max(1, p.array_dim)).padStart(4)}  ${type} ${p.name}${bit}  (${owner})`;
    });
  return { header: `${start.cpp_name} size=0x${start.size.toString(16)} : ${chain.slice(1).map((c) => c.cpp_name).join(" : ") || "(root)"}`, lines };
}

async function loadReflectDump(): Promise<ReflectDump | string> {
  const localPath = existsSync(SHARED_REFLECT_SDK) ? SHARED_REFLECT_SDK : LOCAL_REFLECT_SDK;
  const local = existsSync(localPath) ? statSync(localPath).mtimeMs / 1000 : 0;
  // Fast path: reuse shared cache when refreshed within the last 6 hours (avoids SSH latency on every lookup).
  if (local > 0 && Date.now() / 1000 - local < 6 * 3600) {
    return JSON.parse(readFileSync(localPath, "utf8")) as ReflectDump;
  }
  let hostMtime = 0;
  const stat = await sshRun(`stat -c %Y ${shQuote(HOST_REFLECT_SDK)} 2>/dev/null || echo 0`, { capture: true });
  hostMtime = Number(String(stat.stdout).trim()) || 0;
  if (!hostMtime && !local) {
    return `no Linux reflection dump yet (${HOST_REFLECT_SDK} is missing on the host). Make one from a testmap you own: bun ark-render/tools/ark-sdk.ts dump-linux --testmap <name>`;
  }
  if (hostMtime > local) {
    const r = await sshRun(`gzip -c ${shQuote(HOST_REFLECT_SDK)}`, { capture: true, binary: true });
    if (r.status !== 0) return `could not read ${HOST_REFLECT_SDK} on the host`;
    const buf = gunzipSync(r.stdout as unknown as Buffer);
    mkdirSync(path.dirname(SHARED_REFLECT_SDK), { recursive: true });
    writeFileSync(SHARED_REFLECT_SDK, buf);
    mkdirSync(path.dirname(LOCAL_REFLECT_SDK), { recursive: true });
    writeFileSync(LOCAL_REFLECT_SDK, buf);
    return JSON.parse(buf.toString("utf8")) as ReflectDump;
  }
  return JSON.parse(readFileSync(localPath, "utf8")) as ReflectDump;
}

/** Linux address of `arg` (`0x...` as is, else the box pdbscan's top `Linux 0x...` line). */
export function topLinuxAddress(pdbscanOut: string): number | undefined {
  const m = /#1\s+Linux 0x([0-9a-f]+)/i.exec(pdbscanOut) ?? /^Linux 0x([0-9a-f]+)/im.exec(pdbscanOut);
  return m ? parseInt(m[1]!, 16) : undefined;
}

/** ELF file offset of a Linux virtual address (two PT_LOADs: text at 0x400000, data at 0x5805000 from 0x5205000). */
export function elfFileOffset(addr: number): number {
  return addr >= 0x5805000 ? addr - 0x600000 : addr - 0x400000;
}

/** `od -An -tx1` output -> `const X_PROLOGUE: &[u8] = &[...]`. */
export function rustBytes(name: string, od: string): string {
  const bytes = od.trim().split(/\s+/).filter((b) => /^[0-9a-f]{2}$/i.test(b));
  return `pub const ${name}: &[u8] = &[${bytes.map((b) => `0x${b.toLowerCase()}`).join(", ")}];`;
}

async function runLinux(args: string[], json: boolean): Promise<number> {
  const [rawVerb, arg, ...more] = args;
  // Common aliases agents reach for (`find`/`search` -> `sym`, `class` -> `fields`) instead of failing with a 30-line usage wall.
  const verb = rawVerb === "find" || rawVerb === "search" ? "sym" : rawVerb === "class" ? "fields" : rawVerb;
  if (!verb || !LINUX_VERBS[verb]) return commandError(`pdb server-linux: verb is one of ${Object.keys(LINUX_VERBS).join(", ")}\n${PDB_USAGE}`, json);
  console.log(pdbHeader("server-linux", verb === "fields" || verb === "classes" ? HOST_REFLECT_SDK : `${VPS_PDBSCAN} server linux -> ${LINUX_ELF}`));
  if (verb === "fields" || verb === "classes") {
    const dump = await loadReflectDump();
    if (typeof dump === "string") return commandError(`pdb server-linux ${verb}: ${dump}`, json, 1);
    const when = dump.generated_at ? new Date(dump.generated_at * 1000).toISOString() : "unknown time";
    console.log(`# runtime reflection dump from ${when}: UPROPERTY fields only (native C++ members are not reflected)`);
    if (verb === "classes") {
      const want = (flag(args, "--match") ?? (arg?.startsWith("--") ? undefined : arg) ?? "").toLowerCase();
      const names = dump.classes.map((c) => c.cpp_name).filter((n) => n.toLowerCase().includes(want)).sort();
      for (const n of names.slice(0, 500)) console.log(n);
      console.log(`# ${names.length} reflected classes match "${want}"`);
      return 0;
    }
    if (!arg) return commandError("pdb server-linux fields <Class> [--match <text>]", json);
    const r = linuxFields(dump, arg, flag(more, "--match"));
    if ("error" in r) return commandError(`pdb server-linux fields: ${r.error}`, json, 1);
    console.log(r.header);
    for (const l of r.lines) console.log(l);
    return 0;
  }
  if (!arg) return commandError(`pdb server-linux ${verb} <function|0xaddr>`, json);
  const box = (extra: string[]) => `cd /tmp && ${[VPS_PDBSCAN, "server", "linux", arg, ...extra].map(shQuote).join(" ")}`;
  if (verb === "sym" || verb === "disasm") {
    const extra = verb === "disasm" ? ["--disasm", ...(more[0] && /^\d+$/.test(more[0]) ? [more.shift()!] : ["1"]), "--annotate", ...more] : more;
    const r = await sshRun(box(extra));
    return r.status ?? 1;
  }
  // prologue
  const len = Number(flag(more, "--len") ?? 16);
  let addr = /^0x[0-9a-f]+$/i.test(arg) ? parseInt(arg, 16) : undefined;
  if (addr === undefined) {
    const r = await sshRun(box(["--lines", "3"]), { capture: true });
    addr = topLinuxAddress(String(r.stdout));
    if (addr === undefined) return commandError(`pdb server-linux prologue: no Linux address for ${arg}\n${String(r.stdout)}${String(r.stderr)}`, json, 1);
  }
  const od = await sshRun(`od -An -tx1 -j ${elfFileOffset(addr)} -N ${len} ${shQuote(LINUX_ELF)}`, { capture: true });
  if (od.status !== 0) return commandError(`pdb server-linux prologue: od failed: ${String(od.stderr)}`, json, 1);
  const constName = `${arg.replace(/^0x/i, "AT_").replace(/[^A-Za-z0-9]+/g, "_").replace(/^_|_$/g, "").toUpperCase()}_PROLOGUE`;
  console.log(`Linux 0x${addr.toString(16)} (${arg}), ${len} bytes:`);
  console.log(`pub const ${constName.replace(/_PROLOGUE$/, "")}: usize = 0x${addr.toString(16)};`);
  console.log(rustBytes(constName, String(od.stdout)));
  return 0;
}

// ---------------------------------------------------------------------------------------------

/** Agents paged one function's disassembly through 19 address-range filters while the whole
 *  function sat in the decompile as pseudo-C. Point at it whenever a named function has one. */
export function decompiledHint(target: "client" | "server", name: string, engine = engineRepo()): string | undefined {
  if (!name || /^(0x)?[0-9a-f]+$/i.test(name)) return;
  const index = path.join(engine, "decompile", target, "index.tsv");
  if (!existsSync(index)) return;
  const text = readFileSync(index, "utf8");
  const at = text.startsWith(name + "\t") ? 0 : text.indexOf("\n" + name + "\t");
  if (at < 0) return;
  const lines = Number(text.slice(at, text.indexOf("\n", at + 1)).trim().split("\t")[4]);
  return `# readable pseudo-C (${Number.isFinite(lines) ? lines + " lines" : "whole function"}): openark pdb ${target} src ${name}` +
    " -- read that first; use disasm only for exact offsets or bytes";
}

/** Shared memory printed above `pdb server src`: portmap notes and Rust ports, plus the movement
 *  checklist status, so every stock lookup shows what earlier agents learned. Empty when portmap
 *  is unavailable (it is PC-only) or the query is not a Class::Function. */
export async function portHeader(query: string): Promise<string[]> {
  if (!/^[A-Za-z_]\w*(?:::~?\w+)+$/.test(query)) return [];
  const r = spawnSync("portmap", ["-C", REPO, "show", query, "--body", "0"], { encoding: "utf8", timeout: 10_000 });
  if (r.error || r.status !== 0 || !r.stdout) return [];
  return portHeaderLines(r.stdout, await movementStatus(r.stdout));
}

export function portHeaderLines(show: string, status?: string): string[] {
  const lines = show.split("\n");
  const name = lines[0]?.match(/━━ (\S+) ━━/)?.[1];
  if (!name) return [];
  const history = lines.find((l) => l.trim().startsWith("history:"))?.trim().replace(/^history:\s*/, "");
  const section = (title: string) => {
    const at = lines.findIndex((l) => l.startsWith("── " + title));
    if (at < 0) return [];
    const out: string[] = [];
    for (const l of lines.slice(at + 1)) { if (l.startsWith("── ")) break; if (l.trim()) out.push(l.trim()); }
    return out;
  };
  const ports = section("Rust ports");
  const notes = section("notes");
  return [
    `// portmap ${name}${history ? " | " + history : ""}`,
    `// Rust ports: ${ports.length ? ports.join("; ") : "none tagged"}`,
    ...(notes.length ? [`// notes (${notes.length}):`, ...notes.map((n) => "//   " + n)] : ["// notes: none yet"]),
    ...(status ? ["// movement checklist: " + status] : []),
    `// Learned something non-obvious about it? portmap note ${name} "<finding>"`,
  ];
}

const statusText: Record<string, string> = {
  verified: "checked line by line",
  "not-needed": "not needed on the server",
  stale: "Rust changed since its line-by-line check",
  ported: "ported, never checked line by line",
  missing: "not ported",
};

async function movementStatus(show: string): Promise<string | undefined> {
  const name = show.match(/━━ (\S+) ━━/)?.[1];
  const { readPortTree, portLines } = await import("./stock-drift.ts");
  const tree = readPortTree();
  const row = tree && name ? portLines(tree).find((l) => l.name === name) : undefined;
  if (!row) return undefined;
  const check = row.check ? ` by ${row.check.by} ${row.check.date}${row.check.note ? " (" + row.check.note + ")" : ""}` : "";
  return statusText[row.status] + check + (row.rust.length ? " | " + row.rust.join(", ") : "");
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
    return commandError(`pdb: first word is client, server, payload or server-linux (got "${target}")\n${PDB_USAGE}`, json);
  }
  if (target === "server-linux") return runLinux(rest, json);
  if (rest[0] === "src") {
    if (target === "payload") return commandError("pdb payload src: only client and server are decompiled", json);
    if (rest.length < 2) return commandError(`pdb ${target} src: name a function\n${PDB_USAGE}`, json);
    const { args: words, out } = splitOut(rest.slice(1));
    const query = words.join(" ");
    if (target === "server") for (const line of await portHeader(query)) console.log(line);
    return fastSource(target as "client" | "server", query, out) ?? printSource(target as "client" | "server", query);
  }
  if (target !== "payload" && rest[0]) {
    const { args: words, out } = splitOut(rest.slice(1));
    const code = fastQuery(target as "client" | "server", rest[0], words, out);
    if (code !== undefined) return code;
  }
  const parsed = pdbscanArgs(rest);
  if (!parsed.args.length) return commandError(`pdb ${target}: missing verb\n${PDB_USAGE}`, json);
  const plan = planPdb(target as WinTarget, parsed.args);
  if (plan.problem) return commandError(`pdb ${target}: ${plan.problem}`, json, 1);
  console.log(pdbHeader(target as PdbTarget, plan.pdb));
  if (parsed.args[0] === "disasm" && target !== "payload") {
    const hint = decompiledHint(target as "client" | "server", parsed.args[1] ?? "");
    if (hint) console.log(hint);
  }
  const r = spawnSync(plan.argv[0]!, plan.argv.slice(1), {
    cwd: REPO,
    env: { ...process.env, ...plan.env },
    stdio: ["inherit", "pipe", "inherit"],
    maxBuffer: 1 << 30,
  });
  if (r.error) return commandError(`pdb ${target}: ${r.error.message}`, json, 1);
  let text = r.stdout?.toString() ?? "";
  if (parsed.args[0] === "find" && (!text.trim() || /^\s*\(no symbols matched/m.test(text))) text += `${emptySearchHint(target as PdbTarget, rest[1] ?? "")}\n`;
  if (parsed.out) {
    writeFileSync(parsed.out, text);
    console.log(`wrote ${text.split("\n").filter(Boolean).length} lines to ${parsed.out}`);
  } else process.stdout.write(text);
  return r.status ?? 1;
}
