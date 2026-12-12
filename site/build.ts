// Stage only the approved Windows executable and public site assets.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync, readdirSync, copyFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { strict as assert } from "node:assert";

import { buildReport } from "../tools/stream-simulation";
import { renderSimulationHtml } from "../tools/stream-simulation-html";
import sample from "./ase-sample.json";

const site = import.meta.dir;
const exe = resolve(process.argv[2] ?? "installer/target/release/ark-patcher.exe");
const bytes = readFileSync(exe);
const sha = createHash("sha256").update(bytes).digest("hex");
assert.equal(sha, "7509e504a7cf594851816fc67b933d7547bc20a57a757a60f1273b3f9cd23575", "Expected approved early build v15");
const out = join(site, "target/public");
mkdirSync(out, { recursive: true });
const assets = ["index.html", "_headers", "guide.js", "island.css", "implant.svg", "installer.png"];
const allowed = [...assets, "simulation.html", "simulation.js", "simulation.css", "OpenARK.exe", "OpenARK.exe.sha256"];
assert(readdirSync(out).every(name => allowed.includes(name)), "Unexpected public files");
writeFileSync(join(out, "OpenARK.exe"), bytes);
writeFileSync(join(out, "OpenARK.exe.sha256"), sha + "  OpenARK.exe\n");
for (const file of assets) copyFileSync(join(site, file), join(out, file));
// No private local paths or Steam IDs enter this aggregate example.
// Move bar widths into the external sheet so the site's CSP preserves charts.
const widths = new Set<string>();
// The downloadable v15 still defaults to 128 MiB. Its largest selectable
// allowance matches the new desktop default. Don't imply v15 has 8 GiB.
const report = renderSimulationHtml(buildReport(sample, 128)).replace("<main>",
  "<main><p>Download v15 starts at 134 MB. Select 3.22 GB in the launcher to keep more data. The 8.59 GB option is a preview.</p>").replace(
  / style="width:([0-9.]+)%"/g, (_, n) => {
    widths.add(n);
    return ` data-width="${n}"`;
  });
const css = report.match(/<style>([\s\S]*?)<\/style>/)?.[1]?.concat(
  [...widths].map(n => `[data-width="${n}"]{width:${n}%}`).join(""));
const js = report.match(/<script>([\s\S]*?)<\/script>/)?.[1];
assert(css && js, "Expected self-contained simulator");
writeFileSync(join(out,"simulation.css"), css + "\nsvg{display:block;width:100%;height:auto;margin:10px 0} #bwout{margin-top:10px}");
writeFileSync(join(out,"simulation.js"), js);
writeFileSync(join(out,"simulation.html"), report.replace(/<style>[\s\S]*?<\/style>/,'<link rel="stylesheet" href="/simulation.css">')
.replace(/<script>[\s\S]*?<\/script>/,'<script src="/simulation.js"></script>')
.replace(/ style="[^"]*"/g, "").replace("<main>",'<main><a href="/">← OpenARK</a>'));
console.log("Staged OpenARK.exe", bytes.length, sha);
