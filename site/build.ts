// The public page, staged for Cloudflare. It holds no release: _redirects sends every download, and the version installed apps
// ask for, to the newest one on GitHub, so a release needs no deploy here (and Cloudflare takes no file as big as OpenARK.exe).
//
//   bun site/build.ts && bunx wrangler deploy --config site/wrangler.jsonc    after a change to the page itself
import { mkdirSync, rmSync, writeFileSync, copyFileSync } from "node:fs";
import { join } from "node:path";
import { strict as assert } from "node:assert";

import { ASSUMPTIONS, buildReport } from "../tools/stream-simulation";
import { renderSimulationHtml } from "../tools/stream-simulation-html";
import sample from "./ase-sample.json";

const site = import.meta.dir;
const out = join(site, "target/public");
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
for (const file of ["index.html", "_headers", "_redirects", "guide.js", "island.css", "implant.svg", "installer.png"]) copyFileSync(join(site, file), join(out, file));
// No private local paths or Steam IDs enter this aggregate example.
// Move bar widths into the external sheet so the site's CSP preserves charts.
const widths = new Set<string>();
const report = renderSimulationHtml(buildReport(sample, ASSUMPTIONS.defaultCacheMiB)).replace("<main>",
  "<main><p>Simulation only. Tiny keeps downloads as you play.</p>").replace(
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
console.log(`staged ${out}`);
