import { spawnSync } from "node:child_process";
import { readFileSync, copyFileSync } from "node:fs";
import { join, basename, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const r = spawnSync(process.env.OA_EXE, args, { stdio: "inherit" });
if (args[0] === "slice-batch") {
  const tsv = args.find(a => a.endsWith(".tsv"));
  if (tsv) for (const l of readFileSync(tsv, "utf8").split("\n")) {
    const p = l.split("\t")[1];
    if (p && basename(p).startsWith("pub_")) try { copyFileSync(p, join(here, process.env.OA_TAG + "_" + basename(p))); } catch {}
  }
}
process.exit(r.status ?? 1);
