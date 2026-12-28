// Measurement only: paste the capture's minimap rectangle onto our frames to see which failures depend on it.
import { spawnSync } from "node:child_process";
import { readFileSync, renameSync, existsSync } from "node:fs";
import { join, basename } from "node:path";
import { homedir } from "node:os";
const args = process.argv.slice(2);
const r = spawnSync(process.env.OA_EXE, args, { stdio: "inherit" });
if (args[0] === "slice-batch") {
  for (const l of readFileSync(args.find(a => a.endsWith(".tsv")), "utf8").split("\n")) {
    const p = l.split("\t")[1];
    if (!p || !basename(p).startsWith("pub_")) continue;
    const s = join(homedir(), ".openark/truth-captures/pure-stock-v1", basename(p).slice(4, -4) + "-rdc.png");
    if (!existsSync(s)) continue;
    const f = spawnSync("ffmpeg", ["-v","error","-y","-i",p,"-i",s,"-filter_complex","[1]crop=232:250:1680:0[m];[0][m]overlay=1680:0","-pix_fmt","rgb24",p+".m.png"]);
    if (f.status === 0) renameSync(p+".m.png", p);
  }
}
process.exit(r.status ?? 1);
