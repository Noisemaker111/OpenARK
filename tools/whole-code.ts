// `bun tools/pdb-fast.ts <server|client> code <regex>`: searches every function of the whole game at once, in readable C with ARK's
// real names. The dump was made once from the exe + PDB (tools/decompile.ts). It is game code, so it lives in T3's private
// folder and a box fetches it through its gateway; on Jon's PC it is in the engine repo.
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { type Row, parseIndex } from "./decompile.ts";
import { boxGateway, UNZSTD } from "./pdb-fast.ts";
import { engineRepo } from "./map.ts";

type Target = "server" | "client";

/** The folder with `index.tsv` and the source, fetched first in a box that has none. */
export function wholeCode(target: Target): string | undefined {
  const own = join(engineRepo(), "decompile", target);
  if (existsSync(join(own, "index.tsv"))) return own;
  const home = join(homedir(), ".cache", "openark", "decompiled"), dir = join(home, target);
  if (existsSync(join(dir, "index.tsv"))) return dir;
  const gateway = boxGateway();
  if (!gateway) return;
  console.error(`fetching all of the ${target}'s code into this box (once)`);
  const part = join(home, `.${target}-${process.pid}`);
  mkdirSync(part, { recursive: true });
  const got = Bun.spawnSync(["bash", "-c", 'set -o pipefail; curl -fsS --retry 5 --retry-all-errors "$1/files/noisemaker111/openark/decompiled-$2.tar.zst" | "$4" -e "$5" | tar -x -C "$3"', "_", gateway, target, part, process.execPath, UNZSTD], { stdout: "ignore", stderr: "pipe" });
  if (got.exitCode === 0) renameSync(join(part, target), dir);
  // The address carries this box's pass.
  else console.error(`could not fetch it: ${String(got.stderr).trim().replaceAll(gateway, "T3's gateway")}`);
  rmSync(part, { recursive: true, force: true });
  return got.exitCode === 0 ? dir : undefined;
}

/** `file:line:text` hits, each under the function it is in. */
export function byFunction(hits: { file: string; line: number; text: string }[], rows: Row[]): Map<string, string[]> {
  const files = new Map<string, Row[]>();
  for (const row of rows) {
    const list = files.get(row.file);
    if (list) list.push(row);
    else files.set(row.file, [row]);
  }
  const found = new Map<string, string[]>();
  for (const hit of hits) {
    const row = files.get(hit.file)?.find((r) => hit.line >= r.line && hit.line < r.line + r.lines);
    const name = row ? `${row.name}  0x${row.address}` : hit.file;
    const list = found.get(name);
    if (list) list.push(hit.text.trim());
    else found.set(name, [hit.text.trim()]);
  }
  return found;
}

export function searchCode(target: Target, pattern: string, limit = 60): number {
  const dir = wholeCode(target);
  if (!dir) {
    console.error(`the whole ${target} code is neither here nor in reach of this machine`);
    return 1;
  }
  const p = Bun.spawnSync(["grep", "-rnE", "--include=*.c", "-e", pattern, "."], { cwd: dir, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode === 2) {
    console.error(String(p.stderr).trim());
    return 2;
  }
  const hits = String(p.stdout).split("\n").flatMap((l) => {
    const m = l.match(/^\.\/(.+?):(\d+):(.*)$/);
    return m ? [{ file: m[1]!, line: Number(m[2]), text: m[3]! }] : [];
  });
  const wanted = new Set(hits.map((h) => h.file));
  const found = byFunction(hits, parseIndex(readFileSync(join(dir, "index.tsv"), "utf8")).filter((r) => wanted.has(r.file)));
  for (const [name, lines] of [...found].slice(0, limit)) {
    console.log(name);
    for (const line of lines.slice(0, 5)) console.log(`    ${line.slice(0, 200)}`);
    if (lines.length > 5) console.log(`    ... ${lines.length - 5} more here`);
  }
  console.log(`${hits.length} lines in ${found.size} functions${found.size > limit ? `, the first ${limit} shown (--limit n for more)` : ""}. All of it: ${dir}`);
  return hits.length ? 0 : 1;
}
