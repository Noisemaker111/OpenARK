// `openark pdb <client|server> src|symbols|struct|disasm` through `binary-decompile` (Blood driving
// Ghidra's C++ decompiler: no Java, no kept project) whenever it is installed. Every function here
// returns undefined when it cannot answer (not installed, no exe + PDB on this machine, broken setup,
// too slow), and the caller carries on with the Ghidra / pdbscan path.
//
// `openark-cli` runs this file for those four verbs; OPENARK_BINARY_DECOMPILE=off turns it off.
import { existsSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { resolveArkDir } from "../ark-render/tools/lib/env.ts";

export type FastTarget = "client" | "server";

/** Very large functions can run for minutes; past this the older path gets its turn. */
const LIMIT_S = Number(process.env.OPENARK_BINARY_DECOMPILE_LIMIT_S) || 60;

export function fastBin(): string | undefined {
  const set = process.env.OPENARK_BINARY_DECOMPILE;
  if (set === "off") return;
  if (set) return set;
  const own = join(homedir(), ".local", "bin", "binary-decompile");
  return Bun.which("binary-decompile", { PATH: process.env.PATH ?? "" }) || (existsSync(own) ? own : undefined);
}

/** The first ARK folder holding both the target's exe and its PDB. */
export function fastImage(target: FastTarget): { exe: string; pdb: string } | undefined {
  const stem = target === "client" ? "ShooterGame" : "ShooterGameServer";
  const dirs = [process.env.ARK_DIR, resolveArkDir(), join(homedir(), ".openark", "ase-dev", "ARK"), "/srv/ark/server"];
  for (const dir of dirs) {
    if (!dir) continue;
    const base = join(dir, "ShooterGame", "Binaries", "Win64", stem);
    if (existsSync(`${base}.exe`) && existsSync(`${base}.pdb`)) return { exe: `${base}.exe`, pdb: `${base}.pdb` };
  }
}

/** A new box has no `zstd`, which `tar --zstd` runs. */
export const UNZSTD = 'await Bun.write(Bun.stdout, new Response(Bun.stdin.stream().pipeThrough(new DecompressionStream("zstd"))))';

// Retry transient HTTP responses (including 429/5xx) and refused connections.
// Retrying permanent 403s with --retry-all-errors cost 34s on an out-of-scope box.
export const GATEWAY_CURL = "curl -fsS --retry 5 --retry-connrefused";

/** The gateway a T3 box's git already uses; it also serves T3's private folder. Undefined anywhere else. */
export function boxGateway(): string | undefined {
  if (process.platform !== "linux" || !Bun.which("git")) return;
  const proxy = Bun.spawnSync(["git", "config", "--get-urlmatch", "http.proxy", "https://github.com/"], { stdout: "pipe", stderr: "ignore" });
  return String(proxy.stdout).trim().replace(/\/$/, "") || undefined;
}

/**
 * A T3 box starts with neither the game's exe and PDB nor the decompiler. They may not be public, so they stay in T3's
 * private folder, which a box reads through the gateway its git already uses. True when they were just put in place.
 */
export function fetchBoxEngine(home = homedir()): boolean {
  const gateway = process.env.OPENARK_BINARY_DECOMPILE ? undefined : boxGateway();
  if (!gateway) return false;
  console.error("fetching the game's programs and symbols into this box (once, about 180 MB)");
  // One stream takes over five minutes, longer than a command lives: so it comes in small pieces, sixteen at once, and the next command goes on with those that are here.
  // What is unpacked gets its place last, so half a file never looks whole.
  const script = `set -o pipefail
    url="$1/files/noisemaker111/openark/engine.tar.zst"; home=$2; piece=1048576
    size=$(${GATEWAY_CURL} -I "$url" | tr -d '\\r' | awk 'tolower($1) == "content-length:" { print $2 }') || exit 1
    [[ $size =~ ^[1-9][0-9]*$ ]] || exit 1
    parts=$home/.cache/openark/engine-$size; new=$parts/new
    rm -rf "$new"; mkdir -p "$new"
    export url piece parts size
    seq -f %04.0f 0 $(((size - 1) / piece)) | xargs -P16 -I{} bash -c '
      n=$((10#{}))
      expected=$((size - n * piece))
      if (( expected > piece )); then expected=$piece; fi
      [ -f "$parts/{}" ] && [ "$(stat -c%s "$parts/{}")" = "$expected" ] && exit 0
      for delay in 1 2 4 8 16 0; do
        ${GATEWAY_CURL} -r $((n * piece))-$((n * piece + expected - 1)) -o "$parts/{}.part" "$url"
        case $? in
          0) if [ "$(stat -c%s "$parts/{}.part")" = "$expected" ]; then mv "$parts/{}.part" "$parts/{}"; exit $?; fi ;;
          18|52|55|56|92) ;; # interrupted transfer
          *) exit 255 ;; # stop scheduling ranges on a permanent error
        esac
        [ "$delay" -gt 0 ] && sleep "$delay" || exit 255
      done' || exit 1
    cat "$parts"/???? | "$3" -e "$4" | tar -x -C "$new" || exit 1
    cp -rlf "$new/." "$home/" && rm -rf "$parts"`;
  const got = Bun.spawnSync(["bash", "-c", script, "_", gateway, home, process.execPath, UNZSTD], { stdout: "ignore", stderr: "pipe" });
  if (got.exitCode === 0) return true;
  // The address carries this box's pass.
  console.error(`could not fetch them: ${String(got.stderr).trim().replaceAll(gateway, "T3's gateway")}`);
  return false;
}

/** The decompiler and the target's files, fetched first in a box that has none. */
function ready(target: FastTarget) {
  const find = () => {
    const bin = fastBin(), image = fastImage(target);
    return bin && image ? { bin, image } : undefined;
  };
  return find() ?? (fetchBoxEngine() ? find() : undefined);
}

function run(bin: string, args: string[]) {
  // coreutils `timeout` also kills the decompiler process binary-decompile starts.
  const guard = process.platform === "win32" ? null : Bun.which("timeout");
  const p = Bun.spawnSync(guard ? [guard, String(LIMIT_S), bin, ...args] : [bin, ...args], {
    stdout: "pipe", stderr: "pipe", ...(guard ? {} : { timeout: LIMIT_S * 1000 }),
  });
  return { code: p.exitCode ?? 1, out: String(p.stdout), err: String(p.stderr).trim() };
}

/** `0x<address>  name` lines of a "close matches" or "names N addresses" error. */
function candidates(err: string) {
  return [...err.matchAll(/^\s+(0x[0-9a-f]+)\s+(.+)$/gim)].map((m) => ({ address: m[1]!, line: `${m[1]}  ${m[2]}` }));
}

function emit(text: string, out?: string) {
  if (!out) return void process.stdout.write(text);
  writeFileSync(resolve(process.env.OPENARK_CALLER_CWD ?? process.cwd(), out), text);
  console.log(`wrote ${text.split("\n").filter(Boolean).length} lines to ${out}`);
}

/** Pseudo-C of a function; a part of a name lists the matches, like the index reader does. */
export function fastSource(target: FastTarget, query: string, out?: string): number | undefined {
  const found = ready(target);
  if (!found) return;
  const { bin, image } = found;
  const t0 = performance.now();
  const decompile = (names: string[]) => run(bin, ["decompile", image.exe, "--pdb", image.pdb, ...names]);
  let r = decompile([query]);
  if (r.code) {
    const near = candidates(r.err);
    const listed = /no symbol named|names \d+ addresses/.test(r.err);
    if (listed && near.length && near.length <= 3) r = decompile(near.map((c) => c.address));
    else if (listed && near.length) {
      emit(near.map((c) => c.line).join("\n") + "\n", out);
      return 0;
    } else if (listed) {
      console.error(`no function matches ${JSON.stringify(query)} (openark pdb ${target} search ${query} lists symbols)`);
      return 1;
    }
  }
  if (r.code) {
    const why = r.code === 124 ? `no answer in ${LIMIT_S} s (very large function; \`openark pdb ${target} disasm ${query}\` is instant)` : r.err;
    console.error(`binary-decompile: ${why}\ntrying the Ghidra path`);
    return;
  }
  const secs = ((performance.now() - t0) / 1000).toFixed(1);
  emit(`// decompiled from ${image.exe} by binary-decompile in ${secs} s\n${r.out.trimEnd()}\n`, out);
  return 0;
}

/** The binary-decompile arguments for `symbols`/`search`, `struct`/`fields` and `disasm`, or undefined when the request
 *  uses something only pdbscan understands (`--context`, a multi-function disasm count, ...). */
export function fastArgs(verb: string, args: string[], image: { exe: string; pdb: string }): string[] | undefined {
  const [what, flag, n, ...more] = args;
  if (!what || what.startsWith("--") || more.length) return;
  const limit = (name: string, as: string) => flag === undefined ? [] : flag === name && /^\d+$/.test(n ?? "") ? [as, n!] : undefined;
  if (verb === "struct" || verb === "fields") return flag === undefined ? ["struct", image.pdb, what] : undefined;
  if (verb === "symbols" || verb === "search") {
    const tail = limit("--limit", "--limit");
    return tail && ["symbols", image.pdb, "--filter", what, ...tail];
  }
  if (verb === "disasm") {
    const tail = flag === "--count" ? limit("--count", "--count") : limit("--lines", "--count");
    return tail && ["disasm", image.exe, "--pdb", image.pdb, what, ...tail];
  }
}

export function fastQuery(target: FastTarget, verb: string, args: string[], out?: string): number | undefined {
  const found = ready(target);
  const argv = found && fastArgs(verb, args, found.image);
  if (!found || !argv) return;
  const { bin, image } = found;
  const r = run(bin, argv);
  if (r.code) {
    console.error(`${r.err || `binary-decompile exited ${r.code}`}\ntrying pdbscan`);
    return;
  }
  console.log(`# pdb: ${image.pdb}  (binary-decompile, Windows ${target}: PE RVAs, MSVC layout)`);
  emit(r.out, out);
  return 0;
}

if (import.meta.main) process.exitCode = await (await import("./openark-pdb.ts")).cmdPdb(process.argv.slice(2));
