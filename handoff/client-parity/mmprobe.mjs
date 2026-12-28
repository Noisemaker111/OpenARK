import { spawnSync } from "node:child_process";
import { readFileSync, copyFileSync } from "node:fs";
import { join, basename, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const ci = args.indexOf("--cache-dir"); if (ci >= 0 && process.env.OA_CACHE) args[ci + 1] = process.env.OA_CACHE;
const r = spawnSync(process.env.OA_EXE, args, { maxBuffer: 1 << 28 }); process.stdout.write(r.stdout); process.stderr.write(r.stderr); if (args[0] === "slice-batch") (await import("node:fs")).writeFileSync(join(here, "batch.log"), r.stdout);
if (args[0] === "slice-batch") {
  const tsv = args.find(a => a.endsWith(".tsv"));
  if (tsv) copyFileSync(tsv, join(here, "last.tsv"));
  if (tsv) for (const l of readFileSync(tsv, "utf8").split("\n")) {
    const p = l.split("\t")[1];
    if (p && basename(p).startsWith("pub_")) try { copyFileSync(p, join(here, process.env.OA_TAG + "_" + basename(p))); } catch {}
  }
}
if (args[0] === "slice-batch") {
  const tsv = args.find(a => a.endsWith(".tsv"));
  for (const l of readFileSync(tsv, "utf8").split("\n")) {
    const p = l.split("\t")[1];
    if (p && basename(p).startsWith("pub_")) spawnSync("python", ["-I", join(here, "mm.py"), p, basename(p).slice(4, -4)]);
  }
}
process.exit(r.status ?? 1);
